//! xHCI (USB 3.x host controller) driver (stage 5b controller bring-up,
//! stage 5c port reset + device enumeration over EP0).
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
//! 5. issue a No-Op command and wait for its Command Completion Event,
//! 6. power on the ports and enumerate every connected device: port reset,
//!    Enable Slot, Address Device (Input Context with Slot + EP0 contexts),
//!    then GET_DESCRIPTOR over EP0 control transfers (Device 8 -> 18 bytes,
//!    Configuration 9 -> wTotalLength) and parse the HID boot interface plus
//!    its Interrupt IN endpoint (stage 5c). HID report polling is stage 5d.
//!
//! The ISR only acknowledges `USBSTS.EINT` / `IMAN` and raises
//! `EVENT_PENDING`; `poll()` (thread context) consumes the event ring,
//! clears EHB and advances ERDP. `send_command()` waits for its completion
//! event by polling the event ring, so it works with or without interrupts.
//! Control transfers use a per-device EP0 Transfer Ring (Setup/Data/Status
//! TRBs) and wait for the Transfer Event of the Status Stage the same way.
//!
//! Note on `IMAN`: the xHCI spec puts IE in bit 0 and IP (RW1C) in bit 1,
//! while QEMU's `hcd-xhci` swaps them (bit 0 IP, bit 1 IE). Every write here
//! sets `IMAN_IE | IMAN_IP` (0x3), which means "enable interrupt, clear
//! pending" under both layouts.

use alloc::vec::Vec;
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

// PORTSC bits (xHCI spec 5.4.8, one 32-bit register per port, 0x10 apart).
const PORTSC_CCS: u32 = 1 << 0; // current connect status (RO)
const PORTSC_PED: u32 = 1 << 1; // port enabled/disabled
const PORTSC_PR: u32 = 1 << 3; // port reset (RW1S)
const PORTSC_PLS_SHIFT: u32 = 5; // port link state (4 bits)
const PORTSC_PP: u32 = 1 << 9; // port power (RW1S)
const PORTSC_SPEED_SHIFT: u32 = 10; // port speed (4 bits, ROS)
const PORTSC_CSC: u32 = 1 << 17; // connect status change (RW1C)
const PORTSC_PEC: u32 = 1 << 18; // port enabled/disabled change (RW1C)
const PORTSC_WRC: u32 = 1 << 19; // warm port reset change (RW1C)
const PORTSC_OCC: u32 = 1 << 20; // over-current change (RW1C)
const PORTSC_PRC: u32 = 1 << 21; // port reset change (RW1C)
const PORTSC_PLC: u32 = 1 << 22; // port link state change (RW1C)
const PORTSC_CEC: u32 = 1 << 23; // port config error change (RW1C)
const PORTSC_CHANGE_BITS: u32 =
    PORTSC_CSC | PORTSC_PEC | PORTSC_WRC | PORTSC_OCC | PORTSC_PRC | PORTSC_PLC | PORTSC_CEC;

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
const TRB_TRANSFER: u32 = 32;
const TRB_PORT_STATUS: u32 = 34;
const LINK_TC: u32 = 1 << 1;

// Command TRB types.
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_EVAL_CONTEXT: u32 = 13;

// Transfer TRB types and flags.
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;
const TRB_DIR_IN: u32 = 1 << 16;
// Setup Stage TRB transfer type (bits 17:16).
const TRT_IN_DATA: u32 = 3 << 16;

// Completion codes (xHCI spec 6.4.2.1).
const COMPLETION_SUCCESS: u32 = 1;
const COMPLETION_SHORT_PACKET: u32 = 13;

// Endpoint Context types and default control endpoint (EP0, DCI 1).
const EP_TYPE_CONTROL: u32 = 4;
const EP0_DCI: u8 = 1;
const CTX_SLOT: usize = 0;
const CTX_EP0: usize = 1;

/// TRBs per ring (16 bytes each -> one 4 KiB page).
const RING_TRBS: usize = 256;
/// Usable command slots: the last TRB of the command ring is the Link TRB.
const CMD_SLOTS: usize = RING_TRBS - 1;
const ERST_ENTRIES: u16 = 1;

