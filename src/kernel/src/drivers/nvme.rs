//! NVMe driver (stage 6a): controller bring-up + block device.
//!
//! Matches PCI class `01:08:02` (mass storage / NVM Express). `probe()` runs
//! with interrupts disabled during `device::init` and only enables memory
//! decoding + bus mastering and validates the capability registers. The real
//! bring-up runs in `init()` from a thread context with interrupts enabled
//! (after the self-tests, so DMA buffers allocated here stay out of the
//! allocator-balance checks):
//!
//! 1. disable the controller (`CC.EN = 0`, wait `CSTS.RDY = 0`),
//! 2. allocate page-aligned Admin SQ/CQ (`DmaBuffer`), program `AQA`/`ASQ`/`ACQ`,
//! 3. enable with `CC.EN | CSS=NVM | MPS=4KiB | IOSQES=64 | IOCQES=16`,
//! 4. `Identify Controller` (serial/model/version/namespace count) and
//!    `Identify Namespace 1` (`NSZE`, LBA format -> block size),
//! 5. create one I/O CQ + SQ pair (queue 1, physically contiguous),
//! 6. register the controller as a `BlockDevice` ("nvme0").
//!
//! I/O (read/write/flush) goes through one page-sized bounce buffer: chunks
//! of at most 4 KiB are DMA'd between the device and the buffer and copied to
//! or from the caller's slice, so the block API accepts arbitrary buffers.
//! Completions: on the APIC backend the controller is switched to MSI-X
//! (table entry 0, when the device exposes MSI-X) or MSI, interrupts are
//! unmasked (`INTMC`) and the I/O CQ is created with interrupts enabled; the
//! ISR calls `device::notify_io` so `device::wait_until` in `consume_cqe`
//! wakes on the completion. On the legacy PIC backend (or without MSI/MSI-X)
//! all interrupts are masked (`INTMS`) and the driver keeps the 1 ms polling
//! fallback.
//!
//! Self-test (only with `--features selftest`): reads the last LBA, writes a
//! pattern, reads it back, flushes, then restores the original sector so the
//! disk content is unchanged.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::arch::interrupts;
use crate::block::{self, BlockDevice};
use crate::drivers::device::{self, Device, DeviceState, MmioRegion};
use crate::drivers::pci;
use crate::error::{Error, Result};
use crate::kprintln;
use crate::mm::dma::DmaBuffer;
use crate::task::sync::Mutex;

pub const DRIVER: device::Driver = device::Driver {
    name: "nvme",
    rule: device::MatchRule::ClassProgIf(0x01, 0x08, 0x02),
    probe,
    start_phase: device::START_PHASE_STORAGE,
    start_thread: Some(init),
    poll: None,
};

// Controller registers (offsets from BAR0).
const REG_CAP: u64 = 0x00;
const REG_VS: u64 = 0x08;
const REG_INTMS: u64 = 0x0C;
const REG_INTMC: u64 = 0x10;
const REG_CC: u64 = 0x14;
const REG_CSTS: u64 = 0x1C;
const REG_AQA: u64 = 0x24;
const REG_ASQ: u64 = 0x28;
const REG_ACQ: u64 = 0x30;
const REG_DB_BASE: u64 = 0x1000;

const CC_EN: u32 = 1 << 0;
const CC_CSS_NVM: u32 = 0 << 4;
const CC_MPS_4K: u32 = 0 << 7;
const CC_IOSQES_64: u32 = 6 << 16;
const CC_IOCQES_16: u32 = 4 << 20;
const CSTS_RDY: u32 = 1;

const ADMIN_OP_CREATE_SQ: u8 = 0x01;
const ADMIN_OP_CREATE_CQ: u8 = 0x05;
const ADMIN_OP_IDENTIFY: u8 = 0x06;

const IO_OP_FLUSH: u8 = 0x00;
const IO_OP_WRITE: u8 = 0x01;
const IO_OP_READ: u8 = 0x02;

/// Admin queue depth (entries); fits one 4 KiB page for SQ and CQ.
const ADMIN_DEPTH: u32 = 32;
/// I/O queue depth (entries); fits one 4 KiB page for SQ and CQ.
const IO_DEPTH: u32 = 16;
const CMD_TIMEOUT_US: u64 = 2_000_000;
const MIN_RESET_TIMEOUT_US: u64 = 2_000_000;
/// Bounce buffer size (one page, the 4 KiB controller page size).
const BOUNCE_BYTES: usize = 4096;

fn read32(bar: u64, off: u64) -> u32 {
    // SAFETY: BAR0 is mapped UC; all controller registers are 32-bit aligned.
    unsafe { core::ptr::read_volatile((bar + off) as *const u32) }
}

fn write32(bar: u64, off: u64, value: u32) {
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile((bar + off) as *mut u32, value) };
}

