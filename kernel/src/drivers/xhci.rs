//! xHCI (USB 3.x host controller) driver skeleton (stage 5b).
//!
//! Matches any PCI function of class `0c:03` with programming interface
//! `0x30` (USB xHCI, including QEMU's `qemu-xhci` 1b36:000d). `probe()` runs
//! with interrupts disabled during `device::init`: it only enables memory
//! decoding / bus mastering and validates the capability registers.
//!
//! The controller itself is reset and started in `init()`, from a thread
//! context with interrupts enabled *after* the interrupt self-tests (which
//! expect an empty vector pool):
//! 1. halt (`USBCMD.RS=0` -> `USBSTS.HCH=1`) and reset (`USBCMD.HCRST`),
//! 2. allocate and keep alive the DMA rings: DCBAA, Command Ring (256 TRBs,
//!    the last slot is the Link TRB), Event Ring Segment Table (1 entry) and
//!    Event Ring (256 TRBs),
//! 3. program CONFIG / DCBAAP / CRCR / interrupter 0 (IMOD, ERSTSZ, ERSTBA,
//!    ERDP) and the interrupt source (MSI-X entry 0, else MSI; APIC backend
//!    only -- the legacy PIC backend has no MSI, so it runs polled),
//! 4. set `USBCMD.RS=1` and wait for `HCH=0` / `CNR=0`,
//! 5. issue a No-Op command and wait for its Command Completion Event.
//!
//! The ISR only acknowledges `USBSTS.EINT` / `IMAN` and raises
//! `EVENT_PENDING`; `poll()` (thread context) consumes the event ring,
//! clears EHB and advances ERDP. `send_command()` waits for its completion
//! event by polling the event ring, so it works with or without interrupts.
//!
//! Note on `IMAN`: the xHCI spec puts IE in bit 0 and IP (RW1C) in bit 1,
//! while QEMU's `hcd-xhci` swaps them (bit 0 IP, bit 1 IE). Every write here
//! sets `IMAN_IE | IMAN_IP` (0x3), which means "enable interrupts, clear
//! pending" under both layouts.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::apic;
use crate::device::{self, Device, DeviceState, Driver, MatchRule};
use crate::dma::DmaBuffer;
use crate::error::{Error, Result};
use crate::interrupts;
use crate::kprintln;
use crate::pci;
use crate::sync::SpinLock;

// Capability registers (BAR0 offsets).
const CAP_CAPLENGTH: u64 = 0x00;
const CAP_HCSPARAMS1: u64 = 0x04;
const CAP_HCCPARAMS1: u64 = 0x10;
const CAP_DBOFF: u64 = 0x14;
const CAP_RTSOFF: u64 = 0x18;

// Operational registers (relative to BAR0 + CAPLENGTH).
const OP_USBCMD: u64 = 0x00;
const OP_USBSTS: u64 = 0x04;
const OP_CRCR: u64 = 0x18;
const OP_DCBAAP: u64 = 0x30;
const OP_CONFIG: u64 = 0x38;
const OP_PORTSC: u64 = 0x400;
const PORTSC_CCS: u32 = 1 << 0;

const CMD_RS: u32 = 1 << 0;
const CMD_HCRST: u32 = 1 << 1;
const CMD_INTE: u32 = 1 << 2;

const STS_HCH: u32 = 1 << 0;
const STS_EINT: u32 = 1 << 3;
const STS_CNR: u32 = 1 << 11;

// Runtime registers: interrupter 0 starts at RTSOFF + 0x20.
const RT_IR0: u64 = 0x20;
const IR_IMAN: u64 = 0x00;
const IR_IMOD: u64 = 0x04;
const IR_ERSTSZ: u64 = 0x08;
const IR_ERSTBA: u64 = 0x10;
const IR_ERDP: u64 = 0x18;
/// Bytes covered by interrupter 0 (IMAN..ERDP).
const RT_IR0_SPAN: u64 = 0x20;

// IMAN: spec has IE = bit 0, IP (RW1C) = bit 1; QEMU swaps the two bits.
// Always write both bits: "IE=1, clear IP" under either layout.
const IMAN_IE: u32 = 1 << 0;
const IMAN_IP: u32 = 1 << 1;
const IMAN_ENABLE_CLEAR: u32 = IMAN_IE | IMAN_IP;