// USB descriptor types.
const DESC_DEVICE: u8 = 0x01;
const DESC_CONFIG: u8 = 0x02;
const DESC_INTERFACE: u8 = 0x04;
const DESC_ENDPOINT: u8 = 0x05;
const HID_CLASS: u8 = 0x03;
const HID_SUBCLASS_BOOT: u8 = 0x01;
const HID_PROTOCOL_KEYBOARD: u8 = 0x01;
const HID_PROTOCOL_MOUSE: u8 = 0x02;

/// Largest configuration descriptor we read over EP0 (one page scratch is
/// bigger; 512 bytes covers every HID boot device seen so far).
const CONFIG_BUF_MAX: usize = 512;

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

/// Result of one command TRB: completion code + Slot ID from the event.
#[derive(Clone, Copy)]
struct Completion {
    code: u32,
    slot_id: u32,
}

/// Result of one Transfer Event on a transfer ring.
#[derive(Clone, Copy)]
struct TransferDone {
    slot_id: u8,
    ep_id: u8,
    code: u32,
    residual: u32,
    /// Physical address of the TRB that completed (used by stage 5d to map
    /// completion events back to endpoint ring entries).
    _trb_ptr: u64,
}

/// A 256-entry Transfer/Command style TRB ring (one 4 KiB page). The last
/// slot is the Link TRB (TC=1) that wraps back to entry 0.
struct TrbRing {
    buf: DmaBuffer,
    phys: u64,
    enqueue: usize,
    cycle: u32,
}

impl TrbRing {
    fn new() -> Result<Self> {
        let buf = DmaBuffer::alloc(1)?;
        buf.zero();
        let phys = buf.phys();
        Ok(Self {
            buf,
            phys,
            enqueue: 0,
            cycle: 1,
        })
    }

    /// Append one TRB (`ctrl` holds type and flags, cycle is added here).
    /// Writes the Link TRB and flips the cycle when wrapping. Returns the
    /// physical address of the TRB just written.
    fn push(&mut self, d0: u32, d1: u32, d2: u32, ctrl: u32) -> u64 {
        if self.enqueue >= RING_TRBS - 1 {
            let link = self.phys;
            let lctrl = (TRB_LINK << TRB_TYPE_SHIFT) | LINK_TC | self.cycle;
            write_trb(
                &self.buf,
                RING_TRBS - 1,
                link as u32,
                (link >> 32) as u32,
                0,
                lctrl,
            );
            self.enqueue = 0;
            self.cycle ^= 1;
        }
        let ptr = self.phys + (self.enqueue as u64) * 16;
        write_trb(&self.buf, self.enqueue, d0, d1, d2, ctrl | self.cycle);
        self.enqueue += 1;
        ptr
    }
}

/// One enumerated USB device on an xHCI slot. The DMA buffers stay alive as
/// long as the device is registered in `Controller::devices`.
struct UsbDevice {
    slot_id: u8,
    /// 1-based root hub port number (Slot Context Root Hub Port Number).
    port_num: u8,
    /// PORTSC speed code (1 full, 2 low, 3 high, 4 super, 5 super+).
    speed: u32,
    /// Device Context (Slot + 31 Endpoint Contexts), pointed to by DCBAA.
    _dev_ctx: DmaBuffer,
    /// Input Context scratch for Address Device / Evaluate Context.
    in_ctx: DmaBuffer,
    /// Default control endpoint ring (DCI 1).
    ep0: TrbRing,
    ep0_mps: u16,
    /// Data stage scratch for control transfers (one page).
    scratch: DmaBuffer,
}

