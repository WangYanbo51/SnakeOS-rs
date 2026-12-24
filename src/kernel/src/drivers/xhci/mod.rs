//! xHCI (USB 3.x host controller) driver (stage 5b controller bring-up,
//! stage 5c port reset + device enumeration over EP0, stage 5d HID boot
//! reports into the unified input ring).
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
//!    its Interrupt IN endpoint (stage 5c),
//! 7. bring each HID interface up (stage 5d): SET_CONFIGURATION once per
//!    device, HID SET_IDLE(0) and the protocol request, Configure Endpoint,
//!    then arm 16 Normal TRBs pointing at 16 report slots (64 bytes each) and
//!    ring the endpoint doorbell. Boot keyboard/mouse interfaces use
//!    SET_PROTOCOL(boot) and the fixed boot report decoders. Generic HID
//!    interfaces (class 0x03 subclass 0, e.g. VMware's virtual USB mouse) and
//!    boot keyboards that also carry a pointer collection fetch their report
//!    descriptor (GET_DESCRIPTOR type 0x22); `HidReportMap` parses it into
//!    keyboard/pointer layouts per report ID (a composite keyboard+mouse
//!    interface uses one report ID per collection) and `HidMapDecoder`
//!    dispatches each report accordingly. A boot keyboard with a pointer
//!    collection is switched to report protocol (SET_PROTOCOL wValue 1).
//!
//! The ISR only acknowledges `USBSTS.EINT` / `IMAN` and raises
//! `EVENT_PENDING`; `poll()` (thread context, called by the main loop) consumes
//! the event ring, clears EHB and advances ERDP. Transfer Events on EP0 fill
//! `last_transfer` for the synchronous control-transfer waiters; Transfer
//! Events on HID interrupt-IN endpoints are decoded right there: the report
//! is read from its DMA slot, fed to the endpoint's decoder in `input.rs`, the
//! resulting `InputEvent`s are pushed into the unified ring and the TRB is
//! re-armed. A completion code other than Success / Short Packet marks the
//! endpoint for recovery (Reset Endpoint for a halted endpoint or Stop
//! Endpoint for a running one, then Set TR Dequeue Pointer + re-arm) on the
//! next `poll()`.
//!
//! `send_command()` waits for its completion event by polling the event ring,
//! so it works with or without interrupts. Control transfers use a per-device
//! EP0 Transfer Ring (Setup/Data/Status TRBs) and wait for the Transfer Event
//! of the Status Stage the same way.
//!
//! Note on `IMAN`: the xHCI spec puts IE in bit 0 and IP (RW1C) in bit 1,
//! while QEMU's `hcd-xhci` swaps them (bit 0 IP, bit 1 IE). Every write here
//! sets `IMAN_IE | IMAN_IP` (0x3), which means "enable interrupt, clear
//! pending" under both layouts.
//!
//! Module layout:
//! - [`regs`]: register offsets, TRB/descriptor/HID constants.
//! - [`ctrl`]: controller discovery, reset, rings, MSI/MSI-X, bring-up, events.
//! - [`xfer`]: command ring, EP0 control transfers, contexts, Configure Endpoint.
//! - [`enumerate`]: port reset, Address Device, descriptors, config parsing.
//! - [`hub`]: USB 2.0 hub requests and downstream port enumeration.
//! - [`hid`]: HID interface setup, report decoding and endpoint recovery.
//! - `diag`/`selftest`: boot diagnostics and self-tests (selftest builds only).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
#[cfg(feature = "selftest")]
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::arch::apic;
use crate::arch::interrupts;
use crate::drivers::device::{self, Device, Driver, MatchRule, MmioRegion};
use crate::drivers::pci;
use crate::error::{Error, Result};
use crate::input::{
    self, HidKeyboardDecoder, HidMapDecoder, HidMouseDecoder, HidPointerLayout, HidReportLayout,
    HidReportMap, InputEvent, Key, KeyEvent, HID_KBD_REPORT_LEN, HID_MAX_KEY_EVENTS,
};
use crate::kprintln;
use crate::mm::dma::DmaBuffer;
use crate::task::sync::Mutex;

mod ctrl;
mod enumerate;
mod hid;
mod hub;
mod regs;
mod xfer;

use ctrl::*;
use enumerate::*;
use hid::*;
use hub::*;
use regs::*;
use xfer::*;

pub const DRIVER: Driver = Driver {
    name: "xhci",
    rule: MatchRule::ClassProgIf(0x0C, 0x03, 0x30),
    probe,
    start_phase: device::START_PHASE_INPUT,
    start_thread: Some(ctrl::init),
    poll: Some(poll),
};

/// Maximum number of xHCI controllers we bring up (AMD laptops expose two:
/// a USB3 and a USB2 controller, keyboard/mouse are usually on the USB2 one).
const MAX_CONTROLLERS: usize = 4;

/// Operational register base of each controller, for the interrupt handler.
static OP_BASE: [AtomicU64; MAX_CONTROLLERS] = [const { AtomicU64::new(0) }; MAX_CONTROLLERS];

/// Interrupter 0 register base of each controller, for the interrupt handler.
static IR0_BASE: [AtomicU64; MAX_CONTROLLERS] = [const { AtomicU64::new(0) }; MAX_CONTROLLERS];

/// Set by the ISR, cleared by the thread-context event consumer.
static EVENT_PENDING: AtomicBool = AtomicBool::new(false);