// TRB control field: bits 15:10 = TRB type, bit 0 = cycle, bit 1 = TC (Link).
const TRB_TYPE_SHIFT: u32 = 10;
const TRB_LINK: u32 = 6;
const TRB_NOOP_CMD: u32 = 23;
const TRB_CMD_COMPLETION: u32 = 33;
const LINK_TC: u32 = 1 << 1;

/// TRBs per ring (16 bytes each -> one 4 KiB page).
const RING_TRBS: usize = 256;
/// Usable command slots: the last TRB of the command ring is the Link TRB.
const CMD_SLOTS: usize = RING_TRBS - 1;
const ERST_ENTRIES: u16 = 1;
const COMPLETION_SUCCESS: u32 = 1;

pub const DRIVER: Driver = Driver {
    name: "xhci",
    rule: MatchRule::ClassProgIf(0x0C, 0x03, 0x30),
    probe,
};

/// Operational register base, for the interrupt handler.
static OP_BASE: AtomicU64 = AtomicU64::new(0);
/// Interrupter 0 register base, for the interrupt handler.
static IR0_BASE: AtomicU64 = AtomicU64::new(0);
/// Set by the ISR, cleared by the thread-context event consumer.
static EVENT_PENDING: AtomicBool = AtomicBool::new(false);
static IRQ_COUNT: AtomicU32 = AtomicU32::new(0);

/// Runtime state of the single controller. Holds the DMA rings so they stay
/// alive for the controller's lifetime.
struct Controller {
    op: u64,
    rt: u64,
    db: u64,
    max_slots: usize,
    max_intrs: usize,
    max_ports: usize,
    ctx_size: usize,
    ac64: bool,
    vector: Option<u8>,
    irq_mode: &'static str,
    /// Device Context Base Address Array (entry 0 reserved, 1..=MaxSlots).
    _dcbaa: DmaBuffer,
    cmd_ring: DmaBuffer,
    /// Event Ring Segment Table (1 entry).
    _erst: DmaBuffer,
    event_ring: DmaBuffer,
    cmd_enqueue: usize,
    cmd_cycle: u32,
    ev_dequeue: usize,
    ev_cycle: u32,
    /// Physical address of the command TRB we are waiting for, if any.
    pending_cmd: Option<u64>,
    last_completion: Option<u32>,
    events_total: u64,
    cmd_count: u64,
}

static CONTROLLER: SpinLock<Option<Controller>> = SpinLock::new(None);

// ---------------------------------------------------------------------------
// MMIO / TRB helpers
// ---------------------------------------------------------------------------

fn read32(va: u64, off: u64) -> u32 {
    // SAFETY: BAR0 is mapped UC; all xHCI registers are 32-bit aligned.
    unsafe { core::ptr::read_volatile((va + off) as *const u32) }
}

fn write32(va: u64, off: u64, value: u32) {
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile((va + off) as *mut u32, value) };
}

/// Write a 64-bit register as two 32-bit accesses, low dword first.
fn write64(va: u64, off: u64, value: u64) {
    write32(va, off, value as u32);
    write32(va, off + 4, (value >> 32) as u32);
}

/// Write one 16-byte TRB into a ring buffer (4 dwords, little endian).
fn write_trb(buf: &DmaBuffer, index: usize, d0: u32, d1: u32, d2: u32, d3: u32) {
    let base = unsafe { buf.virt_ptr().add(index * 16) };
    // SAFETY: `buf` owns the ring pages through the direct map.
    unsafe {
        core::ptr::write_volatile(base as *mut u32, d0);
        core::ptr::write_volatile(base.add(4) as *mut u32, d1);
        core::ptr::write_volatile(base.add(8) as *mut u32, d2);
        core::ptr::write_volatile(base.add(12) as *mut u32, d3);
    }
}

/// Read one 16-byte TRB from a ring buffer as (d0, d1, d2, d3).
fn read_trb(buf: &DmaBuffer, index: usize) -> (u32, u32, u32, u32) {
    let base = unsafe { buf.virt_ptr().add(index * 16) };
    // SAFETY: `buf` owns the ring pages through the direct map.
    unsafe {
        (
            core::ptr::read_volatile(base as *const u32),
            core::ptr::read_volatile(base.add(4) as *const u32),
            core::ptr::read_volatile(base.add(8) as *const u32),
            core::ptr::read_volatile(base.add(12) as *const u32),
        )
    }
}

// ---------------------------------------------------------------------------
// Interrupt handler (runs with IF=0): acknowledge, set flag, never print
// ---------------------------------------------------------------------------