/// A HID boot interface found while parsing a configuration descriptor.
/// Stage 5c only records it; stage 5d configures the endpoint and polls it.
#[allow(dead_code)] // endpoint fields are consumed by the stage 5d HID path
#[derive(Clone, Copy)]
struct HidInterface {
    slot_id: u8,
    config_value: u8,
    interface: u8,
    /// HID protocol: 1 = keyboard, 2 = mouse.
    protocol: u8,
    /// Endpoint address (bit 7 = IN), e.g. 0x81.
    ep_addr: u8,
    /// Endpoint context index (DCI): 2*ep_num + 1 for IN endpoints.
    ep_dci: u8,
    mps: u16,
    interval: u8,
}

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
    dcbaa: DmaBuffer,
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
    last_completion: Option<Completion>,
    last_transfer: Option<TransferDone>,
    events_total: u64,
    cmd_count: u64,
    /// Enumerated devices and their HID interfaces (stage 5c).
    devices: Vec<UsbDevice>,
    hids: Vec<HidInterface>,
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
        report_no_usb();
        return Ok(());
    };
    if t.state != DeviceState::Bound {
        kprintln!("[xhci] skipped (controller not bound)");
        crate::report!("xhci.present", "0");
        report_no_usb();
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
        dcbaa,
        cmd_ring,
        _erst: erst,
        event_ring,
        cmd_enqueue: 0,
        cmd_cycle: 1,
        ev_dequeue: 0,
        ev_cycle: 1,
        pending_cmd: None,
        last_completion: None,
        last_transfer: None,
        events_total: 0,
        cmd_count: 0,
        devices: Vec::new(),
        hids: Vec::new(),
    };
    *CONTROLLER.lock() = Some(controller);

    // ---- No-Op command self-test -------------------------------------------
    let comp = send_command(0, 0, 0, 0, TRB_NOOP_CMD, 1_000_000)?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: No-Op command completion code not success"));
    }
    // Give the interrupt handler a moment to observe the completion event.
    if vector.is_some() {
        let _ = device::wait_until(100_000, || IRQ_COUNT.load(Ordering::Relaxed) > 0);
    }

    // Power on all ports (PP is RW1S) and clear stale change bits before
    // counting connected ports. No USB device attached is fine (0 connected).
    power_ports(op, max_ports);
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

    // ---- stage 5c: port reset + device enumeration -------------------------
    let (devices, hid, kbd, mouse, kbd_ep, kbd_mps, mouse_ep, mouse_mps) = enumerate_ports();
    crate::report!("usb.devices", "{}", devices);
    crate::report!("usb.hid", "{}", hid);
    crate::report!("usb.kbd", "{}", kbd);
    crate::report!("usb.mouse", "{}", mouse);
    crate::report!("usb.kbd_ep", "{:#04x}", kbd_ep);
    crate::report!("usb.kbd_mps", "{}", kbd_mps);
    crate::report!("usb.mouse_ep", "{:#04x}", mouse_ep);
    crate::report!("usb.mouse_mps", "{}", mouse_mps);
    Ok(())
}

/// Report zero USB devices (used when no xHCI controller is available so the
/// `usb.*` report keys always exist).
fn report_no_usb() {
    crate::report!("usb.devices", "0");
    crate::report!("usb.hid", "0");
    crate::report!("usb.kbd", "0");
    crate::report!("usb.mouse", "0");
    crate::report!("usb.kbd_ep", "0x00");
    crate::report!("usb.kbd_mps", "0");
    crate::report!("usb.mouse_ep", "0x00");
    crate::report!("usb.mouse_mps", "0");
}

/// Set PP=1 on every port that is not powered yet and clear the RW1C change
/// bits. Safe to call repeatedly; does not touch PED/PR.
fn power_ports(op: u64, max_ports: usize) {
    for port in 0..max_ports {
        let off = OP_PORTSC + (port as u64) * 0x10;
        let sc = read32(op, off);
        if sc & PORTSC_PP == 0 {
            write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS);
            let _ = device::wait_until(100_000, || read32(op, off) & PORTSC_PP != 0);
        } else if sc & PORTSC_CHANGE_BITS != 0 {
            write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS);
        }
    }
}

fn speed_name(speed: u32) -> &'static str {
    match speed {
        1 => "full speed",
        2 => "low speed",
        3 => "high speed",
        4 => "super speed",
        5 => "super speed+",
        _ => "unknown",
    }
}

/// Default control endpoint max packet size assumed for Address Device by
/// port speed (USB2 spec 9.6.6 / xHCI 4.3.4). Full-speed devices may report
/// a larger bMaxPacketSize0; the EP0 context is then updated with Evaluate
/// Context after the first 8-byte device descriptor read.
fn ep0_mps_for_speed(speed: u32) -> u16 {
    match speed {
        3 => 64,  // high speed
        4 | 5 => 512, // super speed / super speed+
        _ => 8,   // low / full speed
    }
}

