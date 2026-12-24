//! AHCI (SATA) driver (stage 6b): HBA port bring-up + block device.
//!
//! Matches PCI class `01:06:01` (mass storage / SATA / AHCI 1.0). `probe()`
//! runs with interrupts disabled during `device::init`: it enables memory
//! decoding + bus mastering and validates the HBA capability/version
//! registers. `init()` runs from a thread context with interrupts enabled
//! (after the self-tests, so DMA buffers allocated here stay out of the
//! allocator-balance checks):
//!
//! 1. scan the implemented ports (`PI`) for a SATA disk (`PxSSTS.DET = 3`,
//!    `IPM = 1`, `PxSIG = 0x00000101`; ATAPI ports such as a CD-ROM are
//!    ignored), leaving the controller untouched when no disk is attached,
//! 2. stop the port's command/FIS engines, allocate the command list, FIS
//!    receive buffer, command table and a one-page bounce buffer
//!    (`DmaBuffer`), program `PxCLB`/`PxFB`,
//! 3. clear `PxIS`/`PxSERR`, enable `PxCMD.FRE` then `PxCMD.ST`,
//! 4. `IDENTIFY DEVICE` -> model/serial/sector count/LBA48/sector size,
//! 5. register the drive as a `BlockDevice` ("ahci0").
//!
//! I/O uses one page-sized bounce buffer (8 sectors at 512 B) with a single
//! PRDT entry and waits for `PxCI` to clear. On the APIC backend the port is
//! wired to MSI (vector from the device pool) with `PxIE`/`GHC.IE` enabled:
//! the ISR acknowledges the port's status bits and calls `device::notify_io`,
//! so `device::wait_until` wakes on the completion interrupt instead of the
//! 1 ms tick. On the legacy PIC backend (or when MSI is unavailable) the
//! driver keeps the polling fallback (`PxIE = 0`, `GHC.IE = 0`).
//! `READ DMA EXT`, `WRITE DMA EXT` and `FLUSH CACHE EXT` use 48-bit LBA.
//!
//! Self-test (only with `--features selftest`): reads the last LBA, writes a
//! pattern, reads it back, flushes, then restores the original sector so the
//! disk content is unchanged.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::arch::interrupts;
use crate::block::{self, BlockDevice};
use crate::drivers::device::{self, Device, DeviceState, MmioRegion};
use crate::drivers::pci;
use crate::error::{Error, Kind, Result};
use crate::kprintln;
use crate::mm::dma::DmaBuffer;
use crate::task::sync::Mutex;

pub const DRIVER: device::Driver = device::Driver {
    name: "ahci",
    rule: device::MatchRule::ClassProgIf(0x01, 0x06, 0x01),
    probe,
    start_phase: device::START_PHASE_STORAGE,
    start_thread: Some(init),
    poll: None,
};

// Generic host control registers (offsets from ABAR / BAR5).
const REG_CAP: u64 = 0x00;
const REG_GHC: u64 = 0x04;
const REG_PI: u64 = 0x0C;
const REG_VS: u64 = 0x10;

const GHC_IE: u32 = 1 << 1;
const GHC_AE: u32 = 1 << 31;

// Port register block: 0x100 + port * 0x80.
const PORT_BASE: u64 = 0x100;
const PORT_STRIDE: u64 = 0x80;
const PX_CLB: u64 = 0x00;
const PX_CLBU: u64 = 0x04;
const PX_FB: u64 = 0x08;
const PX_FBU: u64 = 0x0C;
const PX_IS: u64 = 0x10;
const PX_IE: u64 = 0x14;
const PX_CMD: u64 = 0x18;
const PX_TFD: u64 = 0x20;
const PX_SIG: u64 = 0x24;
const PX_SSTS: u64 = 0x28;
const PX_SERR: u64 = 0x30;
const PX_CI: u64 = 0x38;

const CMD_ST: u32 = 1 << 0;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;

const TFD_ERR: u32 = 1 << 0;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BSY: u32 = 1 << 7;

/// `PxIS` error bits: INFS (26), IFS (27), HBDS (28), HBFS (29), TFES (30).
const IS_ERR_MASK: u32 = (1 << 26) | (1 << 27) | (1 << 28) | (1 << 29) | (1 << 30);