fn isr() {
    let op = OP_BASE.load(Ordering::Relaxed);
    if op != 0 {
        let sts = read32(op, OP_USBSTS);
        if sts & STS_EINT != 0 {
            // RW1C: writing 1 clears the event interrupt bit.
            write32(op, OP_USBSTS, STS_EINT);
        }
    }
    let ir0 = IR0_BASE.load(Ordering::Relaxed);
    if ir0 != 0 {
        // Clear pending and keep the interrupter enabled.
        write32(ir0, IR_IMAN, IMAN_ENABLE_CLEAR);
    }
    IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    EVENT_PENDING.store(true, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Driver probe + controller bring-up
// ---------------------------------------------------------------------------

/// Bind probe (IF=0): enable memory decoding / bus mastering and validate
/// the capability registers. The controller is reset and started later in
/// `init()`, from a thread context with interrupts enabled.
pub fn probe(dev: &mut Device) -> Result<()> {
    let addr = dev.pci;
    let bar0 = *dev
        .find_mmio(0)
        .ok_or(Error::missing("xhci: BAR0 MMIO not mapped"))?;
    pci::enable_mem(addr);
    pci::enable_bus_master(addr);

    let cap = read32(bar0.va, CAP_CAPLENGTH);
    let caplen = (cap & 0xFF) as u64;
    let version = (cap >> 16) as u16;
    let hcsparams1 = read32(bar0.va, CAP_HCSPARAMS1);
    let max_slots = hcsparams1 & 0xFF;
    let max_intrs = (hcsparams1 >> 8) & 0xFF;
    let max_ports = (hcsparams1 >> 24) & 0xFF;
    let dboff = read32(bar0.va, CAP_DBOFF) as u64;
    let rtsoff = read32(bar0.va, CAP_RTSOFF) as u64;

    if caplen < 0x20 || caplen > bar0.len || version < 0x0100 {
        return Err(Error::corrupt("xhci: capability header out of range"));
    }
    if max_slots == 0 || max_intrs == 0 || max_ports == 0 {
        return Err(Error::corrupt("xhci: HCSPARAMS1 reports zero slots/intrs/ports"));
    }
    if dboff + 4 > bar0.len || rtsoff + RT_IR0 + RT_IR0_SPAN > bar0.len {
        return Err(Error::corrupt("xhci: doorbell/runtime window outside BAR0"));
    }
    Ok(())
}

struct Target {
    pci: pci::PciAddr,
    vendor: u16,
    device: u16,
    state: DeviceState,
    bar0: Option<device::MmioRegion>,
    /// Virtual address of MSI-X table entry 0, when the table is mapped.
    msix_table: Option<u64>,
}

fn find_controller() -> Option<Target> {
    device::with_devices(|devs| {
        let d = devs.iter().find(|d| d.driver == Some("xhci"))?;
        let msix_table = match pci::msix_info(d.pci) {
            Some(info) => d.find_mmio(info.table_bar).and_then(|r| {
                let end = info.table_offset as u64 + (info.entries as u64) * 16;
                if info.entries >= 1 && end <= r.len {
                    Some(r.va + info.table_offset as u64)
                } else {
                    None
                }
            }),
            None => None,
        };
        Some(Target {
            pci: d.pci,
            vendor: d.vendor,
            device: d.device,
            state: d.state,
            bar0: d.find_mmio(0).copied(),
            msix_table,
        })
    })
}

/// Reset and start the xHCI controller, then run a No-Op command. Runs from
/// a thread context with interrupts enabled, after the self-tests.
pub fn init() -> Result<()> {
    let Some(t) = find_controller() else {
        kprintln!("[xhci] skipped (no xHCI controller)");
        crate::report!("xhci.present", "0");
        return Ok(());
    };
    if t.state != DeviceState::Bound {
        kprintln!("[xhci] skipped (controller not bound)");
        crate::report!("xhci.present", "0");
        return Ok(());
    }
    let bar0 = t.bar0.ok_or(Error::missing("xhci: BAR0 MMIO not mapped"))?;

    // ---- capability registers ---------------------------------------------
    let cap = read32(bar0.va, CAP_CAPLENGTH);
    let caplen = (cap & 0xFF) as u64;
    let version = (cap >> 16) as u16;
    let hcsparams1 = read32(bar0.va, CAP_HCSPARAMS1);
    let max_slots = (hcsparams1 & 0xFF) as usize;
    let max_intrs = ((hcsparams1 >> 8) & 0xFF) as usize;
    let max_ports = ((hcsparams1 >> 24) & 0xFF) as usize;
    let hccparams1 = read32(bar0.va, CAP_HCCPARAMS1);
    let ac64 = hccparams1 & 1 != 0;
    let ctx_size = if hccparams1 & (1 << 2) != 0 { 64 } else { 32 };
    let dboff = read32(bar0.va, CAP_DBOFF) as u64;
    let rtsoff = read32(bar0.va, CAP_RTSOFF) as u64;
    let op = bar0.va + caplen;
    let db = bar0.va + dboff;
    let rt = bar0.va + rtsoff;
    let ir0 = rt + RT_IR0;

    OP_BASE.store(op, Ordering::Release);
    IR0_BASE.store(ir0, Ordering::Release);
    EVENT_PENDING.store(false, Ordering::Release);
    IRQ_COUNT.store(0, Ordering::Release);

    // ---- halt + reset ------------------------------------------------------
    let usbcmd = read32(op, OP_USBCMD) & !(CMD_RS | CMD_INTE);
    write32(op, OP_USBCMD, usbcmd);
    if !device::wait_until(1_000_000, || read32(op, OP_USBSTS) & STS_HCH != 0) {
        return Err(Error::timeout("xhci: controller did not halt"));
    }
    write32(op, OP_USBCMD, CMD_HCRST);
    if !device::wait_until(1_000_000, || read32(op, OP_USBCMD) & CMD_HCRST == 0) {
        return Err(Error::timeout("xhci: controller reset did not complete"));
    }
    if !device::wait_until(1_000_000, || read32(op, OP_USBSTS) & STS_CNR == 0) {
        return Err(Error::timeout("xhci: controller not ready after reset"));
    }

    // ---- rings (kept alive in Controller) ----------------------------------
    let dcbaa = DmaBuffer::alloc_bytes((max_slots + 1) * 8)?;
    dcbaa.zero();
    let cmd_ring = DmaBuffer::alloc(1)?;
    cmd_ring.zero();
    let erst = DmaBuffer::alloc(1)?;
    erst.zero();
    let event_ring = DmaBuffer::alloc(1)?;
    event_ring.zero();

    // ERST entry 0: event ring segment base + size in TRBs (16-byte entry).
    let ev_phys = event_ring.phys();
    // SAFETY: `erst` owns one page mapped through the direct map.
    unsafe {
        let p = erst.virt_ptr();
        core::ptr::write_volatile(p as *mut u32, ev_phys as u32);
        core::ptr::write_volatile(p.add(4) as *mut u32, (ev_phys >> 32) as u32);
        core::ptr::write_volatile(p.add(8) as *mut u32, RING_TRBS as u32);
        core::ptr::write_volatile(p.add(12) as *mut u32, 0);
    }

    write32(op, OP_CONFIG, max_slots as u32);
    write64(op, OP_DCBAAP, dcbaa.phys());
    write64(op, OP_CRCR, cmd_ring.phys() | 1); // RCS = 1
    write32(ir0, IR_IMOD, 0);
    write32(ir0, IR_ERSTSZ, ERST_ENTRIES as u32);
    write64(ir0, IR_ERSTBA, erst.phys());
    write64(ir0, IR_ERDP, ev_phys | (1 << 3)); // dequeue pointer, clear EHB

    // ---- interrupt delivery (APIC backend only; PIC has no MSI/MSI-X) -----
    let mut vector: Option<u8> = None;
    let mut irq_mode = "none";
    if interrupts::backend() == interrupts::Backend::Apic {
        let dest = apic::lapic_id();
        if let Some(table_va) = t.msix_table {
            let v = interrupts::alloc_vector_with_handler(isr)?;
            if let Err(e) = pci::enable_msix(t.pci, table_va, 0, dest, v) {
                let _ = interrupts::free_vector_with_handler(v);
                return Err(e);
            }
            vector = Some(v);
            irq_mode = "msix";
        } else if pci::cap_offset(t.pci, pci::CAP_MSI).is_some() {
            let v = interrupts::alloc_vector_with_handler(isr)?;
            if let Err(e) = pci::enable_msi(t.pci, dest, v) {
                let _ = interrupts::free_vector_with_handler(v);
                return Err(e);
            }
            vector = Some(v);
            irq_mode = "msi";
        }
    }
    // ---- start -------------------------------------------------------------
    let usbcmd = read32(op, OP_USBCMD);
    write32(op, OP_USBCMD, usbcmd | CMD_RS | CMD_INTE);
    if !device::wait_until(1_000_000, || read32(op, OP_USBSTS) & STS_HCH == 0) {
        return Err(Error::timeout("xhci: controller did not start (HCH set)"));
    }
    if !device::wait_until(1_000_000, || read32(op, OP_USBSTS) & STS_CNR == 0) {
        return Err(Error::timeout("xhci: controller not ready after start (CNR)"));
    }
    // Enable the interrupter once the controller is running. Writing both
    // IMAN bits enables IE and clears any stale pending bit regardless of
    // the spec/QEMU bit order (see the module docs).
    write32(ir0, IR_IMAN, IMAN_ENABLE_CLEAR);

    let controller = Controller {
        op,
        rt,
        db,
        max_slots,
        max_intrs,
        max_ports,
        ctx_size,
        ac64,
        vector,
        irq_mode,
        _dcbaa: dcbaa,
        cmd_ring,
        _erst: erst,
        event_ring,
        cmd_enqueue: 0,
        cmd_cycle: 1,
        ev_dequeue: 0,
        ev_cycle: 1,
        pending_cmd: None,
        last_completion: None,
        events_total: 0,
        cmd_count: 0,
    };
    *CONTROLLER.lock() = Some(controller);

    // ---- No-Op command self-test -------------------------------------------
    let code = send_command(0, 0, 0, TRB_NOOP_CMD, 1_000_000)?;
    if code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: No-Op command completion code not success"));
    }
    // Give the interrupt handler a moment to observe the completion event.
    if vector.is_some() {
        let _ = device::wait_until(100_000, || IRQ_COUNT.load(Ordering::Relaxed) > 0);
    }

    // Ports with a connected device (read-only PORTSC.CCS check; no USB
    // device attached is perfectly fine and leaves this at 0).
    let mut connected = 0usize;
    for port in 0..max_ports {
        let sc = read32(op, OP_PORTSC + (port as u64) * 0x10);
        if sc & PORTSC_CCS != 0 {
            connected += 1;
        }
    }

    let (slots, intrs, ports, ctx, is64, mode, vec_num, irq_hits, events, cmds) = {
        let guard = CONTROLLER.lock();
        let c = guard
            .as_ref()
            .ok_or(Error::internal("xhci: controller vanished after start"))?;
        (
            c.max_slots,
            c.max_intrs,
            c.max_ports,
            c.ctx_size,
            c.ac64,
            c.irq_mode,
            c.vector.unwrap_or(0),
            IRQ_COUNT.load(Ordering::Relaxed),
            c.events_total,
            c.cmd_count,
        )
    };
    kprintln!(
        "[xhci] {:02x}:{:02x}.{} {:04x}:{:04x} xHCI {}.{} reset/running: caplen {:#x}, slots {}, intrs {}, ports {} ({} connected), ctx {} B, AC64={}, irq {} vector {}, no-op ok ({} cmd, {} event, {} irq)",
        t.pci.bus,
        t.pci.dev,
        t.pci.func,
        t.vendor,
        t.device,
        (version >> 8) & 0xFF,
        version & 0xFF,
        caplen,
        slots,
        intrs,
        ports,
        connected,
        ctx,
        u8::from(is64),
        mode,
        vec_num,
        cmds,
        events,
        irq_hits
    );
    crate::report!("xhci.present", "1");
    crate::report!("xhci.version", "{}.{}", (version >> 8) & 0xFF, version & 0xFF);
    crate::report!("xhci.slots", "{}", slots);
    crate::report!("xhci.intrs", "{}", intrs);
    crate::report!("xhci.ports", "{}", ports);
    crate::report!("xhci.connected", "{}", connected);
    crate::report!("xhci.ctx_size", "{}", ctx);
    crate::report!("xhci.ac64", "{}", u8::from(is64));
    crate::report!("xhci.irq", "{}", mode);
    crate::report!("xhci.vector", "{}", vec_num);
    crate::report!("xhci.irq_hits", "{}", irq_hits);
    crate::report!("xhci.reset", "ok");
    crate::report!("xhci.state", "running");
    crate::report!("xhci.noop", "ok");
    crate::report!("xhci.selftest", "ok");
    Ok(())
}

impl Controller {
    /// Append one command TRB to the command ring, returning its physical
    /// address. Closes the ring through the Link TRB (TC=1) when the
    /// enqueue pointer reaches the last slot.
    fn enqueue_command(&mut self, d0: u32, d1: u32, d2: u32, trb_type: u32) -> u64 {
        if self.cmd_enqueue >= CMD_SLOTS {
            let link = self.cmd_ring.phys();
            let ctrl = (TRB_LINK << TRB_TYPE_SHIFT) | LINK_TC | self.cmd_cycle;
            write_trb(
                &self.cmd_ring,
                RING_TRBS - 1,
                link as u32,
                (link >> 32) as u32,
                0,
                ctrl,
            );
            self.cmd_enqueue = 0;
            self.cmd_cycle ^= 1;
        }
        let d3 = (trb_type << TRB_TYPE_SHIFT) | self.cmd_cycle;
        let ptr = self.cmd_ring.phys() + (self.cmd_enqueue as u64) * 16;
        write_trb(&self.cmd_ring, self.cmd_enqueue, d0, d1, d2, d3);
        self.cmd_enqueue += 1;
        ptr
    }

    /// Consume every event TRB whose cycle bit matches the consumer cycle,
    /// then acknowledge by advancing ERDP (clearing EHB), clearing
    /// `USBSTS.EINT` and `IMAN.IP` (keeping IE set). Returns the number of
    /// events processed.
    fn poll_events(&mut self) -> usize {
        let mut processed = 0usize;
        loop {
            let (d0, d1, d2, d3) = read_trb(&self.event_ring, self.ev_dequeue);
            if d3 & 1 != self.ev_cycle {
                break;
            }
            let trb_type = (d3 >> TRB_TYPE_SHIFT) & 0x3F;
            if trb_type == TRB_CMD_COMPLETION {
                let code = (d2 >> 24) & 0xFF;
                let ptr = (d0 as u64) | ((d1 as u64) << 32);
                if self.pending_cmd == Some(ptr) {
                    self.last_completion = Some(code);
                    self.pending_cmd = None;
                }
            }
            // Transfer Events arrive in stage 5c/5d and are ignored here.
            processed += 1;
            self.events_total += 1;
            self.ev_dequeue += 1;
            if self.ev_dequeue >= RING_TRBS {
                self.ev_dequeue = 0;
                self.ev_cycle ^= 1;
            }
        }
        if processed > 0 {
            let erdp = self.event_ring.phys() + (self.ev_dequeue as u64) * 16;
            write64(self.rt, RT_IR0 + IR_ERDP, erdp | (1 << 3)); // clear EHB
            write32(self.op, OP_USBSTS, STS_EINT);
            write32(self.rt, RT_IR0 + IR_IMAN, IMAN_ENABLE_CLEAR);
        }
        processed
    }
}

/// Issue one command TRB on the command ring (doorbell 0) and wait for its
/// Command Completion Event. Returns the completion code. Works both with
/// MSI/MSI-X delivery and in polled mode (legacy PIC backend).
fn send_command(d0: u32, d1: u32, d2: u32, trb_type: u32, timeout_us: u64) -> Result<u32> {
    {
        let mut guard = CONTROLLER.lock();
        let c = guard
            .as_mut()
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        let ptr = c.enqueue_command(d0, d1, d2, trb_type);
        c.pending_cmd = Some(ptr);
        c.last_completion = None;
        c.cmd_count += 1;
        let db = c.db;
        // Make the TRB visible before ringing the command doorbell (target 0).
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, 0, 0);
    }
    let mut code = None;
    let done = device::wait_until(timeout_us, || {
        let mut guard = CONTROLLER.lock();
        let Some(c) = guard.as_mut() else {
            return false;
        };
        c.poll_events();
        match c.last_completion.take() {
            Some(cc) => {
                code = Some(cc);
                true
            }
            None => false,
        }
    });
    if done {
        code.ok_or(Error::internal("xhci: command completed without a code"))
    } else {
        let mut guard = CONTROLLER.lock();
        if let Some(c) = guard.as_mut() {
            c.pending_cmd = None;
        }
        Err(Error::timeout("xhci: command timed out waiting for completion event"))
    }
}

/// Consume pending events from the event ring (thread context, IF=1).
/// Returns the number of event TRBs processed. The ISR only acknowledges the
/// controller and sets a flag; all ring work happens here.
#[allow(dead_code)] // called by the input loop from stage 5d
pub fn poll() -> usize {
    let _ = EVENT_PENDING.swap(false, Ordering::AcqRel);
    let mut guard = CONTROLLER.lock();
    match guard.as_mut() {
        Some(c) => c.poll_events(),
        None => 0,
    }
}