/// Reset every connected port and enumerate the devices on it. Returns
/// (devices, HID interfaces, boot keyboards, boot mice, kbd ep/mps, mouse
/// ep/mps). Failures on one port are logged and do not stop the others.
fn enumerate_ports() -> (usize, usize, usize, usize, u8, u16, u8, u16) {
    let (op, max_ports) = {
        let guard = CONTROLLER.lock();
        match guard.as_ref() {
            Some(c) => (c.op, c.max_ports),
            None => return (0, 0, 0, 0, 0, 0, 0, 0),
        }
    };
    let mut devices = 0usize;
    let mut hid = 0usize;
    let mut kbd = 0usize;
    let mut mouse = 0usize;
    let mut kbd_ep = 0u8;
    let mut kbd_mps = 0u16;
    let mut mouse_ep = 0u8;
    let mut mouse_mps = 0u16;

    for port in 0..max_ports {
        let port_num = port + 1;
        let off = OP_PORTSC + (port as u64) * 0x10;
        if read32(op, off) & PORTSC_CCS == 0 {
            continue;
        }
        // Port reset: PR is RW1S and self-clears when reset completes.
        write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS | PORTSC_PR);
        if !device::wait_until(500_000, || read32(op, off) & PORTSC_PR == 0) {
            kprintln!("[xhci] port {} reset timeout", port_num);
            continue;
        }
        // Wait briefly for the port to be enabled and the speed to settle.
        let _ = device::wait_until(50_000, || read32(op, off) & PORTSC_PED != 0);
        let sc = read32(op, off);
        let speed = (sc >> PORTSC_SPEED_SHIFT) & 0xF;
        let pls = (sc >> PORTSC_PLS_SHIFT) & 0xF;
        // Clear the change bits left by connect/reset.
        write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS);
        kprintln!("[xhci] port {} connect ({})", port_num, speed_name(speed));
        if speed == 0 {
            kprintln!("[xhci] port {} reset failed (no speed, pls {})", port_num, pls);
            continue;
        }
        match enumerate_device(port_num as u8, speed) {
            Ok(hids) => {
                devices += 1;
                for h in hids {
                    hid += 1;
                    if h.protocol == HID_PROTOCOL_KEYBOARD {
                        kbd += 1;
                        if kbd_ep == 0 {
                            kbd_ep = h.ep_addr;
                            kbd_mps = h.mps;
                        }
                    } else {
                        mouse += 1;
                        if mouse_ep == 0 {
                            mouse_ep = h.ep_addr;
                            mouse_mps = h.mps;
                        }
                    }
                }
            }
            Err(e) => {
                kprintln!("[xhci] port {} enumerate failed: {}", port_num, e);
            }
        }
    }
    kprintln!(
        "[usb] enumerated {} device(s), {} HID boot interface(s) ({} keyboard, {} mouse)",
        devices,
        hid,
        kbd,
        mouse
    );
    (devices, hid, kbd, mouse, kbd_ep, kbd_mps, mouse_ep, mouse_mps)
}

impl Controller {
    /// Append one command TRB to the command ring, returning its physical
    /// address. `slot_id` goes into bits 31:24 of the control dword (0 for
    /// commands without a slot, e.g. No-Op / Enable Slot). Closes the ring
    /// through the Link TRB (TC=1) when the enqueue pointer reaches the last
    /// slot.
    fn enqueue_command(
        &mut self,
        slot_id: u8,
        d0: u32,
        d1: u32,
        d2: u32,
        trb_type: u32,
    ) -> u64 {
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
        let d3 = ((slot_id as u32) << 24) | (trb_type << TRB_TYPE_SHIFT) | self.cmd_cycle;
        let ptr = self.cmd_ring.phys() + (self.cmd_enqueue as u64) * 16;
        write_trb(&self.cmd_ring, self.cmd_enqueue, d0, d1, d2, d3);
        self.cmd_enqueue += 1;
        ptr
    }