/// `PxIE` bits enabled with MSI: D2H register FIS (command completion), PIO
/// setup, DMA setup, set-device-bits and the error bits.
const IE_D2H: u32 = 1 << 0;
const IE_PIO: u32 = 1 << 1;
const IE_DMA: u32 = 1 << 2;
const IE_SDB: u32 = 1 << 3;
const IE_MASK: u32 = IE_D2H | IE_PIO | IE_DMA | IE_SDB | IS_ERR_MASK;

/// `PxSIG` of an ATA/SATA disk (ATAPI is 0xEB140101 and is ignored).
const SIG_ATA: u32 = 0x0000_0101;

/// `PxSSTS`: device detected and Phy communication established.
const SSTS_DET_OK: u32 = 3;
/// `PxSSTS`: interface in active state.
const SSTS_IPM_ACTIVE: u32 = 1;

const ATA_CMD_IDENTIFY: u8 = 0xEC;
const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
const ATA_CMD_FLUSH_CACHE_EXT: u8 = 0xEA;

const CMD_TIMEOUT_US: u64 = 2_000_000;
/// Bounce buffer size (one page = 8 sectors at 512 B).
const BOUNCE_BYTES: usize = 4096;
/// Command table offset of the first PRDT entry (CFIS 64 B + ACMD 32 B + pad).
const PRDT_OFFSET: usize = 0x80;

fn read32(bar: u64, off: u64) -> u32 {
    // SAFETY: ABAR is mapped UC; all HBA registers are 32-bit aligned.
    unsafe { core::ptr::read_volatile((bar + off) as *const u32) }
}

fn write32(bar: u64, off: u64, value: u32) {
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile((bar + off) as *mut u32, value) };
}

fn port_base(port: u32) -> u64 {
    PORT_BASE + (port as u64) * PORT_STRIDE
}

// ---------------------------------------------------------------------------
// Interrupt wiring (MSI on the APIC backend, polling fallback otherwise)
// ---------------------------------------------------------------------------

/// Maximum number of AHCI controllers brought up (same policy as NVMe/xHCI).
const MAX_CONTROLLERS: usize = 4;
/// Block-device names assigned in bring-up order (unique registry names).
const NAMES: [&str; MAX_CONTROLLERS] = ["ahci0", "ahci1", "ahci2", "ahci3"];

/// ABAR/port each controller slot's ISR acknowledges (`IRQ_BAR[slot]` = 0
/// disables the handler). Each brought-up controller owns its own vector and
/// handler, so several controllers can be interrupt-driven at once.
static IRQ_BAR: [AtomicU64; MAX_CONTROLLERS] = [const { AtomicU64::new(0) }; MAX_CONTROLLERS];
static IRQ_PORT: [AtomicU32; MAX_CONTROLLERS] = [const { AtomicU32::new(0) }; MAX_CONTROLLERS];

/// MSI handler for controller `slot` (runs with IF=0): acknowledge the
/// completion/setup bits (RW1C) and wake any thread blocked in
/// `device::wait_until`. Error bits are left set so `issue()` can inspect and
/// clear them after waking.
fn isr_for(slot: usize) {
    let bar = IRQ_BAR[slot].load(Ordering::Acquire);
    if bar == 0 {
        return;
    }
    let port = IRQ_PORT[slot].load(Ordering::Acquire);
    let is = read32(bar, port_base(port) + PX_IS);
    let ack = is & !IS_ERR_MASK;
    if ack != 0 {
        write32(bar, port_base(port) + PX_IS, ack);
    }
    device::notify_io();
}

fn isr0() {
    isr_for(0);
}

fn isr1() {
    isr_for(1);
}

fn isr2() {
    isr_for(2);
}

fn isr3() {
    isr_for(3);
}

/// Vector handler registered for controller `slot` (`try_enable_msi` takes a
/// plain `fn()` with no context).
fn isr_handler(slot: usize) -> fn() {
    match slot {
        0 => isr0,
        1 => isr1,
        2 => isr2,
        _ => isr3,
    }
}

/// Wire the port to MSI and unmask its interrupt bits. Returns the allocated
/// vector when interrupt delivery is active; `None` keeps the polling
/// fallback (`PxIE` and `GHC.IE` stay clear).
fn enable_irq(bar: u64, port: u32, addr: pci::PciAddr, slot: usize) -> Option<u8> {
    let vector = device::try_enable_msi(addr, isr_handler(slot))?;
    IRQ_PORT[slot].store(port, Ordering::Release);
    IRQ_BAR[slot].store(bar, Ordering::Release);
    let ghc = read32(bar, REG_GHC);
    write32(bar, REG_GHC, ghc | GHC_AE | GHC_IE);
    write32(bar, port_base(port) + PX_IE, IE_MASK);
    Some(vector)
}