fn read64(bar: u64, off: u64) -> u64 {
    let lo = read32(bar, off) as u64;
    let hi = read32(bar, off + 4) as u64;
    lo | (hi << 32)
}

fn write64(bar: u64, off: u64, value: u64) {
    write32(bar, off, value as u32);
    write32(bar, off + 4, (value >> 32) as u32);
}

// ---------------------------------------------------------------------------
// Probe (IF=0, device::init) and controller lookup
// ---------------------------------------------------------------------------

/// Bind probe: enable memory decoding + bus mastering and validate CAP/VS.
/// The controller itself is reset and started later in `init()`.
pub fn probe(dev: &mut Device) -> Result<()> {
    let bar0 = *dev
        .find_mmio(0)
        .ok_or(Error::missing("nvme: BAR0 MMIO not mapped"))?;
    if bar0.len < REG_DB_BASE + 0x40 {
        return Err(Error::corrupt("nvme: BAR0 too small for doorbells"));
    }
    pci::enable_mem(dev.pci);
    pci::enable_bus_master(dev.pci);

    let cap = read64(bar0.va, REG_CAP);
    let mqes = (cap & 0xFFFF) as u32 + 1;
    let css = ((cap >> 37) & 0x7F) as u32;
    let mpsmin = ((cap >> 48) & 0xF) as u32;
    let version = read32(bar0.va, REG_VS);
    if mqes < 2 {
        return Err(Error::corrupt(
            "nvme: CAP.MQES reports fewer than 2 entries",
        ));
    }
    if css & 1 == 0 {
        return Err(Error::unsupported("nvme: NVM command set not supported"));
    }
    if mpsmin > 0 {
        return Err(Error::unsupported("nvme: minimum page size above 4 KiB"));
    }
    if (version >> 16) == 0 {
        return Err(Error::corrupt("nvme: invalid version register"));
    }
    dev.set_driver_data(NvmeDevice {
        pci: dev.pci,
        vendor: dev.vendor,
        device: dev.device,
        bar0,
        msix_table: msix_table_va(dev),
        ctrl: None,
        block: None,
        lba_size: 0,
        num_blocks: 0,
    });
    Ok(())
}

/// Virtual address of MSI-X table entry 0, when the table is mapped.
fn msix_table_va(dev: &Device) -> Option<u64> {
    let info = pci::msix_info(dev.pci)?;
    let r = dev.find_mmio(info.table_bar)?;
    let end = info.table_offset as u64 + (info.entries as u64) * 16;
    if info.entries >= 1 && end <= r.len {
        Some(r.va + info.table_offset as u64)
    } else {
        None
    }
}

/// Per-device driver state: the descriptor attached by `probe` plus the
/// runtime controller handle attached by `init` once the controller is up.
/// The device table is the single owner of every NVMe instance.
pub struct NvmeDevice {
    pci: pci::PciAddr,
    vendor: u16,
    device: u16,
    bar0: MmioRegion,
    /// Virtual address of MSI-X table entry 0, when the table is mapped.
    msix_table: Option<u64>,
    ctrl: Option<Arc<Mutex<NvmeCtrl>>>,
    block: Option<block::DeviceId>,
    lba_size: usize,
    num_blocks: u64,
}

/// Snapshot of one bound controller used by `init()`.
struct Target {
    dev_index: usize,
    pci: pci::PciAddr,
    vendor: u16,
    device: u16,
    bar0: MmioRegion,
    msix_table: Option<u64>,
}

/// Maximum number of NVMe controllers brought up (same policy as xHCI).
const MAX_CONTROLLERS: usize = 4;
/// Block-device names assigned in bring-up order (unique registry names).
const NAMES: [&str; MAX_CONTROLLERS] = ["nvme0", "nvme1", "nvme2", "nvme3"];

/// Collect every PCI function bound to the NVMe driver (in device-table
/// order), mirroring the multi-instance policy of the xHCI driver.
fn find_controllers() -> Vec<Target> {
    device::with_devices(|devs| {
        devs.iter()
            .enumerate()
            .filter(|(_, d)| d.driver == Some("nvme") && d.state == DeviceState::Bound)
            .filter_map(|(index, d)| {
                d.driver_data::<NvmeDevice>().map(|inst| Target {
                    dev_index: index,
                    pci: inst.pci,
                    vendor: inst.vendor,
                    device: inst.device,
                    bar0: inst.bar0,
                    msix_table: inst.msix_table,
                })
            })
            .collect()
    })
}

/// MSI handler (runs with IF=0): a posted CQE is edge-signalled by MSI and
/// needs no device-side acknowledgement, so just wake the waiter; the CQE
/// itself is consumed by `consume_cqe` in the woken thread.
fn isr() {
    device::notify_io();
}