    /// Consume every event TRB whose cycle bit matches the consumer cycle,
    /// then acknowledge by advancing ERDP (clearing EHB), clearing
    /// `USBSTS.EINT` and `IMAN.IP` (keeping IE set). Command Completion
    /// Events fill `last_completion` (when they match `pending_cmd`),
    /// Transfer Events fill `last_transfer`. Returns the number of events
    /// processed.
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
                let slot_id = (d3 >> 24) & 0xFF;
                let ptr = (d0 as u64) | ((d1 as u64) << 32);
                if self.pending_cmd == Some(ptr) {
                    self.last_completion = Some(Completion { code, slot_id });
                    self.pending_cmd = None;
                }
            } else if trb_type == TRB_TRANSFER {
                let code = (d2 >> 24) & 0xFF;
                let residual = d2 & 0x00FF_FFFF;
                let ep_id = ((d3 >> 16) & 0x1F) as u8;
                let slot_id = ((d3 >> 24) & 0xFF) as u8;
                let ptr = (d0 as u64) | ((d1 as u64) << 32);
                self.last_transfer = Some(TransferDone {
                    slot_id,
                    ep_id,
                    code,
                    residual,
                    _trb_ptr: ptr,
                });
            } else if trb_type == TRB_PORT_STATUS {
                // Port Status Change Event: stage 5c enumerates ports once at
                // boot; hot-plug handling is left for later.
            }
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
/// Command Completion Event. Returns the completion code and Slot ID. Works
/// both with MSI/MSI-X delivery and in polled mode (legacy PIC backend).
fn send_command(
    slot_id: u8,
    d0: u32,
    d1: u32,
    d2: u32,
    trb_type: u32,
    timeout_us: u64,
) -> Result<Completion> {
    {
        let mut guard = CONTROLLER.lock();
        let c = guard
            .as_mut()
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        let ptr = c.enqueue_command(slot_id, d0, d1, d2, trb_type);
        c.pending_cmd = Some(ptr);
        c.last_completion = None;
        c.cmd_count += 1;
        let db = c.db;
        // Make the TRB visible before ringing the command doorbell (target 0).
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, 0, 0);
    }
    let mut completion = None;
    let done = device::wait_until(timeout_us, || {
        let mut guard = CONTROLLER.lock();
        let Some(c) = guard.as_mut() else {
            return false;
        };
        c.poll_events();
        match c.last_completion.take() {
            Some(cc) => {
                completion = Some(cc);
                true
            }
            None => false,
        }
    });
    if done {
        completion.ok_or(Error::internal("xhci: command completed without a code"))
    } else {
        let mut guard = CONTROLLER.lock();
        if let Some(c) = guard.as_mut() {
            c.pending_cmd = None;
        }
        Err(Error::timeout("xhci: command timed out waiting for completion event"))
    }
}

fn completion_error(code: u32) -> Error {
    match code {
        3 => Error::hardware("xhci: babble detected (completion code 3)"),
        4 => Error::hardware("xhci: USB transaction error (completion code 4)"),
        5 => Error::hardware("xhci: TRB error (completion code 5)"),
        6 => Error::hardware("xhci: USB stall (completion code 6)"),
        _ => Error::hardware("xhci: unexpected completion code"),
    }
}

/// Wait for the Transfer Event of `(slot_id, ep_id)` and return it. Polls
/// the event ring like `send_command`, so it works with and without IRQs.
fn wait_transfer(slot_id: u8, ep_id: u8, timeout_us: u64) -> Result<TransferDone> {
    let mut got = None;
    let done = device::wait_until(timeout_us, || {
        let mut guard = CONTROLLER.lock();
        let Some(c) = guard.as_mut() else {
            return false;
        };
        c.poll_events();
        if let Some(t) = c.last_transfer {
            if t.slot_id == slot_id && t.ep_id == ep_id {
                c.last_transfer = None;
                got = Some(t);
                return true;
            }
        }
        false
    });
    if done {
        got.ok_or(Error::internal("xhci: transfer event vanished"))
    } else {
        Err(Error::timeout("xhci: transfer timed out"))
    }
}