/// Undo [`enable_irq`] when bring-up fails afterwards.
fn disable_irq(bar: u64, port: u32, vector: u8, slot: usize) {
    write32(bar, port_base(port) + PX_IE, 0);
    let ghc = read32(bar, REG_GHC);
    write32(bar, REG_GHC, (ghc | GHC_AE) & !GHC_IE);
    IRQ_BAR[slot].store(0, Ordering::Release);
    IRQ_PORT[slot].store(0, Ordering::Release);
    crate::error::best_effort(interrupts::free_vector_with_handler(vector));
}

// ---------------------------------------------------------------------------
// Probe (IF=0, device::init) and controller lookup
// ---------------------------------------------------------------------------

/// Bind probe: enable memory decoding + bus mastering and validate CAP/VS.
/// Ports are inspected and initialised later in `init()`.
pub fn probe(dev: &mut Device) -> Result<()> {
    let bar = *dev
        .find_mmio(5)
        .ok_or(Error::missing("ahci: ABAR (BAR5) MMIO not mapped"))?;
    if bar.len < PORT_BASE + PORT_STRIDE {
        return Err(Error::corrupt("ahci: ABAR too small for port registers"));
    }
    pci::enable_mem(dev.pci);
    pci::enable_bus_master(dev.pci);

    let cap = read32(bar.va, REG_CAP);
    let ports = ((cap & 0x1F) + 1) as u64;
    if bar.len < PORT_BASE + ports * PORT_STRIDE {
        return Err(Error::corrupt(
            "ahci: ABAR does not cover implemented ports",
        ));
    }
    let vs = read32(bar.va, REG_VS);
    if (vs >> 16) == 0 {
        return Err(Error::corrupt("ahci: invalid version register"));
    }
    dev.set_driver_data(AhciDevice {
        pci: dev.pci,
        vendor: dev.vendor,
        device: dev.device,
        bar5: bar,
        ctrl: None,
        block: None,
        lba_size: 0,
        num_blocks: 0,
    });
    Ok(())
}

/// Per-device driver state: the descriptor attached by `probe` plus the
/// runtime controller handle attached by `init` once the port is up. The
/// device table is the single owner of every AHCI instance.
pub struct AhciDevice {
    pci: pci::PciAddr,
    vendor: u16,
    device: u16,
    bar5: MmioRegion,
    ctrl: Option<Arc<Mutex<AhciCtrl>>>,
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
    bar5: MmioRegion,
}

/// Collect every PCI function bound to the AHCI driver (device-table order).
fn find_controllers() -> Vec<Target> {
    device::with_devices(|devs| {
        devs.iter()
            .enumerate()
            .filter(|(_, d)| d.driver == Some("ahci") && d.state == DeviceState::Bound)
            .filter_map(|(index, d)| {
                d.driver_data::<AhciDevice>().map(|inst| Target {
                    dev_index: index,
                    pci: inst.pci,
                    vendor: inst.vendor,
                    device: inst.device,
                    bar5: inst.bar5,
                })
            })
            .collect()
    })
}

/// True when an implemented port reports a detected, active device
/// (`PxSSTS.DET = 3`, `IPM = 1`). The device type is checked later from
/// `PxSIG`, which is only valid once the port engine runs.
fn port_has_device(bar: u64, port: u32) -> bool {
    let ssts = read32(bar, port_base(port) + PX_SSTS);
    (ssts & 0xF) == SSTS_DET_OK && ((ssts >> 8) & 0xF) == SSTS_IPM_ACTIVE
}

fn rd_u8(p: *const u8, off: usize) -> u8 {
    // SAFETY: caller guarantees `off` is inside the identify buffer.
    unsafe { core::ptr::read_volatile(p.add(off)) }
}

fn rd_u16(p: *const u8, off: usize) -> u16 {
    rd_u8(p, off) as u16 | ((rd_u8(p, off + 1) as u16) << 8)
}