static IRQ_COUNT: AtomicU32 = AtomicU32::new(0);

/// Set when a HID endpoint records a new raw sample, so `dump_new_samples`
/// can skip the controller lock when there is nothing to print (selftest
/// builds only: production keeps no raw HID samples).
#[cfg(feature = "selftest")]
static SAMPLE_PENDING: AtomicBool = AtomicBool::new(false);

/// Per-device driver state: the descriptor attached by `probe` plus the
/// runtime controller handle attached by `init` once the controller is up.
/// The device table is the single owner of every xHCI instance; `SLOT_DEVICE`
/// only maps the small ISR/controller slot numbers to device indices.
pub struct XhciDevice {
    pci: pci::PciAddr,
    vendor: u16,
    device: u16,
    bar0: MmioRegion,
    /// Virtual address of MSI-X table entry 0, when the table is mapped.
    msix_table: Option<u64>,
    ctrl: Option<Arc<Mutex<Controller>>>,
    /// ISR slot assigned during bring-up (index into `OP_BASE`/`IR0_BASE`).
    slot: usize,
}

/// Device-table index of the controller in each slot (`usize::MAX` = free).
/// The runtime state itself lives in the owning device's driver data
/// (`XhciDevice::ctrl`); this table only maps the small slot numbers used by
/// the ISR register bases and by per-controller helpers to their device.
static SLOT_DEVICE: [AtomicUsize; MAX_CONTROLLERS] =
    [const { AtomicUsize::new(usize::MAX) }; MAX_CONTROLLERS];

/// Handle to the runtime state of controller slot `ci`.
fn ctrl(ci: usize) -> Result<Arc<Mutex<Controller>>> {
    if ci >= MAX_CONTROLLERS {
        return Err(Error::missing("xhci: controller not initialised"));
    }
    let dev = SLOT_DEVICE[ci].load(Ordering::Acquire);
    if dev == usize::MAX {
        return Err(Error::missing("xhci: controller not initialised"));
    }
    device::with_driver_data::<XhciDevice, _>(dev, |d| d.ctrl.clone())
        .flatten()
        .ok_or_else(|| Error::missing("xhci: controller not initialised"))
}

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
    for i in 0..MAX_CONTROLLERS {
        let op = OP_BASE[i].load(Ordering::Relaxed);
        if op != 0 {
            let sts = read32(op, OP_USBSTS);
            if sts & STS_EINT != 0 {
                // RW1C: writing 1 clears the event interrupt bit.
                write32(op, OP_USBSTS, STS_EINT);
            }
        }
        let ir0 = IR0_BASE[i].load(Ordering::Relaxed);
        if ir0 != 0 {
            // Clear pending and keep the interrupter enabled.
            write32(ir0, IR_IMAN, IMAN_ENABLE_CLEAR);
        }
    }
    IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    EVENT_PENDING.store(true, Ordering::Release);
    // Wake any thread blocked in device::wait_until (command/transfer waits)
    // so completions are handled on the interrupt instead of a 1 ms poll.
    device::notify_io();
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
        return Err(Error::corrupt(
            "xhci: HCSPARAMS1 reports zero slots/intrs/ports",
        ));
    }
    if dboff + 4 > bar0.len || rtsoff + RT_IR0 + RT_IR0_SPAN > bar0.len {
        return Err(Error::corrupt("xhci: doorbell/runtime window outside BAR0"));
    }
    dev.set_driver_data(XhciDevice {
        pci: addr,
        vendor: dev.vendor,
        device: dev.device,
        bar0,
        msix_table: msix_table_va(dev),
        ctrl: None,
        slot: 0,
    });
    Ok(())
}

/// Consume pending events from the event ring (thread context, IF=1): HID
/// interrupt-IN reports are decoded and pushed into the unified input ring,
/// and any endpoint marked by a failed transfer is reset and re-armed. The
/// ISR only acknowledges the controller and sets a flag; all ring work
/// happens here. Returns the number of event TRBs processed.
pub fn poll() -> usize {
    // Atomic flag: the previous value is irrelevant, poll() drains unconditionally.
    let _ = EVENT_PENDING.swap(false, Ordering::AcqRel);
    let mut processed = 0usize;
    let mut broken: Vec<(usize, u8, u8)> = Vec::new();
    for ci in 0..MAX_CONTROLLERS {
        let Ok(handle) = ctrl(ci) else {
            continue;
        };
        let mut guard = handle.lock();
        processed += guard.poll_events();
        for ep in guard.endpoints.iter_mut() {
            if ep.needs_reset {
                ep.needs_reset = false;
                broken.push((ep.ctrl, ep.slot_id, ep.ep_dci));
            }
        }
    }
    for (ci, slot_id, ep_dci) in broken {
        match recover_hid_endpoint(ci, slot_id, ep_dci) {
            Ok(()) => kprintln!(
                "[usb] HID ep slot {} dci {} reset and re-armed ({} TRBs)",
                slot_id,
                ep_dci,
                HID_EP_TRBS
            ),
            Err(e) => kprintln!(
                "[usb] HID ep slot {} dci {} reset failed: {}",
                slot_id,
                ep_dci,
                e
            ),
        }
    }
    processed
}

#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "selftest")]
pub use selftest::selftest;

#[cfg(feature = "selftest")]
mod diag;
#[cfg(feature = "selftest")]
pub(crate) use diag::{dump_input, dump_new_samples, ready_summary};