/// One control-IN transfer on the default control endpoint (EP0): Setup
/// Stage (IDT, TRT = IN data), Data Stage (IN, `len` bytes into the device
/// scratch buffer) and Status Stage (OUT, IOC). Returns the number of bytes
/// actually received (requested length minus the event's residual).
fn control_in(slot_id: u8, setup: [u8; 8], buf: &mut [u8], timeout_us: u64) -> Result<usize> {
    let len = buf.len();
    if len == 0 || len > 4096 {
        return Err(Error::invalid("xhci: control transfer length out of range"));
    }
    let setup_d0 = u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]);
    let setup_d1 = u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]);
    {
        let mut guard = CONTROLLER.lock();
        let c = guard
            .as_mut()
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        let db = c.db;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        let scratch_phys = dev.scratch.phys();
        dev.ep0.push(
            setup_d0,
            setup_d1,
            8,
            (TRB_SETUP << TRB_TYPE_SHIFT) | TRB_IDT | TRT_IN_DATA,
        );
        dev.ep0.push(
            scratch_phys as u32,
            (scratch_phys >> 32) as u32,
            len as u32,
            (TRB_DATA << TRB_TYPE_SHIFT) | TRB_DIR_IN,
        );
        dev.ep0
            .push(0, 0, 0, (TRB_STATUS << TRB_TYPE_SHIFT) | TRB_IOC);
        c.last_transfer = None;
        // Make the new TRBs visible before ringing the device doorbell.
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, slot_id as u64 * 4, EP0_DCI as u32);
    }
    let ev = wait_transfer(slot_id, EP0_DCI, timeout_us)?;
    if ev.code != COMPLETION_SUCCESS && ev.code != COMPLETION_SHORT_PACKET {
        return Err(completion_error(ev.code));
    }
    let actual = len.saturating_sub(ev.residual as usize).min(len);
    if actual > 0 {
        let guard = CONTROLLER.lock();
        let c = guard
            .as_ref()
            .ok_or(Error::internal("xhci: controller vanished"))?;
        let dev = c
            .devices
            .iter()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::internal("xhci: device vanished"))?;
        // SAFETY: `scratch` owns one page; `actual <= len <= 4096`.
        unsafe {
            core::ptr::copy_nonoverlapping(dev.scratch.virt_ptr(), buf.as_mut_ptr(), actual);
        }
    }
    Ok(actual)
}

/// Standard GET_DESCRIPTOR setup packet (device-to-host, recipient device).
fn get_descriptor_setup(desc_type: u8, index: u8, langid: u16, length: u16) -> [u8; 8] {
    let wvalue = ((desc_type as u16) << 8) | index as u16;
    [
        0x80,
        0x06,
        wvalue as u8,
        (wvalue >> 8) as u8,
        langid as u8,
        (langid >> 8) as u8,
        length as u8,
        (length >> 8) as u8,
    ]
}

fn enable_slot() -> Result<u8> {
    let comp = send_command(0, 0, 0, 0, TRB_ENABLE_SLOT, 1_000_000)?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Enable Slot command failed"));
    }
    if comp.slot_id == 0 {
        return Err(Error::hardware("xhci: Enable Slot returned slot 0"));
    }
    Ok(comp.slot_id as u8)
}

/// Fill an Input Context for Address Device / Evaluate Context: Input
/// Control Context adds Slot + EP0, Slot Context carries speed/root port/
/// context entries, EP0 Context is the control endpoint with its ring.
fn write_input_context(
    buf: &DmaBuffer,
    ctx_size: usize,
    speed: u32,
    port_num: u8,
    mps: u16,
    ring_phys: u64,
) {
    let va = buf.virt_ptr() as u64;
    // Input Control Context: Drop = 0, Add = Slot Context + EP0 Context.
    write32(va, 0x00, 0);
    write32(va, 0x04, (1 << CTX_SLOT) | (1 << CTX_EP0));
    // Slot Context: route string 0, speed, context entries = 1 (EP0 only),
    // root hub port number = 1-based port index.
    let s = ((1 + CTX_SLOT) * ctx_size) as u64;
    write32(va, s + 0x00, (speed << 20) | (1 << 27));
    write32(va, s + 0x04, (port_num as u32) << 16);
    // Default control endpoint context.
    let e = ((1 + CTX_EP0) * ctx_size) as u64;
    write32(va, e + 0x00, 0);
    write32(va, e + 0x04, (EP_TYPE_CONTROL << 3) | ((mps as u32) << 16));
    write32(va, e + 0x08, ((ring_phys as u32) & !0xF) | 1); // deq + DCS=1
    write32(va, e + 0x0C, (ring_phys >> 32) as u32);
    write32(va, e + 0x10, 8); // average TRB length
}