/// Decode an ATA identify string (words are big-endian byte pairs, padded
/// with spaces); non-printable bytes become '?'.
fn ata_string(p: *const u8, first_word: usize, words: usize) -> String {
    let mut s = String::new();
    for w in 0..words {
        for k in 0..2 {
            let off = (first_word + w) * 2 + (1 - k);
            let b = rd_u8(p, off);
            let ch = if b == 0 {
                ' '
            } else if (0x20..0x7F).contains(&b) {
                b as char
            } else {
                '?'
            };
            s.push(ch);
        }
    }
    while s.ends_with(' ') {
        s.pop();
    }
    s
}

fn version_string(vs: u32) -> String {
    let major = (vs >> 16) & 0xFFFF;
    let minor_hi = (vs >> 8) & 0xFF;
    let minor_lo = vs & 0xFF;
    if minor_lo != 0 {
        alloc::format!("{}.{}.{}", major, minor_hi, minor_lo)
    } else {
        alloc::format!("{}.{}", major, minor_hi)
    }
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

struct AhciInfo {
    version: String,
    port: u32,
    speed: u32,
    serial: String,
    model: String,
    sectors: u64,
    lba_size: u32,
    /// Completion delivery: "msi" (interrupt-driven) or "poll".
    irq: &'static str,
}

struct AhciCtrl {
    bar: u64,
    port: u32,
    cmd_list: DmaBuffer,
    fis: DmaBuffer,
    cmd_table: DmaBuffer,
    io_data: DmaBuffer,
    lba_size: usize,
    num_blocks: u64,
}

impl AhciCtrl {
    fn read_port(&self, off: u64) -> u32 {
        read32(self.bar, port_base(self.port) + off)
    }

    fn write_port(&self, off: u64, value: u32) {
        write32(self.bar, port_base(self.port) + off, value);
    }

    /// Stop the port command engine and FIS receive engine.
    fn stop_engines(&mut self) -> Result<()> {
        let cmd = self.read_port(PX_CMD);
        if cmd & CMD_ST != 0 {
            self.write_port(PX_CMD, cmd & !CMD_ST);
            if !device::wait_until(CMD_TIMEOUT_US, || self.read_port(PX_CMD) & CMD_CR == 0) {
                return Err(Error::timeout("ahci: command engine did not stop"));
            }
        }
        let cmd = self.read_port(PX_CMD);
        if cmd & CMD_FRE != 0 {
            self.write_port(PX_CMD, cmd & !CMD_FRE);
            if !device::wait_until(CMD_TIMEOUT_US, || self.read_port(PX_CMD) & CMD_FR == 0) {
                return Err(Error::timeout("ahci: FIS receive did not stop"));
            }
        }
        Ok(())
    }

    /// Start the FIS receive engine, then the command engine.
    fn start_engines(&mut self) -> Result<()> {
        let cmd = self.read_port(PX_CMD) | CMD_FRE;
        self.write_port(PX_CMD, cmd);
        if !device::wait_until(CMD_TIMEOUT_US, || self.read_port(PX_CMD) & CMD_FR != 0) {
            return Err(Error::timeout("ahci: FIS receive did not start"));
        }
        let cmd = self.read_port(PX_CMD) | CMD_ST;
        self.write_port(PX_CMD, cmd);
        Ok(())
    }

    /// Issue one ATA command through command slot 0 and poll `PxCI` until it
    /// completes. `data_bytes == 0` means no data transfer (e.g. flush);
    /// otherwise the transfer goes through `io_data` (one PRDT entry).
    fn issue(
        &mut self,
        cmd: u8,
        device: u8,
        lba: u64,
        count: u16,
        write: bool,
        data_bytes: usize,
    ) -> Result<()> {
        if !device::wait_until(CMD_TIMEOUT_US, || {
            let tfd = self.read_port(PX_TFD);
            tfd & (TFD_BSY | TFD_DRQ) == 0
        }) {
            return Err(
                Error::timeout("ahci: device stayed busy").context(core::format_args!(
                    "port {} cmd {:#x} lba {}",
                    self.port,
                    cmd,
                    lba
                )),
            );
        }
        self.write_port(PX_IS, 0xFFFF_FFFF);
        self.write_port(PX_SERR, 0xFFFF_FFFF);

        // Command FIS (H2D register FIS, 64 bytes; only the first 16 used).
        let p = self.cmd_table.virt_ptr();
        for i in 0..64usize {
            // SAFETY: `cmd_table` owns a zeroed page.
            unsafe { core::ptr::write_volatile(p.add(i), 0) };
        }
        let lb = lba.to_le_bytes();
        // SAFETY: as above.
        unsafe {
            core::ptr::write_volatile(p.add(0), 0x27); // FIS type: register H2D
            core::ptr::write_volatile(p.add(1), 0x80); // C = 1 (command)
            core::ptr::write_volatile(p.add(2), cmd);
            core::ptr::write_volatile(p.add(3), 0); // features low
            core::ptr::write_volatile(p.add(4), lb[0]);
            core::ptr::write_volatile(p.add(5), lb[1]);
            core::ptr::write_volatile(p.add(6), lb[2]);
            core::ptr::write_volatile(p.add(7), device);
            core::ptr::write_volatile(p.add(8), lb[3]);
            core::ptr::write_volatile(p.add(9), lb[4]);
            core::ptr::write_volatile(p.add(10), lb[5]);
            core::ptr::write_volatile(p.add(11), 0); // features high
            core::ptr::write_volatile(p.add(12), (count & 0xFF) as u8);
            core::ptr::write_volatile(p.add(13), (count >> 8) as u8);
            core::ptr::write_volatile(p.add(14), 0);
            core::ptr::write_volatile(p.add(15), 0);
        }

        let prdtl: u32 = if data_bytes > 0 {
            let pr = unsafe { p.add(PRDT_OFFSET) };
            let phys = self.io_data.phys();
            // PRDT entry: DBA (0..7), reserved (8..11), DBC (12..15).
            // SAFETY: PRDT entry lives at 0x80 inside the command table page.
            unsafe {
                core::ptr::write_volatile(pr as *mut u32, phys as u32);
                core::ptr::write_volatile(pr.add(4) as *mut u32, (phys >> 32) as u32);
                core::ptr::write_volatile(pr.add(8) as *mut u32, 0);
                core::ptr::write_volatile(pr.add(12) as *mut u32, (data_bytes - 1) as u32);
            }
            1
        } else {
            0
        };

        // Command header slot 0: CFL=5 dwords, W=host->device, PRDTL.
        let ct_phys = self.cmd_table.phys();
        let hdr = 5u32 | if write { 1 << 6 } else { 0 } | (prdtl << 16);
        let cl = self.cmd_list.virt_ptr();
        // SAFETY: `cmd_list` owns a page; slot 0 is 32 bytes.
        unsafe {
            core::ptr::write_volatile(cl as *mut u32, hdr);
            core::ptr::write_volatile(cl.add(4) as *mut u32, 0); // PRDBC
            core::ptr::write_volatile(cl.add(8) as *mut u32, ct_phys as u32);
            core::ptr::write_volatile(cl.add(12) as *mut u32, (ct_phys >> 32) as u32);
            for i in 4..8usize {
                core::ptr::write_volatile(cl.add(i * 4) as *mut u32, 0);
            }
        }

        self.write_port(PX_CI, 1);
        let done = device::wait_until(CMD_TIMEOUT_US, || self.read_port(PX_CI) & 1 == 0);
        let is = self.read_port(PX_IS);
        let tfd = self.read_port(PX_TFD);
        self.write_port(PX_IS, 0xFFFF_FFFF);
        if !done {
            return Err(
                Error::timeout("ahci: command timed out").context(core::format_args!(
                    "port {} cmd {:#x} lba {}",
                    self.port,
                    cmd,
                    lba
                )),
            );
        }
        if is & IS_ERR_MASK != 0 || tfd & TFD_ERR != 0 {
            let serr = self.read_port(PX_SERR);
            kprintln!(
                "[ahci] command {:#x} failed: is {:#x} tfd {:#x} serr {:#x}",
                cmd,
                is,
                tfd,
                serr
            );
            self.write_port(PX_SERR, 0xFFFF_FFFF);
            return Err(
                Error::hardware("ahci: command failed").context(core::format_args!(
                    "port {} cmd {:#x} lba {} is {:#x} tfd {:#x} serr {:#x}",
                    self.port,
                    cmd,
                    lba,
                    is,
                    tfd,
                    serr
                )),
            );
        }
        Ok(())
    }

    fn bring_up(bar: u64, port: u32, addr: pci::PciAddr, slot: usize) -> Result<(Self, AhciInfo)> {
        let vs = read32(bar, REG_VS);
        let ghc = read32(bar, REG_GHC);
        // Enable AHCI mode with interrupts still masked; `enable_irq` turns
        // them on once the port is wired to a vector.
        let want = (ghc | GHC_AE) & !GHC_IE;
        if want != ghc {
            write32(bar, REG_GHC, want);
        }
        let ssts = read32(bar, port_base(port) + PX_SSTS);
        let speed = (ssts >> 4) & 0xF;

        let cmd_list = DmaBuffer::alloc(1)?;
        cmd_list.zero();
        let fis = DmaBuffer::alloc(1)?;
        fis.zero();
        let cmd_table = DmaBuffer::alloc(1)?;
        cmd_table.zero();
        let io_data = DmaBuffer::alloc(1)?;
        io_data.zero();

        let mut ctrl = AhciCtrl {
            bar,
            port,
            cmd_list,
            fis,
            cmd_table,
            io_data,
            lba_size: block::SECTOR_SIZE,
            num_blocks: 0,
        };

        ctrl.stop_engines()?;
        ctrl.write_port(PX_IE, 0);
        ctrl.write_port(PX_IS, 0xFFFF_FFFF);
        ctrl.write_port(PX_SERR, 0xFFFF_FFFF);
        ctrl.write_port(PX_CLB, ctrl.cmd_list.phys() as u32);
        ctrl.write_port(PX_CLBU, (ctrl.cmd_list.phys() >> 32) as u32);
        ctrl.write_port(PX_FB, ctrl.fis.phys() as u32);
        ctrl.write_port(PX_FBU, (ctrl.fis.phys() >> 32) as u32);
        ctrl.start_engines()?;
        // PxSIG is only valid while the port engine is running: reject ATAPI
        // (CD-ROM) and other non-ATA devices before issuing any command.
        if ctrl.read_port(PX_SIG) != SIG_ATA {
            crate::error::best_effort(ctrl.stop_engines());
            return Err(Error::missing("ahci: port holds a non-ATA device"));
        }

        // Interrupt-driven completions from here on when MSI is available.
        let irq = enable_irq(bar, port, addr, slot);
        match ctrl.identify(vs, speed) {
            Ok(mut info) => {
                info.irq = if irq.is_some() { "msi" } else { "poll" };
                Ok((ctrl, info))
            }
            Err(e) => {
                if let Some(vector) = irq {
                    disable_irq(bar, port, vector, slot);
                }
                crate::error::best_effort(ctrl.stop_engines());
                Err(e)
            }
        }
    }

    /// `IDENTIFY DEVICE` and geometry decoding (runs with the port engine up
    /// and, when available, the completion interrupt already armed).
    fn identify(&mut self, vs: u32, speed: u32) -> Result<AhciInfo> {
        // IDENTIFY DEVICE (512 bytes into the bounce buffer).
        self.issue(ATA_CMD_IDENTIFY, 0xA0, 0, 0, false, 512)?;
        let p = self.io_data.virt_ptr() as *const u8;
        let word0 = rd_u16(p, 0);
        if word0 & 0x8000 != 0 {
            return Err(Error::unsupported("ahci: ATAPI device is not a disk"));
        }
        let w83 = rd_u16(p, 83 * 2);
        if w83 & (1 << 10) == 0 {
            return Err(Error::unsupported("ahci: LBA48 not supported"));
        }
        let sectors = rd_u16(p, 100 * 2) as u64
            | ((rd_u16(p, 101 * 2) as u64) << 16)
            | ((rd_u16(p, 102 * 2) as u64) << 32)
            | ((rd_u16(p, 103 * 2) as u64) << 48);
        if sectors == 0 {
            return Err(Error::corrupt("ahci: identify reports zero sectors"));
        }
        // Word 106: valid logical sector size (bits 15:14 = 01b).
        let w106 = rd_u16(p, 106 * 2);
        let mut lba_size = block::SECTOR_SIZE;
        if (w106 & 0xC000) == 0x4000 {
            let exp = (w106 & 0xF) as u32;
            if exp > 3 {
                return Err(Error::unsupported("ahci: unsupported logical sector size"));
            }
            lba_size = 512usize << exp;
        }
        if lba_size > BOUNCE_BYTES || !BOUNCE_BYTES.is_multiple_of(lba_size) {
            return Err(Error::unsupported(
                "ahci: sector size incompatible with 4 KiB page",
            ));
        }
        let serial = ata_string(p, 10, 10);
        let model = ata_string(p, 27, 20);
        self.lba_size = lba_size;
        self.num_blocks = sectors;

        Ok(AhciInfo {
            version: version_string(vs),
            port: self.port,
            speed,
            serial,
            model,
            sectors,
            lba_size: lba_size as u32,
            irq: "poll",
        })
    }
}

impl AhciCtrl {
    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        block::validate_range(self.lba_size, self.num_blocks, lba, buf.len())?;
        let chunk_blocks = (BOUNCE_BYTES / self.lba_size) as u64;
        let mut done = 0usize;
        while done < buf.len() {
            let remain = ((buf.len() - done) / self.lba_size) as u64;
            let n = core::cmp::min(remain, chunk_blocks) as u32;
            let bytes = (n as usize) * self.lba_size;
            let cur_lba = lba + (done / self.lba_size) as u64;
            self.issue(ATA_CMD_READ_DMA_EXT, 0x40, cur_lba, n as u16, false, bytes)?;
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
            self.issue(ATA_CMD_WRITE_DMA_EXT, 0x40, cur_lba, n as u16, true, bytes)?;
            done += bytes;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.issue(ATA_CMD_FLUSH_CACHE_EXT, 0x40, 0, 0, false, 0)
    }
}

/// Block-device handle registered for one AHCI disk. The controller state
/// lives in the owning `Device`'s driver data; this handle only carries the
/// registry metadata and resolves the controller on each call.
struct AhciBlock {
    index: usize,
    name: &'static str,
    lba_size: usize,
    num_blocks: u64,
}

impl AhciBlock {
    fn ctrl(&self) -> Result<Arc<Mutex<AhciCtrl>>> {
        device::with_driver_data::<AhciDevice, _>(self.index, |d| d.ctrl.clone())
            .flatten()
            .ok_or_else(|| {
                Error::missing("ahci: controller instance is not attached").context(
                    core::format_args!("device {} block {}", self.index, self.name),
                )
            })
    }
}

impl BlockDevice for AhciBlock {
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
    crate::report!("ahci.present", "0");
    crate::report!("ahci.port", "0");
    crate::report!("ahci.type", "none");
    crate::report!("ahci.sectors", "0");
    crate::report!("ahci.lba_size", "0");
    crate::report!("ahci.identify", "skipped");
    crate::report!("ahci.irq", "skipped");
    crate::report!("ahci.read", "skipped");
    crate::report!("ahci.write", "skipped");
    crate::report!("ahci.flush", "skipped");
    #[cfg(feature = "selftest")]
    crate::report!("ahci.selftest", "skipped");
}

fn report_failed(port: u32) {
    crate::report!("ahci.present", "1");
    crate::report!("ahci.port", "{}", port);
    crate::report!("ahci.type", "sata");
    crate::report!("ahci.sectors", "0");
    crate::report!("ahci.lba_size", "0");
    crate::report!("ahci.identify", "failed");
    crate::report!("ahci.irq", "none");
    crate::report!("ahci.read", "skipped");
    crate::report!("ahci.write", "skipped");
    crate::report!("ahci.flush", "skipped");
    #[cfg(feature = "selftest")]
    crate::report!("ahci.selftest", "failed");
}

fn speed_text(spd: u32) -> &'static str {
    match spd {
        1 => "1.5 Gb/s",
        2 => "3 Gb/s",
        3 => "6 Gb/s",
        _ => "unknown speed",
    }
}