// ---------------------------------------------------------------------------
// Queue helpers
// ---------------------------------------------------------------------------

struct Cqe {
    _result: u32,
    cid: u16,
    /// Status code (bits 7:0 of the status field).
    sc: u16,
    /// Status code type (bits 10:8 of the status field).
    sct: u16,
}

/// Wait for the next completion queue entry at `head`, then advance the head
/// and flip the phase tag when the ring wraps.
fn consume_cqe(
    cq: &DmaBuffer,
    head: &mut u32,
    phase: &mut u32,
    depth: u32,
    timeout_us: u64,
) -> Result<Cqe> {
    let h = *head;
    let p = *phase;
    let mut got: Option<Cqe> = None;
    let ready = device::wait_until(timeout_us, || {
        let base = unsafe { cq.virt_ptr().add((h as usize) * 16) };
        let d3 = unsafe { core::ptr::read_volatile(base.add(12) as *const u32) };
        if ((d3 >> 16) & 1) == p {
            let result = unsafe { core::ptr::read_volatile(base as *const u32) };
            got = Some(Cqe {
                _result: result,
                cid: (d3 & 0xFFFF) as u16,
                sc: ((d3 >> 17) & 0xFF) as u16,
                sct: ((d3 >> 25) & 0x7) as u16,
            });
            true
        } else {
            false
        }
    });
    if !ready {
        return Err(
            Error::timeout("nvme: completion timed out").context(core::format_args!(
                "cq head {} phase {} depth {}",
                h,
                p,
                depth
            )),
        );
    }
    let cqe = got.ok_or(Error::internal("nvme: completion vanished"))?;
    *head += 1;
    if *head >= depth {
        *head = 0;
        *phase ^= 1;
    }
    Ok(cqe)
}

/// Write one 64-byte submission queue entry (16 dwords, little endian).
fn write_sqe(sq: &DmaBuffer, index: u32, entry: &[u32; 16]) {
    let base = unsafe { sq.virt_ptr().add((index as usize) * 64) };
    for (i, v) in entry.iter().enumerate() {
        // SAFETY: `sq` owns the queue page through the direct map.
        unsafe { core::ptr::write_volatile(base.add(i * 4) as *mut u32, *v) };
    }
}

/// Build a submission queue entry from the fields used by this driver.
// SQE fields are passed explicitly to keep the command layout visible.
#[allow(clippy::too_many_arguments)]
fn make_sqe(
    opcode: u8,
    cid: u16,
    nsid: u32,
    prp1: u64,
    prp2: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
) -> [u32; 16] {
    let mut e = [0u32; 16];
    e[0] = opcode as u32 | ((cid as u32) << 16);
    e[1] = nsid;
    e[6] = prp1 as u32;
    e[7] = (prp1 >> 32) as u32;
    e[8] = prp2 as u32;
    e[9] = (prp2 >> 32) as u32;
    e[10] = cdw10;
    e[11] = cdw11;
    e[12] = cdw12;
    e
}

fn rd_u8(p: *const u8, off: usize) -> u8 {
    // SAFETY: caller guarantees `off` is inside the identify buffer.
    unsafe { core::ptr::read_volatile(p.add(off)) }
}

fn rd_u32(p: *const u8, off: usize) -> u32 {
    let mut v = 0u32;
    for i in 0..4 {
        v |= (rd_u8(p, off + i) as u32) << (8 * i);
    }
    v
}

fn rd_u64(p: *const u8, off: usize) -> u64 {
    rd_u32(p, off) as u64 | ((rd_u32(p, off + 4) as u64) << 32)
}