/// Enable a slot, allocate its contexts + EP0 ring and issue Address Device.
fn address_device(port_num: u8, speed: u32) -> Result<UsbDevice> {
    let slot_id = enable_slot()?;
    let dev_ctx = DmaBuffer::alloc(1)?;
    dev_ctx.zero();
    let in_ctx = DmaBuffer::alloc(1)?;
    in_ctx.zero();
    let ep0 = TrbRing::new()?;
    let scratch = DmaBuffer::alloc(1)?;
    scratch.zero();
    let mps = ep0_mps_for_speed(speed);
    let ctx_size = {
        let guard = CONTROLLER.lock();
        let c = guard
            .as_ref()
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        if slot_id as usize > c.max_slots {
            return Err(Error::hardware("xhci: Enable Slot returned slot beyond MaxSlots"));
        }
        // DCBAA[slot] = device context physical address (software writes it
        // before Address Device).
        // SAFETY: DCBAA has (MaxSlots + 1) 8-byte entries and slot <= MaxSlots.
        unsafe {
            core::ptr::write_volatile(
                (c.dcbaa.virt_ptr() as *mut u64).add(slot_id as usize),
                dev_ctx.phys(),
            );
        }
        core::sync::atomic::fence(Ordering::SeqCst);
        c.ctx_size
    };
    write_input_context(&in_ctx, ctx_size, speed, port_num, mps, ep0.phys);
    core::sync::atomic::fence(Ordering::SeqCst);
    let comp = send_command(
        slot_id,
        in_ctx.phys() as u32,
        (in_ctx.phys() >> 32) as u32,
        0,
        TRB_ADDRESS_DEVICE,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Address Device command failed"));
    }
    Ok(UsbDevice {
        slot_id,
        port_num,
        speed,
        _dev_ctx: dev_ctx,
        in_ctx,
        ep0,
        ep0_mps: mps,
        scratch,
    })
}

/// Update the EP0 max packet size through Evaluate Context (used for
/// full-speed devices whose bMaxPacketSize0 is larger than the initial 8).
fn update_ep0_mps(slot_id: u8, mps: u16) -> Result<()> {
    let phys = {
        let mut guard = CONTROLLER.lock();
        let c = guard
            .as_mut()
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        let ctx_size = c.ctx_size;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        write_input_context(
            &dev.in_ctx,
            ctx_size,
            dev.speed,
            dev.port_num,
            mps,
            dev.ep0.phys,
        );
        core::sync::atomic::fence(Ordering::SeqCst);
        dev.ep0_mps = mps;
        dev.in_ctx.phys()
    };
    let comp = send_command(
        slot_id,
        phys as u32,
        (phys >> 32) as u32,
        0,
        TRB_EVAL_CONTEXT,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Evaluate Context command failed"));
    }
    Ok(())
}

/// Parse a configuration descriptor blob and collect boot HID interfaces
/// (class 0x03, boot subclass, protocol keyboard 1 / mouse 2) with their
/// first Interrupt IN endpoint.
fn parse_config(slot_id: u8, buf: &[u8]) -> Vec<HidInterface> {
    let mut hids = Vec::new();
    let mut config_value = 0u8;
    // (interface number, protocol) of the boot HID interface currently open.
    let mut current: Option<(u8, u8)> = None;
    let mut off = 0usize;
    while off + 2 <= buf.len() {
        let blen = buf[off] as usize;
        let btype = buf[off + 1];
        if blen < 2 || off + blen > buf.len() {
            break;
        }
        match btype {
            DESC_CONFIG => {
                if blen >= 9 {
                    config_value = buf[off + 5];
                }
            }
            DESC_INTERFACE => {
                if blen >= 9 {
                    let iface = buf[off + 2];
                    let class = buf[off + 5];
                    let subclass = buf[off + 6];
                    let protocol = buf[off + 7];
                    let is_boot_hid = class == HID_CLASS
                        && (subclass == HID_SUBCLASS_BOOT || subclass == 0x02)
                        && (protocol == HID_PROTOCOL_KEYBOARD
                            || protocol == HID_PROTOCOL_MOUSE);
                    current = if is_boot_hid {
                        Some((iface, protocol))
                    } else {
                        None
                    };
                }
            }
            DESC_ENDPOINT => {
                if blen >= 7 {
                    if let Some((iface, protocol)) = current {
                        let addr = buf[off + 2];
                        let attr = buf[off + 3];
                        let mps =
                            ((buf[off + 4] as u16) | ((buf[off + 5] as u16) << 8)) & 0x07FF;
                        let interval = buf[off + 6];
                        if addr & 0x80 != 0 && attr & 0x03 == 0x03 {
                            let ep_num = addr & 0x0F;
                            hids.push(HidInterface {
                                slot_id,
                                config_value,
                                interface: iface,
                                protocol,
                                ep_addr: addr,
                                ep_dci: ep_num * 2 + 1,
                                mps,
                                interval,
                            });
                            // Only the first Interrupt IN endpoint per interface.
                            current = None;
                        }
                    }
                }
            }
            _ => {}
        }
        off += blen;
    }
    hids
}