/// Bring up the first SATA disk on every bound AHCI controller and register
/// each as a block device. Runs from a thread context with interrupts enabled,
/// after the self-tests. Report keys describe the first disk that came up;
/// additional controllers are logged and registered as `ahci1`, `ahci2`, ...
pub fn init() -> Result<()> {
    let targets = find_controllers();
    if targets.is_empty() {
        kprintln!("[ahci] skipped (no AHCI controller)");
        report_absent();
        return Ok(());
    }
    let mut up = 0usize;
    let mut failed_port: Option<u32> = None;
    for t in targets.iter() {
        if up >= MAX_CONTROLLERS {
            kprintln!(
                "[ahci] {:02x}:{:02x}.{} skipped (limit {} controllers)",
                t.pci.bus,
                t.pci.dev,
                t.pci.func,
                MAX_CONTROLLERS
            );
            continue;
        }
        let bar5 = t.bar5;
        let cap = read32(bar5.va, REG_CAP);
        let pi = read32(bar5.va, REG_PI);
        let count = ((cap & 0x1F) + 1).min(32);
        let mut chosen: Option<(AhciCtrl, AhciInfo)> = None;
        for p in 0..count {
            if pi & (1 << p) == 0 || !port_has_device(bar5.va, p) {
                continue;
            }
            match AhciCtrl::bring_up(bar5.va, p, t.pci, up) {
                Ok(pair) => {
                    chosen = Some(pair);
                    break;
                }
                // A non-ATA device (e.g. the boot CD-ROM) is simply not our disk.
                Err(e) if e.kind() == Kind::Missing => {}
                Err(e) => {
                    kprintln!(
                        "[ahci] {:02x}:{:02x}.{} port {} init failed: {}",
                        t.pci.bus,
                        t.pci.dev,
                        t.pci.func,
                        p,
                        e
                    );
                    failed_port = Some(p);
                }
            }
        }
        let Some((ctrl, info)) = chosen else {
            continue;
        };
        let name = NAMES[up];
        // Single-core kernel: controllers are guarded by IRQ-safe locks, so
        // `Arc` only provides shared ownership (no cross-thread Send bound).
        #[allow(clippy::arc_with_non_send_sync)]
        let handle = Arc::new(Mutex::new(ctrl));
        let block_dev = AhciBlock {
            index: t.dev_index,
            name,
            lba_size: info.lba_size as usize,
            num_blocks: info.sectors,
        };
        let idx = match block::register(Box::new(block_dev)) {
            Ok(i) => i,
            Err(e) => {
                kprintln!("[ahci] {} register failed: {}", name, e);
                failed_port = Some(info.port);
                continue;
            }
        };
        device::with_driver_data_mut::<AhciDevice, _>(t.dev_index, |d| {
            d.ctrl = Some(handle);
            d.block = Some(idx);
            d.lba_size = info.lba_size as usize;
            d.num_blocks = info.sectors;
        });
        up += 1;

        kprintln!(
            "[ahci] {:02x}:{:02x}.{} {:04x}:{:04x} AHCI {} ready: port {}, {} block(s) x {} B, {}, serial \"{}\", model \"{}\", block index {} ({})",
            t.pci.bus,
            t.pci.dev,
            t.pci.func,
            t.vendor,
            t.device,
            info.version,
            info.port,
            info.sectors,
            info.lba_size,
            speed_text(info.speed),
            info.serial,
            info.model,
            idx,
            name
        );
        if up == 1 {
            crate::report!("ahci.present", "1");
            crate::report!("ahci.version", "{}", info.version);
            crate::report!("ahci.port", "{}", info.port);
            crate::report!("ahci.type", "sata");
            crate::report!("ahci.speed", "{}", info.speed);
            crate::report!("ahci.sectors", "{}", info.sectors);
            crate::report!("ahci.lba_size", "{}", info.lba_size);
            crate::report!("ahci.serial", "{}", info.serial);
            crate::report!("ahci.model", "{}", info.model);
            crate::report!("ahci.identify", "ok");
            crate::report!("ahci.irq", "{}", info.irq);
        }

        #[cfg(feature = "selftest")]
        {
            selftest(idx)?;
        }
    }
    if up == 0 {
        if let Some(p) = failed_port {
            report_failed(p);
        } else {
            kprintln!("[ahci] skipped (no SATA disk attached)");
            report_absent();
        }
    }
    Ok(())
}

/// Read/write/flush round-trip on the last LBA, restoring the original sector
/// afterwards so the disk content is unchanged.
#[cfg(feature = "selftest")]
fn selftest(id: block::DeviceId) -> Result<()> {
    use alloc::vec;
    let (name, bs, blocks) =
        block::info(id).ok_or(Error::missing("ahci selftest: device not registered"))?;
    if bs < block::SECTOR_SIZE || blocks < 4 {
        return Err(Error::corrupt("ahci selftest: disk too small"));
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
            "ahci selftest: readback mismatch after write",
        ));
    }
    block::flush(id)?;
    block::write_blocks(id, last, &orig)?;
    block::flush(id)?;
    let mut restored = vec![0u8; bs];
    block::read_blocks(id, last, &mut restored)?;
    if restored != orig {
        return Err(Error::corrupt("ahci selftest: restore failed"));
    }
    kprintln!(
        "[ahci] block io ok ({}: {} B blocks, {} blocks, read/write/flush round-trip on LBA {}, restored)",
        name,
        bs,
        blocks,
        last
    );
    crate::report!("ahci.read", "ok");
    crate::report!("ahci.write", "ok");
    crate::report!("ahci.flush", "ok");
    crate::report!("ahci.selftest", "ok");
    Ok(())
}