/// Trim an ASCII, space/NUL-padded identify string and replace non-printable
/// bytes so it is safe to print and report.
fn trim_ascii(p: *const u8, off: usize, len: usize) -> String {
    let mut end = len;
    for i in 0..len {
        let b = rd_u8(p, off + i);
        if b == 0 {
            end = i;
            break;
        }
    }
    let mut s = String::new();
    for i in 0..end {
        let b = rd_u8(p, off + i);
        s.push(if (0x20..0x7F).contains(&b) {
            b as char
        } else {
            '?'
        });
    }
    while s.ends_with(' ') {
        s.pop();
    }
    s
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

struct NvmeInfo {
    serial: String,
    model: String,
    version_major: u32,
    version_minor: u32,
    namespaces: u32,
    nsze: u64,
    lba_size: u32,
    io_depth: u32,
    /// Completion delivery: "msi" (interrupt-driven) or "poll".
    irq: &'static str,
}

struct NvmeCtrl {
    bar: u64,
    /// Doorbell stride in bytes (`4 << CAP.DSTRD`).
    dstrd: u64,
    admin_sq: DmaBuffer,
    admin_cq: DmaBuffer,
    io_sq: DmaBuffer,
    io_cq: DmaBuffer,
    /// One-page DMA bounce buffer for I/O commands.
    io_data: DmaBuffer,
    admin_depth: u32,
    io_depth: u32,
    admin_sq_tail: u32,
    admin_cq_head: u32,
    admin_cq_phase: u32,
    io_sq_tail: u32,
    io_cq_head: u32,
    io_cq_phase: u32,
    cid: u16,
    nsid: u32,
    lba_size: usize,
    num_blocks: u64,
}

impl NvmeCtrl {
    fn next_cid(&mut self) -> u16 {
        self.cid = self.cid.wrapping_add(1);
        if self.cid == 0 {
            self.cid = 1;
        }
        self.cid
    }

    fn ring_sq(&self, qid: u32, tail: u32) {
        write32(self.bar, REG_DB_BASE + (2 * qid as u64) * self.dstrd, tail);
    }

    fn ring_cq(&self, qid: u32, head: u32) {
        write32(
            self.bar,
            REG_DB_BASE + (2 * qid as u64 + 1) * self.dstrd,
            head,
        );
    }

    fn admin_cmd(&mut self, entry: [u32; 16], timeout_us: u64) -> Result<Cqe> {
        let cid = (entry[0] >> 16) as u16;
        write_sqe(&self.admin_sq, self.admin_sq_tail, &entry);
        self.admin_sq_tail = (self.admin_sq_tail + 1) % self.admin_depth;
        self.ring_sq(0, self.admin_sq_tail);
        let mut head = self.admin_cq_head;
        let mut phase = self.admin_cq_phase;
        let cqe = consume_cqe(
            &self.admin_cq,
            &mut head,
            &mut phase,
            self.admin_depth,
            timeout_us,
        )?;
        self.admin_cq_head = head;
        self.admin_cq_phase = phase;
        self.ring_cq(0, head);
        if cqe.cid != cid {
            return Err(Error::corrupt("nvme: admin completion CID mismatch")
                .context(core::format_args!("want {} got {}", cid, cqe.cid)));
        }
        if cqe.sc != 0 || cqe.sct != 0 {
            kprintln!(
                "[nvme] admin command {:#x} failed: sct {} sc {}",
                entry[0] & 0xFF,
                cqe.sct,
                cqe.sc
            );
            return Err(
                Error::hardware("nvme: admin command failed").context(core::format_args!(
                    "opcode {:#x} sct {} sc {}",
                    entry[0] & 0xFF,
                    cqe.sct,
                    cqe.sc
                )),
            );
        }
        Ok(cqe)
    }

    fn io_cmd(&mut self, entry: [u32; 16], timeout_us: u64) -> Result<Cqe> {
        let cid = (entry[0] >> 16) as u16;
        write_sqe(&self.io_sq, self.io_sq_tail, &entry);
        self.io_sq_tail = (self.io_sq_tail + 1) % self.io_depth;
        self.ring_sq(1, self.io_sq_tail);
        let mut head = self.io_cq_head;
        let mut phase = self.io_cq_phase;
        let cqe = consume_cqe(
            &self.io_cq,
            &mut head,
            &mut phase,
            self.io_depth,
            timeout_us,
        )?;
        self.io_cq_head = head;
        self.io_cq_phase = phase;
        self.ring_cq(1, head);
        if cqe.cid != cid {
            return Err(Error::corrupt("nvme: I/O completion CID mismatch")
                .context(core::format_args!("want {} got {}", cid, cqe.cid)));
        }
        if cqe.sc != 0 || cqe.sct != 0 {
            kprintln!(
                "[nvme] I/O command {:#x} failed: sct {} sc {}",
                entry[0] & 0xFF,
                cqe.sct,
                cqe.sc
            );
            return Err(
                Error::hardware("nvme: I/O command failed").context(core::format_args!(
                    "opcode {:#x} sct {} sc {}",
                    entry[0] & 0xFF,
                    cqe.sct,
                    cqe.sc
                )),
            );
        }
        Ok(cqe)
    }

    fn bring_up(
        bar: u64,
        bar_len: u64,
        addr: pci::PciAddr,
        msix_table: Option<u64>,
    ) -> Result<(Self, NvmeInfo)> {
        // The vector is handed back through `irq_vector` so a failure after
        // MSI/MSI-X was enabled can mask the controller and free it again.
        let mut irq_vector: Option<u8> = None;
        match Self::bring_up_inner(bar, bar_len, addr, msix_table, &mut irq_vector) {
            Ok(pair) => Ok(pair),
            Err(e) => {
                if let Some(vector) = irq_vector {
                    write32(bar, REG_INTMS, 0xFFFF_FFFF);
                    crate::error::best_effort(interrupts::free_vector_with_handler(vector));
                }
                Err(e)
            }
        }
    }

    fn bring_up_inner(
        bar: u64,
        bar_len: u64,
        addr: pci::PciAddr,
        msix_table: Option<u64>,
        irq_vector: &mut Option<u8>,
    ) -> Result<(Self, NvmeInfo)> {
        let cap = read64(bar, REG_CAP);
        let mqes = ((cap & 0xFFFF) as u32) + 1;
        let dstrd = 4u64 << ((cap >> 32) & 0xF);
        let to = (cap >> 24) & 0xFF;
        let css = ((cap >> 37) & 0x7F) as u32;
        let mpsmin = ((cap >> 48) & 0xF) as u32;
        let version = read32(bar, REG_VS);

        if css & 1 == 0 {
            return Err(Error::unsupported("nvme: NVM command set not supported"));
        }
        if mpsmin > 0 {
            return Err(Error::unsupported("nvme: minimum page size above 4 KiB"));
        }
        if bar_len < REG_DB_BASE + 4 * dstrd {
            return Err(Error::corrupt("nvme: doorbells outside BAR0"));
        }
        let reset_timeout = (to.saturating_mul(500_000)).max(MIN_RESET_TIMEOUT_US);

        // 1. Disable the controller if it is already enabled.
        let cc = read32(bar, REG_CC);
        if cc & CC_EN != 0 {
            write32(bar, REG_CC, cc & !CC_EN);
            if !device::wait_until(reset_timeout, || read32(bar, REG_CSTS) & CSTS_RDY == 0) {
                return Err(Error::timeout("nvme: controller did not disable"));
            }
        }

        // 2. Admin queues (page-aligned, zeroed) + AQA/ASQ/ACQ.
        let admin_depth = core::cmp::min(mqes, ADMIN_DEPTH).max(2);
        let io_depth = core::cmp::min(mqes, IO_DEPTH).max(2);
        let admin_sq = DmaBuffer::alloc(1)?;
        admin_sq.zero();
        let admin_cq = DmaBuffer::alloc(1)?;
        admin_cq.zero();
        write32(bar, REG_AQA, ((admin_depth - 1) << 16) | (admin_depth - 1));
        write64(bar, REG_ASQ, admin_sq.phys());
        write64(bar, REG_ACQ, admin_cq.phys());

        // 3. Enable: NVM command set, 4 KiB pages, 64-byte SQEs, 16-byte CQEs.
        write32(
            bar,
            REG_CC,
            CC_EN | CC_CSS_NVM | CC_MPS_4K | CC_IOSQES_64 | CC_IOCQES_16,
        );
        if !device::wait_until(reset_timeout, || read32(bar, REG_CSTS) & CSTS_RDY != 0) {
            return Err(Error::timeout("nvme: controller did not become ready"));
        }

        // Interrupt delivery: on the APIC backend switch the function to
        // MSI-X (preferred; QEMU's NVMe exposes MSI-X only) or MSI and
        // unmask the controller; otherwise mask every vector so the polling
        // fallback raises nothing. Done before the first admin command so
        // admin completions are interrupt-driven too.
        let mut vector = None;
        if let Some(table_va) = msix_table {
            vector = device::try_enable_msix(addr, table_va, isr);
        }
        if vector.is_none() {
            vector = device::try_enable_msi(addr, isr);
        }
        *irq_vector = vector;
        if irq_vector.is_some() {
            write32(bar, REG_INTMC, 0xFFFF_FFFF);
        } else {
            write32(bar, REG_INTMS, 0xFFFF_FFFF);
        }

        let io_sq = DmaBuffer::alloc(1)?;
        io_sq.zero();
        let io_cq = DmaBuffer::alloc(1)?;
        io_cq.zero();
        let io_data = DmaBuffer::alloc(1)?;
        io_data.zero();

        let mut ctrl = NvmeCtrl {
            bar,
            dstrd,
            admin_sq,
            admin_cq,
            io_sq,
            io_cq,
            io_data,
            admin_depth,
            io_depth,
            admin_sq_tail: 0,
            admin_cq_head: 0,
            admin_cq_phase: 1,
            io_sq_tail: 0,
            io_cq_head: 0,
            io_cq_phase: 1,
            cid: 0,
            nsid: 1,
            lba_size: block::SECTOR_SIZE,
            num_blocks: 0,
        };

        // 4a. Identify Controller (CNS = 1, NSID = 0).
        let id = DmaBuffer::alloc(1)?;
        id.zero();
        let cid = ctrl.next_cid();
        let sqe = make_sqe(ADMIN_OP_IDENTIFY, cid, 0, id.phys(), 0, 1, 0, 0);
        let res = ctrl.admin_cmd(sqe, CMD_TIMEOUT_US);
        if let Err(e) = res {
            crate::error::best_effort(id.free());
            return Err(e);
        }
        let idp = id.virt_ptr() as *const u8;
        let serial = trim_ascii(idp, 4, 20);
        let model = trim_ascii(idp, 24, 40);
        let namespaces = rd_u32(idp, 516);
        id.free()?;

        // 4b. Identify Namespace 1 (CNS = 0, NSID = 1).
        let ns = DmaBuffer::alloc(1)?;
        ns.zero();
        let cid = ctrl.next_cid();
        let sqe = make_sqe(ADMIN_OP_IDENTIFY, cid, 1, ns.phys(), 0, 0, 0, 0);
        let res = ctrl.admin_cmd(sqe, CMD_TIMEOUT_US);
        if let Err(e) = res {
            crate::error::best_effort(ns.free());
            return Err(e);
        }
        let nsp = ns.virt_ptr() as *const u8;
        let nsze = rd_u64(nsp, 0);
        let flbas = rd_u8(nsp, 26) & 0x0F;
        let lbaf = rd_u32(nsp, 0x80 + 4 * flbas as usize);
        let ms = lbaf & 0xFFFF;
        let lbads = (lbaf >> 16) & 0xFF;
        ns.free()?;

        if !(9..=12).contains(&lbads) {
            return Err(Error::unsupported("nvme: unsupported LBA data size"));
        }
        let lba_size = 1usize << lbads;
        if ms != 0 {
            return Err(Error::unsupported("nvme: namespace metadata not supported"));
        }
        if nsze == 0 {
            return Err(Error::corrupt("nvme: namespace 1 has zero blocks"));
        }
        if lba_size > BOUNCE_BYTES || !BOUNCE_BYTES.is_multiple_of(lba_size) {
            return Err(Error::unsupported(
                "nvme: LBA size incompatible with 4 KiB page",
            ));
        }
        if namespaces == 0 {
            return Err(Error::corrupt("nvme: controller reports zero namespaces"));
        }
        ctrl.lba_size = lba_size;
        ctrl.num_blocks = nsze;

        // 5. Create I/O CQ (qid 1) and SQ (qid 1, paired with CQ 1).
        let cq_phys = ctrl.io_cq.phys();
        let cid = ctrl.next_cid();
        // cdw11: PC = 1 (physically contiguous), IEN = bit 1 (interrupts on
        // the I/O CQ only when MSI is active).
        let cq_flags = 1 | if irq_vector.is_some() { 2 } else { 0 };
        let sqe = make_sqe(
            ADMIN_OP_CREATE_CQ,
            cid,
            0,
            cq_phys,
            0,
            ((io_depth - 1) << 16) | 1,
            cq_flags,
            0,
        );
        ctrl.admin_cmd(sqe, CMD_TIMEOUT_US)?;

        let sq_phys = ctrl.io_sq.phys();
        let cid = ctrl.next_cid();
        let sqe = make_sqe(
            ADMIN_OP_CREATE_SQ,
            cid,
            0,
            sq_phys,
            0,
            ((io_depth - 1) << 16) | 1,
            1 | (1 << 16), // PC = 1, CQID = 1
            0,
        );
        ctrl.admin_cmd(sqe, CMD_TIMEOUT_US)?;

        let info = NvmeInfo {
            serial,
            model,
            version_major: (version >> 16) & 0xFFFF,
            version_minor: (version >> 8) & 0xFF,
            namespaces,
            nsze,
            lba_size: lba_size as u32,
            io_depth,
            irq: if irq_vector.is_some() { "msi" } else { "poll" },
        };
        Ok((ctrl, info))
    }
}

impl NvmeCtrl {
    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        block::validate_range(self.lba_size, self.num_blocks, lba, buf.len())?;
        let chunk_blocks = (BOUNCE_BYTES / self.lba_size) as u64;
        let mut done = 0usize;
        while done < buf.len() {
            let remain = ((buf.len() - done) / self.lba_size) as u64;
            let n = core::cmp::min(remain, chunk_blocks) as u32;
            let bytes = (n as usize) * self.lba_size;
            let cur_lba = lba + (done / self.lba_size) as u64;
            let cid = self.next_cid();
            let sqe = make_sqe(
                IO_OP_READ,
                cid,
                self.nsid,
                self.io_data.phys(),
                0,
                cur_lba as u32,
                (cur_lba >> 32) as u32,
                n - 1,
            );
            self.io_cmd(sqe, CMD_TIMEOUT_US).map_err(|e| {
                e.context(core::format_args!("nvme read lba {} blocks {}", cur_lba, n))
            })?;
            let src = self.io_data.virt_ptr();
            for (i, b) in buf[done..done + bytes].iter_mut().enumerate() {
                // SAFETY: `io_data` is one page; `bytes <= BOUNCE_BYTES`.
                *b = unsafe { core::ptr::read_volatile(src.add(i)) };
            }
            done += bytes;
        }
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        block::validate_range(self.lba_size, self.num_blocks, lba, buf.len())?;
        let chunk_blocks = (BOUNCE_BYTES / self.lba_size) as u64;
        let mut done = 0usize;
        while done < buf.len() {
            let remain = ((buf.len() - done) / self.lba_size) as u64;
            let n = core::cmp::min(remain, chunk_blocks) as u32;
            let bytes = (n as usize) * self.lba_size;
            let cur_lba = lba + (done / self.lba_size) as u64;
            let dst = self.io_data.virt_ptr();
            for i in 0..bytes {
                // SAFETY: `io_data` is one page; `bytes <= BOUNCE_BYTES`.
                unsafe { core::ptr::write_volatile(dst.add(i), buf[done + i]) };
            }
            let cid = self.next_cid();
            let sqe = make_sqe(
                IO_OP_WRITE,
                cid,
                self.nsid,
                self.io_data.phys(),
                0,
                cur_lba as u32,
                (cur_lba >> 32) as u32,
                n - 1,
            );
            self.io_cmd(sqe, CMD_TIMEOUT_US).map_err(|e| {
                e.context(core::format_args!(
                    "nvme write lba {} blocks {}",
                    cur_lba,
                    n
                ))
            })?;
            done += bytes;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        let cid = self.next_cid();
        let sqe = make_sqe(IO_OP_FLUSH, cid, self.nsid, 0, 0, 0, 0, 0);
        self.io_cmd(sqe, CMD_TIMEOUT_US)?;
        Ok(())
    }
}

/// Block-device handle registered for one NVMe controller. The controller
/// state itself lives in the owning `Device`'s driver data; this handle only
/// carries the registry metadata and resolves the controller on each call.
struct NvmeBlock {
    index: usize,
    name: &'static str,
    lba_size: usize,
    num_blocks: u64,
}

impl NvmeBlock {
    fn ctrl(&self) -> Result<Arc<Mutex<NvmeCtrl>>> {
        device::with_driver_data::<NvmeDevice, _>(self.index, |d| d.ctrl.clone())
            .flatten()
            .ok_or_else(|| {
                Error::missing("nvme: controller instance is not attached").context(
                    core::format_args!("device {} block {}", self.index, self.name),
                )
            })
    }
}

impl BlockDevice for NvmeBlock {
    fn name(&self) -> &'static str {
        self.name
    }

    fn block_size(&self) -> usize {
        self.lba_size
    }

    fn num_blocks(&self) -> u64 {
        self.num_blocks
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        let ctrl = self.ctrl()?;
        let mut guard = ctrl.lock();
        guard.read_blocks(lba, buf)
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        let ctrl = self.ctrl()?;
        let mut guard = ctrl.lock();
        guard.write_blocks(lba, buf)
    }

    fn flush(&mut self) -> Result<()> {
        let ctrl = self.ctrl()?;
        let mut guard = ctrl.lock();
        guard.flush()
    }
}