/// Enumerate one connected port: Address Device, read the device descriptor
/// (8 -> 18 bytes), read the configuration descriptor (9 -> wTotalLength)
/// and parse HID boot interfaces. Logs `[usb] dev ...` and `[usb] HID ...`.
fn enumerate_device(port_num: u8, speed: u32) -> Result<Vec<HidInterface>> {
    let dev = address_device(port_num, speed)?;
    let slot_id = dev.slot_id;
    {
        let mut guard = CONTROLLER.lock();
        let c = guard
            .as_mut()
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        c.devices.push(dev);
    }

    // Device descriptor: 8 bytes first (works with any EP0 max packet), then
    // the full 18-byte descriptor.
    let mut head = [0u8; 8];
    let n = control_in(
        slot_id,
        get_descriptor_setup(DESC_DEVICE, 0, 0, 8),
        &mut head,
        500_000,
    )?;
    if n < 8 || head[1] != DESC_DEVICE {
        return Err(Error::corrupt("xhci: bad device descriptor header"));
    }
    let mps0 = head[7];
    let cur_mps = {
        let guard = CONTROLLER.lock();
        guard
            .as_ref()
            .and_then(|c| c.devices.iter().find(|d| d.slot_id == slot_id))
            .map(|d| d.ep0_mps)
            .unwrap_or(0)
    };
    if speed == 1 && mps0 != 0 && mps0 as u16 != cur_mps {
        update_ep0_mps(slot_id, mps0 as u16)?;
    }
    let mut desc = [0u8; 18];
    let n = control_in(
        slot_id,
        get_descriptor_setup(DESC_DEVICE, 0, 0, 18),
        &mut desc,
        500_000,
    )?;
    if n < 18 || desc[0] < 18 || desc[1] != DESC_DEVICE {
        return Err(Error::corrupt("xhci: short device descriptor"));
    }
    let vendor = u16::from_le_bytes([desc[8], desc[9]]);
    let product = u16::from_le_bytes([desc[10], desc[11]]);
    let bcd_usb = u16::from_le_bytes([desc[2], desc[3]]);
    kprintln!(
        "[usb] dev {} {:04x}:{:04x} bcdUSB {:#06x} class {:02x}:{:02x}:{:02x} mps0 {}",
        slot_id,
        vendor,
        product,
        bcd_usb,
        desc[4],
        desc[5],
        desc[6],
        desc[7]
    );

    // Configuration descriptor: 9-byte header, then wTotalLength bytes.
    let mut header = [0u8; 9];
    let n = control_in(
        slot_id,
        get_descriptor_setup(DESC_CONFIG, 0, 0, 9),
        &mut header,
        500_000,
    )?;
    if n < 9 || header[1] != DESC_CONFIG {
        return Err(Error::corrupt("xhci: bad configuration descriptor"));
    }
    let total = (header[2] as usize) | ((header[3] as usize) << 8);
    let want = total.min(CONFIG_BUF_MAX);
    if want < 9 {
        return Err(Error::corrupt("xhci: configuration descriptor too short"));
    }
    let mut cfg = [0u8; CONFIG_BUF_MAX];
    let n = control_in(
        slot_id,
        get_descriptor_setup(DESC_CONFIG, 0, 0, want as u16),
        &mut cfg[..want],
        500_000,
    )?;
    if n < 9 {
        return Err(Error::corrupt("xhci: short configuration descriptor"));
    }
    let hids = parse_config(slot_id, &cfg[..n]);
    for h in &hids {
        let kind = if h.protocol == HID_PROTOCOL_KEYBOARD {
            "keyboard"
        } else {
            "mouse"
        };
        kprintln!(
            "[usb] HID boot {} ep {:#04x} mps {} interval {}",
            kind,
            h.ep_addr,
            h.mps,
            h.interval
        );
    }
    if !hids.is_empty() {
        let mut guard = CONTROLLER.lock();
        if let Some(c) = guard.as_mut() {
            c.hids.extend_from_slice(&hids);
        }
    }
    Ok(hids)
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