// ---------------------------------------------------------------------------
// Driver entry point
// ---------------------------------------------------------------------------

fn report_absent() {
    crate::report!("nvme.present", "0");
    crate::report!("nvme.namespaces", "0");
    crate::report!("nvme.nsze", "0");
    crate::report!("nvme.lba_size", "0");
    crate::report!("nvme.identify", "skipped");
    crate::report!("nvme.irq", "skipped");
    crate::report!("nvme.read", "skipped");
    crate::report!("nvme.write", "skipped");
    crate::report!("nvme.flush", "skipped");
    #[cfg(feature = "selftest")]
    crate::report!("nvme.selftest", "skipped");
}

fn report_failed() {
    crate::report!("nvme.present", "1");
    crate::report!("nvme.namespaces", "0");
    crate::report!("nvme.nsze", "0");
    crate::report!("nvme.lba_size", "0");
    crate::report!("nvme.identify", "failed");
    crate::report!("nvme.irq", "none");
    crate::report!("nvme.read", "skipped");
    crate::report!("nvme.write", "skipped");
    crate::report!("nvme.flush", "skipped");
    #[cfg(feature = "selftest")]
    crate::report!("nvme.selftest", "failed");
}

/// Bring up every bound NVMe controller and register each as a block device.
/// Runs from a thread context with interrupts enabled, after the self-tests.
/// The report keys describe the first controller that came up; additional
/// controllers are logged and registered as `nvme1`, `nvme2`, ...
pub fn init() -> Result<()> {
    let targets = find_controllers();
    if targets.is_empty() {
        kprintln!("[nvme] skipped (no NVMe controller)");
        report_absent();
        return Ok(());
    }
    let mut up = 0usize;
    for t in targets.iter() {
        if up >= MAX_CONTROLLERS {
            kprintln!(
                "[nvme] {:02x}:{:02x}.{} skipped (limit {} controllers)",
                t.pci.bus,
                t.pci.dev,
                t.pci.func,
                MAX_CONTROLLERS
            );
            continue;
        }
        let (ctrl, info) = match NvmeCtrl::bring_up(t.bar0.va, t.bar0.len, t.pci, t.msix_table) {
            Ok(pair) => pair,
            Err(e) => {
                kprintln!(
                    "[nvme] {:02x}:{:02x}.{} init failed: {}",
                    t.pci.bus,
                    t.pci.dev,
                    t.pci.func,
                    e
                );
                continue;
            }
        };
        let name = NAMES[up];
        // Single-core kernel: controllers are guarded by IRQ-safe locks, so
        // `Arc` only provides shared ownership (no cross-thread Send bound).
        #[allow(clippy::arc_with_non_send_sync)]
        let handle = Arc::new(Mutex::new(ctrl));
        let block_dev = NvmeBlock {
            index: t.dev_index,
            name,
            lba_size: info.lba_size as usize,
            num_blocks: info.nsze,
        };
        let idx = match block::register(Box::new(block_dev)) {
            Ok(i) => i,
            Err(e) => {
                kprintln!("[nvme] {} register failed: {}", name, e);
                continue;
            }
        };
        device::with_driver_data_mut::<NvmeDevice, _>(t.dev_index, |d| {
            d.ctrl = Some(handle);
            d.block = Some(idx);
            d.lba_size = info.lba_size as usize;
            d.num_blocks = info.nsze;
        });
        up += 1;

        kprintln!(
            "[nvme] {:02x}:{:02x}.{} {:04x}:{:04x} NVMe {}.{} ready: {} block(s) x {} B, serial \"{}\", model \"{}\", admin depth {}, io depth {}, block index {} ({})",
            t.pci.bus,
            t.pci.dev,
            t.pci.func,
            t.vendor,
            t.device,
            info.version_major,
            info.version_minor,
            info.nsze,
            info.lba_size,
            info.serial,
            info.model,
            ADMIN_DEPTH,
            info.io_depth,
            idx,
            name
        );
        if up == 1 {
            crate::report!("nvme.present", "1");
            crate::report!(
                "nvme.version",
                "{}.{}",
                info.version_major,
                info.version_minor
            );
            crate::report!("nvme.serial", "{}", info.serial);
            crate::report!("nvme.model", "{}", info.model);
            crate::report!("nvme.namespaces", "{}", info.namespaces);
            crate::report!("nvme.nsze", "{}", info.nsze);
            crate::report!("nvme.lba_size", "{}", info.lba_size);
            crate::report!("nvme.io_depth", "{}", info.io_depth);
            crate::report!("nvme.identify", "ok");
            crate::report!("nvme.irq", "{}", info.irq);
        }

        #[cfg(feature = "selftest")]
        {
            selftest(idx)?;
        }
    }
    if up == 0 {
        kprintln!("[nvme] no controller came up");
        report_failed();
    }
    Ok(())
}

/// Read/write/flush round-trip on the last LBA, restoring the original sector
/// afterwards so the disk content is unchanged.
#[cfg(feature = "selftest")]
fn selftest(id: block::DeviceId) -> Result<()> {
    use alloc::vec;
    let (name, bs, blocks) =
        block::info(id).ok_or(Error::missing("nvme selftest: device not registered"))?;
    if bs < block::SECTOR_SIZE || blocks < 4 {
        return Err(Error::corrupt("nvme selftest: namespace too small"));
    }
    let last = blocks - 1;
    let mut orig = vec![0u8; bs];
    block::read_blocks(id, last, &mut orig)?;
    let mut pattern = vec![0u8; bs];
    for (i, b) in pattern.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(31) ^ 0x5A;
    }
    block::write_blocks(id, last, &pattern)?;
    let mut back = vec![0u8; bs];
    block::read_blocks(id, last, &mut back)?;
    if back != pattern {
        return Err(Error::corrupt(
            "nvme selftest: readback mismatch after write",
        ));
    }
    block::flush(id)?;
    block::write_blocks(id, last, &orig)?;
    block::flush(id)?;
    let mut restored = vec![0u8; bs];
    block::read_blocks(id, last, &mut restored)?;
    if restored != orig {
        return Err(Error::corrupt("nvme selftest: restore failed"));
    }
    kprintln!(
        "[nvme] block io ok ({}: {} B blocks, {} blocks, read/write/flush round-trip on LBA {}, restored)",
        name,
        bs,
        blocks,
        last
    );
    crate::report!("nvme.read", "ok");
    crate::report!("nvme.write", "ok");
    crate::report!("nvme.flush", "ok");
    crate::report!("nvme.selftest", "ok");
    Ok(())
}
