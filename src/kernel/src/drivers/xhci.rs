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

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::arch::apic;
use crate::drivers::device::{self, Device, DeviceState, Driver, MatchRule};
use crate::mm::dma::DmaBuffer;
use crate::error::{Error, Result};
use crate::input::{
    self, HidKeyboardDecoder, HidMapDecoder, HidMouseDecoder, HidPointerLayout,
    HidReportLayout, HidReportMap, InputEvent, Key, KeyEvent, HID_KBD_REPORT_LEN,
    HID_MAX_KEY_EVENTS,
};
use crate::arch::interrupts;
use crate::kprintln;
use crate::drivers::pci;
use crate::task::sync::SpinLock;

// Capability registers (BAR0 offsets).
const CAP_CAPLENGTH: u64 = 0x00;
const CAP_HCSPARAMS1: u64 = 0x04;
const CAP_HCSPARAMS2: u64 = 0x08;
const CAP_HCCPARAMS1: u64 = 0x10;
const CAP_DBOFF: u64 = 0x14;
const CAP_RTSOFF: u64 = 0x18;

// Extended capabilities (xHCI spec 7): dword-offset chain starting at
// HCCPARAMS1.xECP << 2 from the BAR0 base. The Legacy Support capability's
// first dword doubles as USBLEGSUP (BIOS/OS ownership semaphores), the
// second dword is the legacy control/status register (SMI enables/events).
const EXT_CAP_LEGACY: u32 = 1;
const EXT_CAP_ID_MASK: u32 = 0xFF;
const EXT_CAP_NEXT_SHIFT: u32 = 8;
const LEGACY_BIOS_OWNED: u32 = 1 << 16;
const LEGACY_OS_OWNED: u32 = 1 << 24;
const LEGACY_DISABLE_SMI: u32 = (0x7 << 1) | (0xFF << 5) | (0x7 << 17);
const LEGACY_SMI_EVENTS: u32 = 0x7 << 29;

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
// Bit 3 is OCA (over-current active, RO); PR is bit 4 (RW1S, self-clears
// when the reset completes).
const PORTSC_PR: u32 = 1 << 4;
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
const TRB_NORMAL: u32 = 1;
const TRB_LINK: u32 = 6;
const TRB_NOOP_CMD: u32 = 23;
const TRB_CMD_COMPLETION: u32 = 33;
const TRB_TRANSFER: u32 = 32;
const TRB_PORT_STATUS: u32 = 34;
const LINK_TC: u32 = 1 << 1;

// Command TRB types (xHCI spec table 6-91).
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_EVAL_CONTEXT: u32 = 13;
const TRB_RESET_ENDPOINT: u32 = 14;
const TRB_STOP_ENDPOINT: u32 = 15;
const TRB_SET_TR_DEQUEUE: u32 = 16;

// Transfer TRB types and flags.
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;
const TRB_DIR_IN: u32 = 1 << 16;
// Setup Stage TRB transfer type (bits 17:16): 0 = no data stage, 3 = IN data.
const TRT_IN_DATA: u32 = 3 << 16;

// Completion codes (xHCI spec 6.4.2.1).
const COMPLETION_SUCCESS: u32 = 1;
const COMPLETION_SHORT_PACKET: u32 = 13;
const COMPLETION_CONTEXT_STATE: u32 = 19;

// Endpoint Context types and default control endpoint (EP0, DCI 1).
const EP_TYPE_CONTROL: u32 = 4;
const EP_TYPE_INTERRUPT_IN: u32 = 7;
const EP0_DCI: u8 = 1;
const CTX_SLOT: usize = 0;
const CTX_EP0: usize = 1;

// Hub class (USB 2.0 chapter 11): device class, hub descriptor type, class
// requests and the port status/feature bits used to bring up devices behind
// a hub (the firmware's hub driver normally does this; the kernel has to do
// it itself once it owns the controller).
const HUB_CLASS: u8 = 0x09;
const DESC_HUB: u8 = 0x29;
const HUB_REQ_GET_STATUS: u8 = 0x00;
const HUB_REQ_CLEAR_FEATURE: u8 = 0x01;
const HUB_REQ_SET_FEATURE: u8 = 0x03;
const HUB_REQ_GET_DESCRIPTOR: u8 = 0x06;
const HUB_FEAT_RESET: u16 = 4;
const HUB_FEAT_POWER: u16 = 8;
const HUB_FEAT_C_CONNECTION: u16 = 16;
const HUB_FEAT_C_RESET: u16 = 20;
const HUB_PORT_CONNECTION: u16 = 1 << 0;
const HUB_PORT_ENABLE: u16 = 1 << 1;
const HUB_PORT_LOW_SPEED: u16 = 1 << 9;
const HUB_PORT_HIGH_SPEED: u16 = 1 << 10;
const HUB_C_RESET: u16 = 1 << 4;
/// Deepest hub chain we follow (route string has 4 bits per tier, 5 tiers).
const MAX_HUB_DEPTH: u8 = 3;

/// TRBs armed per HID interrupt-IN endpoint; each one has its own report slot
/// in the endpoint's report buffer (16 x 64 bytes = 1 KiB, one DMA page).
const HID_EP_TRBS: usize = 16;
/// Largest HID input report (including a report ID byte) we buffer. Boot
/// reports are 3-8 bytes; composite keyboard+mouse interfaces send 9+ byte
/// reports prefixed with their report ID.
const HID_REPORT_SLOT: usize = 64;

// Standard / HID class control requests used by stage 5d.
const USB_REQ_SET_CONFIGURATION: u8 = 0x09;
const HID_REQ_SET_IDLE: u8 = 0x0A;
const HID_REQ_SET_PROTOCOL: u8 = 0x0B;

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
const DESC_HID: u8 = 0x21;
const DESC_REPORT: u8 = 0x22;
const HID_CLASS: u8 = 0x03;
const HID_SUBCLASS_BOOT: u8 = 0x01;
const HID_PROTOCOL_KEYBOARD: u8 = 0x01;
const HID_PROTOCOL_MOUSE: u8 = 0x02;

/// Largest configuration descriptor we read over EP0 (one page scratch is
/// bigger; 512 bytes covers every HID boot device seen so far).
const CONFIG_BUF_MAX: usize = 512;
const REPORT_DESC_MAX: usize = 512;

pub const DRIVER: Driver = Driver {
    name: "xhci",
    rule: MatchRule::ClassProgIf(0x0C, 0x03, 0x30),
    probe,
};

/// Maximum number of xHCI controllers we bring up (AMD laptops expose two:
/// a USB3 and a USB2 controller, keyboard/mouse are usually on the USB2 one).
const MAX_CONTROLLERS: usize = 4;

/// Operational register base of each controller, for the interrupt handler.
static OP_BASE: [AtomicU64; MAX_CONTROLLERS] =
    [const { AtomicU64::new(0) }; MAX_CONTROLLERS];
/// Interrupter 0 register base of each controller, for the interrupt handler.
static IR0_BASE: [AtomicU64; MAX_CONTROLLERS] =
    [const { AtomicU64::new(0) }; MAX_CONTROLLERS];
/// Set by the ISR, cleared by the thread-context event consumer.
static EVENT_PENDING: AtomicBool = AtomicBool::new(false);
static IRQ_COUNT: AtomicU32 = AtomicU32::new(0);
/// Set when a HID endpoint records a new raw sample, so `dump_new_samples`
/// can skip the controller lock when there is nothing to print.
static SAMPLE_PENDING: AtomicBool = AtomicBool::new(false);

/// Result of one command TRB: completion code + Slot ID from the event.
#[derive(Clone, Copy)]
struct Completion {
    code: u32,
    slot_id: u32,
}

/// Result of one Transfer Event on the default control endpoint (EP0).
#[derive(Clone, Copy)]
struct TransferDone {
    slot_id: u8,
    ep_id: u8,
    code: u32,
    residual: u32,
}

/// A TRB ring in one 4 KiB page: `slots` usable entries followed by the Link
/// TRB (TC=1) at index `slots` that wraps back to entry 0. The command ring
/// and EP0 rings use 255 slots; HID interrupt-IN rings use 16.
struct TrbRing {
    buf: DmaBuffer,
    phys: u64,
    slots: usize,
    enqueue: usize,
    cycle: u32,
}

impl TrbRing {
    fn new(slots: usize) -> Result<Self> {
        if slots == 0 || (slots + 1) * 16 > boot_abi::PAGE_SIZE as usize {
            return Err(Error::invalid("xhci: TRB ring does not fit one page"));
        }
        let buf = DmaBuffer::alloc(1)?;
        buf.zero();
        let phys = buf.phys();
        Ok(Self {
            buf,
            phys,
            slots,
            enqueue: 0,
            cycle: 1,
        })
    }

    /// Append one TRB (`ctrl` holds type and flags, cycle is added here).
    /// Writes the Link TRB and flips the cycle when wrapping. Returns the
    /// physical address of the TRB just written.
    fn push(&mut self, d0: u32, d1: u32, d2: u32, ctrl: u32) -> u64 {
        if self.enqueue >= self.slots {
            let link = self.phys;
            let lctrl = (TRB_LINK << TRB_TYPE_SHIFT) | LINK_TC | self.cycle;
            write_trb(
                &self.buf,
                self.slots,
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

    /// Zero the ring and restart at entry 0 with cycle 1 (endpoint recovery).
    /// Only call while the endpoint is stopped.
    fn reset(&mut self) {
        self.buf.zero();
        self.enqueue = 0;
        self.cycle = 1;
    }
}

/// Position of a USB device in the xHCI topology. A device on a root port has
/// `route == 0`, `hub_slot == 0` and `level == 1`. A device behind a hub
/// carries the xHCI Route String (4 bits per hub tier, tier 1 = port on the
/// first hub), the slot/port of its parent hub (also the Transaction
/// Translator for a full/low-speed device behind a high-speed hub) and the
/// root port at the top of the chain (Slot Context Root Hub Port Number).
#[derive(Clone, Copy, Default)]
struct DevPath {
    /// 1-based root hub port number of the top device in this chain.
    root_port: u8,
    /// xHCI Route String: nibble N = port number on the hub at tier N+1.
    route: u32,
    /// Slot ID of the parent hub (0 = attached directly to a root port).
    hub_slot: u8,
    /// Downstream port number on the parent hub (0 = root port).
    hub_port: u8,
    /// Parent hub runs at high speed, so the child uses the hub's Transaction
    /// Translator (TT Hub Slot ID / TT Port Number in the Slot Context).
    parent_hs: bool,
    /// Parent hub is a high-speed multi-TT hub (protocol 2).
    multi_tt: bool,
    /// Topology level: 1 = root port device, 2 = behind a hub on a root port.
    level: u8,
}

impl DevPath {
    /// A device attached directly to root port `port` (1-based).
    fn root(port: u8) -> Self {
        DevPath {
            root_port: port,
            route: 0,
            hub_slot: 0,
            hub_port: 0,
            parent_hs: false,
            multi_tt: false,
            level: 1,
        }
    }

    /// Path of a device on downstream port `port` of the hub `self` whose
    /// slot ID is `hub_slot` (Linux: `route = parent->route + port << 4 *
    /// (parent->level - 1)`). `parent_hs` is true when the hub is a
    /// high-speed hub (its TT handles the child's split transactions).
    fn child(&self, hub_slot: u8, port: u8, parent_hs: bool, multi_tt: bool) -> Self {
        let shift = 4 * self.level.saturating_sub(1) as u32;
        DevPath {
            root_port: self.root_port,
            route: self.route | (((port as u32) & 0xF) << shift),
            hub_slot,
            hub_port: port,
            parent_hs,
            multi_tt,
            level: self.level.saturating_add(1),
        }
    }
}

/// One enumerated USB device on an xHCI slot. The DMA buffers stay alive as
/// long as the device is registered in `Controller::devices`.
struct UsbDevice {
    slot_id: u8,
    /// Topology position: root port, route string and (behind a hub) the
    /// parent hub slot/port used for the Transaction Translator.
    path: DevPath,
    /// PORTSC speed code (1 full, 2 low, 3 high, 4 super, 5 super+).
    speed: u32,
    /// Hub-class device (class 0x09); `hub_ports` is bNbrPorts once the hub
    /// descriptor has been read (Slot Context Hub bit + Number of Ports).
    is_hub: bool,
    hub_ports: u8,
    /// Device Context (Slot + 31 Endpoint Contexts), pointed to by DCBAA.
    _dev_ctx: DmaBuffer,
    /// Input Context scratch for Address Device / Evaluate Context /
    /// Configure Endpoint.
    in_ctx: DmaBuffer,
    /// Default control endpoint ring (DCI 1).
    ep0: TrbRing,
    ep0_mps: u16,
    /// Data stage scratch for control transfers (one page).
    scratch: DmaBuffer,
    /// SET_CONFIGURATION has been sent (once per device).
    configured: bool,
    /// Identity + raw configuration descriptor, kept for the boot-screen
    /// diagnostics (`xhci::dump_input`): lets the console show every
    /// interface/endpoint the device exposes, not just the HID ones we use.
    vendor: u16,
    product: u16,
    dev_class: u8,
    dev_subclass: u8,
    dev_protocol: u8,
    /// USB string descriptors (iManufacturer / iProduct), ASCII-approximated
    /// for the boot-screen device list (e.g. "MCHOSE 2.4G Wireless").
    manufacturer: String,
    product_name: String,
    cfg_desc: Vec<u8>,
}

/// A HID interface (or one of its interrupt-IN endpoints) that was found in a
/// configuration descriptor but not configured (no keyboard/pointer layout in
/// its report descriptor, or endpoint setup failed). Kept for the boot-screen
/// diagnostics so a skipped generic HID interface (which may be a mouse on a
/// composite device) is visible with its raw report descriptor.
struct SkippedHid {
    ctrl: usize,
    slot_id: u8,
    interface: u8,
    ep_addr: u8,
    mps: u16,
    interval: u8,
    report_len: u16,
    desc: Vec<u8>,
    reason: String,
}

/// Downstream port state of one enumerated hub, kept for the boot-screen
/// diagnostics: shows which hub port a device (e.g. a mouse that never
/// appeared as a root-port device) is attached to.
struct HubDiag {
    slot_id: u8,
    ports: u8,
    /// (port number, port status word, child slot id or 0) for connected ports.
    connected: Vec<(u8, u16, u8)>,
}

/// A HID interface found while parsing a configuration descriptor: either a
/// boot interface (stage 5c) or a generic HID interface whose report
/// descriptor is fetched (e.g. VMware's virtual USB mouse, subclass 0, or a
/// composite keyboard+mouse interface using report IDs).
#[derive(Clone, Copy)]
struct HidInterface {
    slot_id: u8,
    config_value: u8,
    interface: u8,
    /// HID protocol after classification: 1 = keyboard, 2 = mouse.
    protocol: u8,
    /// True when the interface uses a report descriptor instead of the boot
    /// protocol (no SET_PROTOCOL(boot) request is sent).
    generic: bool,
    /// Capabilities actually provided by the configured endpoint.
    kbd: bool,
    mouse: bool,
    /// Endpoint address (bit 7 = IN), e.g. 0x81.
    ep_addr: u8,
    /// Endpoint context index (DCI): 2*ep_num + 1 for IN endpoints.
    ep_dci: u8,
    mps: u16,
    interval: u8,
    /// HID report descriptor length from the HID descriptor.
    report_len: u16,
}

/// Per-endpoint report decoder.
enum HidDecoder {
    Keyboard(HidKeyboardDecoder),
    BootMouse(HidMouseDecoder),
    /// Report-map decoder for generic and composite interfaces (report IDs,
    /// keyboard + pointer collections on one interrupt-IN endpoint).
    Map(HidMapDecoder),
}

/// A configured HID interface (stage 5d): its interrupt-IN ring, report slots
/// and decoder state. Reports are decoded in `poll()` (thread context) and
/// pushed into the unified input ring as `Source::Usb` events.
struct HidEndpoint {
    /// Index into `CONTROLLERS`.
    ctrl: usize,
    slot_id: u8,
    interface: u8,
    /// Capabilities provided by this endpoint (a composite keyboard+pointer
    /// endpoint sets both).
    kbd: bool,
    mouse: bool,
    ep_addr: u8,
    ep_dci: u8,
    mps: u16,
    interval: u8,
    /// Bytes requested per interrupt-IN TRB, sized so one complete report
    /// fits and a short/full packet ends the TRB.
    trb_len: usize,
    /// Transfer ring: `HID_EP_TRBS` Normal TRBs + Link TRB.
    ring: TrbRing,
    /// Report slots: `HID_EP_TRBS` slots of `HID_REPORT_SLOT` bytes each.
    report_buf: DmaBuffer,
    decoder: HidDecoder,
    /// Reports decoded from this endpoint.
    report_count: u32,
    /// Pointer-collection reports seen on this endpoint (whether or not they
    /// produced a movement event).
    ptr_reports: u32,
    /// Report count per report ID (index 0 = reports without an ID byte);
    /// diagnostics only: shows whether e.g. mouse report ID 2 ever arrives.
    id_counts: [u32; 16],
    /// Transfer completions with an error code.
    errors: u32,
    /// A transfer failed; `poll()` resets and re-arms the endpoint.
    needs_reset: bool,
    /// First few non-empty raw reports (hex samples for the boot console):
    /// `samples[i]` holds `sample_len[i]` bytes; `sample_printed` tracks how
    /// many of them have already been shown by `dump_new_samples()`.
    samples: [[u8; 16]; 6],
    sample_len: [u8; 6],
    /// Actual transfer length of each sample (may exceed `sample_len`, which
    /// is capped at the 16-byte diagnostic buffer).
    sample_actual: [u8; 6],
    sample_n: u8,
    sample_printed: u8,
    /// Raw report descriptor of this interface (up to 512 bytes) for the
    /// boot-screen diagnostics, plus the length the HID descriptor declared.
    desc_buf: [u8; 512],
    desc_len: u16,
    desc_declared: u16,
}

impl HidEndpoint {
    /// Bytes requested per interrupt-IN TRB (computed once from the largest
    /// report and the endpoint's wMaxPacketSize).
    fn trb_len(&self) -> usize {
        self.trb_len
    }

    fn has_keyboard(&self) -> bool {
        self.kbd
    }

    fn has_mouse(&self) -> bool {
        self.mouse
    }

    /// True when `bytes` matches one of the raw reports already sampled.
    fn already_sampled(&self, bytes: &[u8]) -> bool {
        let n = bytes.len().min(self.samples[0].len());
        for i in 0..self.sample_n as usize {
            if self.sample_len[i] as usize == n && self.samples[i][..n] == bytes[..n] {
                return true;
            }
        }
        false
    }
}

/// Runtime state of one controller. Holds the DMA rings so they stay alive
/// for the controller's lifetime.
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
    /// Scratchpad Buffer Array (DCBAA[0]) and the scratchpad pages it points
    /// to. Real controllers require them (`HCSPARAMS2`); kept alive here.
    _sp_array: Option<DmaBuffer>,
    _scratch: Vec<DmaBuffer>,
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
    /// Enumerated devices (stage 5c) and configured HID endpoints (5d).
    devices: Vec<UsbDevice>,
    endpoints: Vec<HidEndpoint>,
    /// HID interfaces found but skipped during enumeration (diagnostics).
    skipped_hid: Vec<SkippedHid>,
    /// Hubs found during enumeration and their downstream port state.
    hubs: Vec<HubDiag>,
}

/// Every brought-up xHCI controller, in bring-up order. All per-controller
/// helpers take this index (`ci`) so slot IDs from different controllers never
/// collide.
static CONTROLLERS: SpinLock<Vec<Controller>> = SpinLock::new(Vec::new());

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

/// Collect every PCI function bound to the xHCI driver. Real machines (AMD
/// Ryzen laptops in particular) expose two controllers: one for the USB3
/// ports and one for the USB2 ports. The keyboard and mouse are usually on
/// the USB2 controller, so bringing up only the first one finds 0 devices.
fn find_controllers() -> Vec<Target> {
    device::with_devices(|devs| {
        devs.iter()
            .filter(|d| d.driver == Some("xhci"))
            .map(|d| {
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
                Target {
                    pci: d.pci,
                    vendor: d.vendor,
                    device: d.device,
                    state: d.state,
                    bar0: d.find_mmio(0).copied(),
                    msix_table,
                }
            })
            .collect()
    })
}

/// Take the controller away from firmware (BIOS/SMM) through the Legacy
/// Support extended capability. Returns a short status for the report:
/// "absent" (no capability), "handover" (BIOS released it), "forced" (1 s
/// timeout, BIOS ownership cleared by hand), or "owned" (firmware did not
/// claim it). Firmware SMIs are disabled in every case.
fn legacy_handover(bar0_va: u64, bar0_len: u64, hccparams1: u32) -> &'static str {
    let xecp = (hccparams1 >> 16) & 0xFFFF;
    if xecp == 0 {
        return "absent";
    }
    let mut off = (xecp as u64) << 2;
    let mut guard = 0u32;
    let legacy = loop {
        if off == 0 || off + 8 > bar0_len || guard >= 64 {
            break None;
        }
        let hdr = read32(bar0_va, off);
        if hdr == 0xFFFF_FFFF {
            break None;
        }
        if hdr & EXT_CAP_ID_MASK == EXT_CAP_LEGACY {
            break Some(off);
        }
        let next = ((hdr >> EXT_CAP_NEXT_SHIFT) & 0xFF) as u64;
        if next == 0 {
            break None;
        }
        off += next << 2;
        guard += 1;
    };
    let Some(off) = legacy else {
        return "absent";
    };

    let val = read32(bar0_va, off);
    let status = if val & LEGACY_BIOS_OWNED != 0 {
        write32(bar0_va, off, val | LEGACY_OS_OWNED);
        if device::wait_until(1_000_000, || read32(bar0_va, off) & LEGACY_BIOS_OWNED == 0) {
            "handover"
        } else {
            // Buggy firmware: take ownership anyway (same fallback as Linux).
            let now = read32(bar0_va, off);
            write32(bar0_va, off, (now | LEGACY_OS_OWNED) & !LEGACY_BIOS_OWNED);
            "forced"
        }
    } else {
        write32(bar0_va, off, val | LEGACY_OS_OWNED);
        "owned"
    };

    // Disable BIOS SMIs and clear pending SMI events.
    let ctrl = read32(bar0_va, off + 4);
    write32(bar0_va, off + 4, (ctrl & LEGACY_DISABLE_SMI) | LEGACY_SMI_EVENTS);
    status
}

/// Per-controller facts collected by `bring_up()`, aggregated by `init()`.
#[derive(Clone, Copy)]
struct CtrlSummary {
    legacy: &'static str,
    version: u16,
    slots: usize,
    intrs: usize,
    ports: usize,
    connected: usize,
    ctx_size: usize,
    ac64: bool,
    irq_mode: &'static str,
    vector: u8,
    scratchpads: usize,
    devices: usize,
    hid: usize,
    kbd: usize,
    mouse: usize,
    kbd_ep: u8,
    kbd_mps: u16,
    mouse_ep: u8,
    mouse_mps: u16,
    configured: usize,
    kbd_ready: bool,
    mouse_ready: bool,
    ep_trbs: usize,
}

/// Reset and start every xHCI controller bound to the driver, then run a
/// No-Op command on each and enumerate its ports. Runs from a thread context
/// with interrupts enabled, after the self-tests. A failure on one controller
/// is logged and does not stop the others: AMD laptops expose a USB3 and a
/// USB2 controller, and the keyboard/mouse are usually on the USB2 one.
pub fn init() -> Result<()> {
    let targets = find_controllers();
    if targets.is_empty() {
        kprintln!("[xhci] skipped (no xHCI controller)");
        crate::report!("xhci.present", "0");
        report_no_usb();
        return Ok(());
    }
    let mut sums: Vec<CtrlSummary> = Vec::new();
    for t in targets.iter() {
        if t.state != DeviceState::Bound {
            kprintln!(
                "[xhci] {:02x}:{:02x}.{} skipped (controller not bound)",
                t.pci.bus,
                t.pci.dev,
                t.pci.func
            );
            continue;
        }
        if sums.len() >= MAX_CONTROLLERS {
            kprintln!(
                "[xhci] {:02x}:{:02x}.{} skipped (limit {} controllers)",
                t.pci.bus,
                t.pci.dev,
                t.pci.func,
                MAX_CONTROLLERS
            );
            continue;
        }
        match bring_up(t) {
            Ok(s) => sums.push(s),
            Err(e) => kprintln!(
                "[xhci] {:02x}:{:02x}.{} init failed: {}",
                t.pci.bus,
                t.pci.dev,
                t.pci.func,
                e
            ),
        }
    }
    if sums.is_empty() {
        kprintln!("[xhci] no controller came up");
        crate::report!("xhci.present", "0");
        report_no_usb();
        return Ok(());
    }

    // Aggregate report keys. With a single controller (QEMU) these are the
    // per-controller values; with two the capacity keys come from the first
    // controller and the port/device counts are sums.
    let first = sums[0];
    let ports: usize = sums.iter().map(|s| s.ports).sum();
    let connected: usize = sums.iter().map(|s| s.connected).sum();
    let devices: usize = sums.iter().map(|s| s.devices).sum();
    let hid: usize = sums.iter().map(|s| s.hid).sum();
    let kbd: usize = sums.iter().map(|s| s.kbd).sum();
    let mouse: usize = sums.iter().map(|s| s.mouse).sum();
    let configured: usize = sums.iter().map(|s| s.configured).sum();
    let ep_trbs: usize = sums.iter().map(|s| s.ep_trbs).sum();
    let kbd_ready = sums.iter().any(|s| s.kbd_ready);
    let mouse_ready = sums.iter().any(|s| s.mouse_ready);
    let kbd_info = sums.iter().find(|s| s.kbd_ep != 0).copied().unwrap_or(first);
    let mouse_info = sums.iter().find(|s| s.mouse_ep != 0).copied().unwrap_or(first);
    let irq_hits = IRQ_COUNT.load(Ordering::Relaxed);

    crate::report!("xhci.present", "1");
    crate::report!("xhci.controllers", "{}", sums.len());
    crate::report!("xhci.legacy", "{}", first.legacy);
    crate::report!("xhci.scratchpads", "{}", first.scratchpads);
    crate::report!("xhci.version", "{}.{}", (first.version >> 8) & 0xFF, first.version & 0xFF);
    crate::report!("xhci.slots", "{}", first.slots);
    crate::report!("xhci.intrs", "{}", first.intrs);
    crate::report!("xhci.ports", "{}", ports);
    crate::report!("xhci.connected", "{}", connected);
    crate::report!("xhci.ctx_size", "{}", first.ctx_size);
    crate::report!("xhci.ac64", "{}", u8::from(first.ac64));
    crate::report!("xhci.irq", "{}", first.irq_mode);
    crate::report!("xhci.vector", "{}", first.vector);
    crate::report!("xhci.irq_hits", "{}", irq_hits);
    crate::report!("xhci.reset", "ok");
    crate::report!("xhci.state", "running");
    crate::report!("xhci.noop", "ok");
    crate::report!("usb.devices", "{}", devices);
    crate::report!("usb.hid", "{}", hid);
    crate::report!("usb.kbd", "{}", kbd);
    crate::report!("usb.mouse", "{}", mouse);
    crate::report!("usb.kbd_ep", "{:#04x}", kbd_info.kbd_ep);
    crate::report!("usb.kbd_mps", "{}", kbd_info.kbd_mps);
    crate::report!("usb.mouse_ep", "{:#04x}", mouse_info.mouse_ep);
    crate::report!("usb.mouse_mps", "{}", mouse_info.mouse_mps);
    crate::report!("usb.configured", "{}", configured);
    crate::report!("usb.kbd_ready", "{}", u8::from(kbd_ready));
    crate::report!("usb.mouse_ready", "{}", u8::from(mouse_ready));
    crate::report!("usb.ep_trbs", "{}", ep_trbs);
    Ok(())
}

/// Bring up one controller and enumerate its devices. Returns the summary
/// that `init()` aggregates. On error the partially initialised controller
/// is removed from `CONTROLLERS` again.
fn bring_up(t: &Target) -> Result<CtrlSummary> {
    let ci = CONTROLLERS.lock().len();
    if ci >= MAX_CONTROLLERS {
        return Err(Error::exhausted("xhci: controller table full"));
    }
    match bring_up_inner(t, ci) {
        Ok(s) => Ok(s),
        Err(e) => {
            let mut guard = CONTROLLERS.lock();
            if guard.len() == ci + 1 {
                guard.pop();
            }
            OP_BASE[ci].store(0, Ordering::Release);
            IR0_BASE[ci].store(0, Ordering::Release);
            Err(e)
        }
    }
}

fn bring_up_inner(t: &Target, ci: usize) -> Result<CtrlSummary> {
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

    kprintln!(
        "[xhci] controller {}: {:02x}:{:02x}.{} {:04x}:{:04x}",
        ci,
        t.pci.bus,
        t.pci.dev,
        t.pci.func,
        t.vendor,
        t.device
    );
    OP_BASE[ci].store(op, Ordering::Release);
    IR0_BASE[ci].store(ir0, Ordering::Release);
    EVENT_PENDING.store(false, Ordering::Release);
    if ci == 0 {
        IRQ_COUNT.store(0, Ordering::Release);
    }

    // ---- firmware handover + wait for CNR ----------------------------------
    let legacy_status = legacy_handover(bar0.va, bar0.len, hccparams1);
    if legacy_status == "absent" {
        kprintln!("[xhci] no legacy support capability (firmware handover not applicable)");
    } else {
        kprintln!("[xhci] legacy support handover: {}", legacy_status);
    }
    let _ = device::wait_until(5_000_000, || read32(op, OP_USBSTS) & STS_CNR == 0);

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
    // Scratchpad buffers: bits 31:27 are the low 5 bits of the count, bits
    // 25:21 the high 5 bits. The controller expects an array of 64-bit page
    // pointers at DCBAA[0]. QEMU needs 0; most real xHCI controllers need >0
    // and fail Address Device without them.
    let hcsparams2 = read32(bar0.va, CAP_HCSPARAMS2);
    let num_sp = (((hcsparams2 >> 27) & 0x1F) | (((hcsparams2 >> 21) & 0x1F) << 5)) as usize;
    let mut sp_array: Option<DmaBuffer> = None;
    let mut scratch: Vec<DmaBuffer> = Vec::new();
    if num_sp > 0 {
        let arr = DmaBuffer::alloc_bytes(num_sp * 8)?;
        arr.zero();
        scratch.reserve(num_sp);
        for i in 0..num_sp {
            let page = DmaBuffer::alloc(1)?;
            page.zero();
            // SAFETY: `arr` covers num_sp u64 entries; the ptr is the direct map.
            unsafe {
                core::ptr::write_volatile((arr.virt_ptr() as *mut u64).add(i), page.phys());
            }
            scratch.push(page);
        }
        // SAFETY: DCBAA entry 0 is reserved for the scratchpad buffer array.
        unsafe {
            core::ptr::write_volatile(dcbaa.virt_ptr() as *mut u64, arr.phys());
        }
        sp_array = Some(arr);
    }
    kprintln!("[xhci] scratchpad buffers: {}", num_sp);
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
    // If MSI/MSI-X programming fails on a real controller, keep running and
    // fall back to polling (`drivers::poll()` drains the event ring) instead
    // of failing the whole input stack.
    let mut vector: Option<u8> = None;
    let mut irq_mode = "poll";
    if interrupts::backend() == interrupts::Backend::Apic {
        let dest = apic::lapic_id();
        let mut done = false;
        if let Some(table_va) = t.msix_table {
            match interrupts::alloc_vector_with_handler(isr) {
                Ok(v) => match pci::enable_msix(t.pci, table_va, 0, dest, v) {
                    Ok(()) => {
                        vector = Some(v);
                        irq_mode = "msix";
                        done = true;
                    }
                    Err(e) => {
                        let _ = interrupts::free_vector_with_handler(v);
                        kprintln!("[xhci] MSI-X setup failed ({}), trying MSI/polling", e);
                    }
                },
                Err(e) => kprintln!("[xhci] MSI-X vector allocation failed ({}), trying MSI/polling", e),
            }
        }
        if !done && pci::cap_offset(t.pci, pci::CAP_MSI).is_some() {
            match interrupts::alloc_vector_with_handler(isr) {
                Ok(v) => match pci::enable_msi(t.pci, dest, v) {
                    Ok(()) => {
                        vector = Some(v);
                        irq_mode = "msi";
                        done = true;
                    }
                    Err(e) => {
                        let _ = interrupts::free_vector_with_handler(v);
                        kprintln!("[xhci] MSI setup failed ({}), falling back to polling", e);
                    }
                },
                Err(e) => kprintln!("[xhci] MSI vector allocation failed ({}), falling back to polling", e),
            }
        }
        let _ = done;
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
        _sp_array: sp_array,
        _scratch: scratch,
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
        endpoints: Vec::new(),
        skipped_hid: Vec::new(),
        hubs: Vec::new(),
    };
    CONTROLLERS.lock().push(controller);

    // ---- No-Op command self-test -------------------------------------------
    let comp = send_command(ci, 0, 0, 0, 0, TRB_NOOP_CMD, 1_000_000)?;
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
    // Real USB2 ports need up to ~100 ms after port power before CCS is
    // asserted; QEMU asserts it immediately. Wait (bounded) for any port to
    // report a connection before counting/enumerating.
    let _ = device::wait_until(200_000, || {
        (0..max_ports).any(|p| read32(op, OP_PORTSC + (p as u64) * 0x10) & PORTSC_CCS != 0)
    });
    let mut connected = 0usize;
    for port in 0..max_ports {
        let sc = read32(op, OP_PORTSC + (port as u64) * 0x10);
        if sc & PORTSC_CCS != 0 {
            connected += 1;
        }
    }

    let (slots, intrs, ports, ctx, is64, mode, vec_num, irq_hits, events, cmds) = {
        let guard = CONTROLLERS.lock();
        let c = guard
            .get(ci)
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
        "[xhci] #{} {:02x}:{:02x}.{} {:04x}:{:04x} xHCI {}.{} reset/running: caplen {:#x}, slots {}, intrs {}, ports {} ({} connected), ctx {} B, AC64={}, irq {} vector {}, no-op ok ({} cmd, {} event, {} irq)",
        ci,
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

    // ---- stage 5c: port reset + device enumeration -------------------------
    let (devices, hid, kbd, mouse, kbd_ep, kbd_mps, mouse_ep, mouse_mps) = enumerate_ports(ci);

    // ---- stage 5d: HID endpoints configured and armed ----------------------
    let (configured, kbd_ready, mouse_ready, ep_trbs) = {
        let guard = CONTROLLERS.lock();
        match guard.get(ci) {
            Some(c) => (
                c.endpoints.len(),
                c.endpoints.iter().any(|e| e.has_keyboard()),
                c.endpoints.iter().any(|e| e.has_mouse()),
                c.endpoints.len() * HID_EP_TRBS,
            ),
            None => (0, false, false, 0),
        }
    };
    if configured > 0 {
        kprintln!(
            "[usb] #{} HID ready: {} endpoint(s) configured (keyboard {}, mouse {}), {} TRBs armed",
            ci,
            configured,
            u8::from(kbd_ready),
            u8::from(mouse_ready),
            ep_trbs
        );
    }
    Ok(CtrlSummary {
        legacy: legacy_status,
        version,
        slots,
        intrs,
        ports,
        connected,
        ctx_size: ctx,
        ac64: is64,
        irq_mode: mode,
        vector: vec_num,
        scratchpads: num_sp,
        devices,
        hid,
        kbd,
        mouse,
        kbd_ep,
        kbd_mps,
        mouse_ep,
        mouse_mps,
        configured,
        kbd_ready,
        mouse_ready,
        ep_trbs,
    })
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
    crate::report!("usb.configured", "0");
    crate::report!("usb.kbd_ready", "0");
    crate::report!("usb.mouse_ready", "0");
    crate::report!("usb.ep_trbs", "0");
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
fn enumerate_ports(ci: usize) -> (usize, usize, usize, usize, u8, u16, u8, u16) {
    let (op, max_ports) = {
        let guard = CONTROLLERS.lock();
        match guard.get(ci) {
            Some(c) => (c.op, c.max_ports),
            None => return (0, 0, 0, 0, 0, 0, 0, 0),
        }
    };
    let mut devices = 0usize;
    let mut usable: Vec<HidInterface> = Vec::new();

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
        // Wait for the port to be enabled and the speed to settle. VMware's
        // virtual USB mouse only comes up after a real PR write and may take
        // longer than a few milliseconds to finish link training.
        let _ = device::wait_until(200_000, || {
            let sc = read32(op, off);
            sc & PORTSC_PED != 0 && (sc >> PORTSC_SPEED_SHIFT) & 0xF != 0
        });
        let sc = read32(op, off);
        let speed = (sc >> PORTSC_SPEED_SHIFT) & 0xF;
        let pls = (sc >> PORTSC_PLS_SHIFT) & 0xF;
        // Clear the change bits left by connect/reset.
        write32(op, off, PORTSC_PP | PORTSC_CHANGE_BITS);
        kprintln!("[xhci] port {} connect ({})", port_num, speed_name(speed));
        if speed == 0 || sc & PORTSC_PED == 0 {
            kprintln!(
                "[xhci] port {} reset failed (no speed, pls {}, portsc {:#010x})",
                port_num,
                pls,
                sc
            );
            continue;
        }
        match enumerate_device(ci, DevPath::root(port_num as u8), speed) {
            Ok(out) => {
                devices += out.devices;
                usable.extend(out.hids);
            }
            Err(e) => {
                kprintln!("[xhci] port {} enumerate failed: {}", port_num, e);
            }
        }
    }
    let mut hid = 0usize;
    let mut kbd = 0usize;
    let mut mouse = 0usize;
    let mut kbd_ep = 0u8;
    let mut kbd_mps = 0u16;
    let mut mouse_ep = 0u8;
    let mut mouse_mps = 0u16;
    for h in usable.iter() {
        hid += 1;
        if h.kbd {
            kbd += 1;
            if kbd_ep == 0 {
                kbd_ep = h.ep_addr;
                kbd_mps = h.mps;
            }
        }
        if h.mouse {
            mouse += 1;
            if mouse_ep == 0 {
                mouse_ep = h.ep_addr;
                mouse_mps = h.mps;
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
    /// address. `slot_id` goes into bits 31:24 and `ep_id` into bits 20:16 of
    /// the control dword (0 for commands without a slot / endpoint, e.g.
    /// No-Op / Enable Slot). Closes the ring through the Link TRB (TC=1) when
    /// the enqueue pointer reaches the last slot.
    fn enqueue_command(
        &mut self,
        slot_id: u8,
        ep_id: u8,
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
        let d3 = ((slot_id as u32) << 24)
            | ((ep_id as u32) << 16)
            | (trb_type << TRB_TYPE_SHIFT)
            | self.cmd_cycle;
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
                if ep_id == EP0_DCI {
                    // Control transfer completion: consumed by the EP0 waiter.
                    self.last_transfer = Some(TransferDone {
                        slot_id,
                        ep_id,
                        code,
                        residual,
                    });
                } else {
                    // HID interrupt-IN completion: decode the report, push
                    // the events into the input ring and re-arm the TRB.
                    self.on_hid_transfer(slot_id, ep_id, code, residual, ptr);
                }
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

    /// Handle one Transfer Event on a HID interrupt-IN endpoint: read the
    /// report from its DMA slot, decode it into unified input events (pushed
    /// into the input ring as `Source::Usb`) and re-arm the TRB. A completion
    /// code other than Success / Short Packet marks the endpoint for reset;
    /// the actual recovery runs in `poll()` outside this lock.
    fn on_hid_transfer(
        &mut self,
        slot_id: u8,
        ep_id: u8,
        code: u32,
        residual: u32,
        trb_ptr: u64,
    ) {
        let db = self.db;
        let Some(ep) = self
            .endpoints
            .iter_mut()
            .find(|e| e.slot_id == slot_id && e.ep_dci == ep_id)
        else {
            return;
        };
        let len = ep.trb_len();
        let index = if trb_ptr >= ep.ring.phys {
            ((trb_ptr - ep.ring.phys) / 16) as usize
        } else {
            usize::MAX
        };
        if code != COMPLETION_SUCCESS && code != COMPLETION_SHORT_PACKET {
            ep.errors += 1;
            ep.needs_reset = true;
            kprintln!(
                "[usb] HID ep slot {} dci {} transfer error (code {}), endpoint reset scheduled",
                slot_id,
                ep_id,
                code
            );
            return;
        }
        if index >= HID_EP_TRBS {
            // Event does not point at one of our report TRBs; nothing to read
            // or re-arm (count it so the anomaly is visible in the stats).
            ep.errors += 1;
            return;
        }
        let actual = len.saturating_sub(residual as usize).min(len);
        if actual > 0 {
            let mut buf = [0u8; HID_REPORT_SLOT];
            // SAFETY: slot `index` lies inside the page owned by `report_buf`.
            unsafe {
                let src = ep.report_buf.virt_ptr().add(index * HID_REPORT_SLOT);
                core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), actual);
            }
            // Keep a few raw samples for the boot-screen diagnostics so a
            // mouse/keyboard collection that produces reports without a
            // decoded event can be told apart from one that stays silent.
            // On map endpoints prefer pointer-collection reports (plus the
            // very first report seen) so keyboard traffic does not fill the
            // samples before the mouse is moved.
            let want_sample = match &ep.decoder {
                HidDecoder::Keyboard(_) => false,
                HidDecoder::BootMouse(_) => true,
                HidDecoder::Map(map) => {
                    map.is_pointer_report(&buf[..actual])
                        || ep.sample_n == 0
                        || !ep.already_sampled(&buf[..actual])
                }
            };
            if want_sample && (ep.sample_n as usize) < ep.samples.len() {
                let slot = ep.sample_n as usize;
                let n = actual.min(ep.samples[slot].len());
                ep.samples[slot][..n].copy_from_slice(&buf[..n]);
                ep.sample_len[slot] = n as u8;
                ep.sample_actual[slot] = actual.min(255) as u8;
                ep.sample_n += 1;
                SAMPLE_PENDING.store(true, Ordering::Relaxed);
            }
            match &mut ep.decoder {
                HidDecoder::Keyboard(kbd) => {
                    let blank = KeyEvent {
                        key: Key::Up,
                        pressed: false,
                        source: input::Source::Usb,
                    };
                    let mut out = [blank; HID_MAX_KEY_EVENTS];
                    let n = kbd.feed(&buf[..actual], &mut out);
                    for ev in &out[..n] {
                        input::push_event(InputEvent::Key(*ev));
                    }
                    ep.report_count += 1;
                }
                HidDecoder::BootMouse(mouse) => {
                    if let Some(ev) = mouse.feed(&buf[..actual]) {
                        input::push_event(InputEvent::Mouse(ev));
                    }
                    ep.report_count += 1;
                    ep.ptr_reports += 1;
                }
                HidDecoder::Map(map) => {
                    let blank = KeyEvent {
                        key: Key::Up,
                        pressed: false,
                        source: input::Source::Usb,
                    };
                    let mut out = [blank; HID_MAX_KEY_EVENTS];
                    let (n, ptr_ev) = map.feed(&buf[..actual], &mut out);
                    for ev in &out[..n] {
                        input::push_event(InputEvent::Key(*ev));
                    }
                    if let Some(ev) = ptr_ev {
                        input::push_event(ev);
                    }
                    let id = if map.uses_report_ids() { buf[0] } else { 0 };
                    if (id as usize) < ep.id_counts.len() {
                        ep.id_counts[id as usize] += 1;
                    }
                    if map.is_pointer_report(&buf[..actual]) {
                        ep.ptr_reports += 1;
                    }
                    ep.report_count += 1;
                }
            }
        }
        // Re-arm: push the next TRB pointing at the report slot this
        // completion freed (the ring enqueue position equals the completed
        // index because exactly one TRB is re-armed per completion), then
        // ring the endpoint doorbell.
        let addr = ep.report_buf.phys() + (index * HID_REPORT_SLOT) as u64;
        ep.ring.push(
            addr as u32,
            (addr >> 32) as u32,
            len as u32,
            (TRB_NORMAL << TRB_TYPE_SHIFT) | TRB_IOC,
        );
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, slot_id as u64 * 4, ep_id as u32);
    }
}

/// Issue one command TRB on the command ring (doorbell 0) and wait for its
/// Command Completion Event. Returns the completion code and Slot ID. Works
/// both with MSI/MSI-X delivery and in polled mode (legacy PIC backend).
fn send_command(
    ci: usize,
    slot_id: u8,
    d0: u32,
    d1: u32,
    d2: u32,
    trb_type: u32,
    timeout_us: u64,
) -> Result<Completion> {
    send_command_ep(ci, slot_id, 0, d0, d1, d2, trb_type, timeout_us)
}

/// Like `send_command`, with an Endpoint ID in bits 20:16 of the command TRB
/// (used by Reset Endpoint and Set TR Dequeue Pointer).
fn send_command_ep(
    ci: usize,
    slot_id: u8,
    ep_id: u8,
    d0: u32,
    d1: u32,
    d2: u32,
    trb_type: u32,
    timeout_us: u64,
) -> Result<Completion> {
    {
        let mut guard = CONTROLLERS.lock();
        let c = guard
            .get_mut(ci)
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        let ptr = c.enqueue_command(slot_id, ep_id, d0, d1, d2, trb_type);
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
        let mut guard = CONTROLLERS.lock();
        let Some(c) = guard.get_mut(ci) else {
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
        let mut guard = CONTROLLERS.lock();
        if let Some(c) = guard.get_mut(ci) {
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
fn wait_transfer(ci: usize, slot_id: u8, ep_id: u8, timeout_us: u64) -> Result<TransferDone> {
    let mut got = None;
    let done = device::wait_until(timeout_us, || {
        let mut guard = CONTROLLERS.lock();
        let Some(c) = guard.get_mut(ci) else {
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
fn control_in(
    ci: usize,
    slot_id: u8,
    setup: [u8; 8],
    buf: &mut [u8],
    timeout_us: u64,
) -> Result<usize> {
    let len = buf.len();
    if len == 0 || len > 4096 {
        return Err(Error::invalid("xhci: control transfer length out of range"));
    }
    let setup_d0 = u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]);
    let setup_d1 = u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]);
    {
        let mut guard = CONTROLLERS.lock();
        let c = guard
            .get_mut(ci)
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
    let ev = wait_transfer(ci, slot_id, EP0_DCI, timeout_us)?;
    if ev.code != COMPLETION_SUCCESS && ev.code != COMPLETION_SHORT_PACKET {
        return Err(completion_error(ev.code));
    }
    let actual = len.saturating_sub(ev.residual as usize).min(len);
    if actual > 0 {
        let guard = CONTROLLERS.lock();
        let c = guard
            .get(ci)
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

/// One control transfer without a data stage on EP0: Setup Stage (IDT, TRT =
/// no data) + Status Stage (IN, IOC). Used for SET_CONFIGURATION and the HID
/// class requests (SET_IDLE / SET_PROTOCOL).
fn control_no_data(ci: usize, slot_id: u8, setup: [u8; 8], timeout_us: u64) -> Result<()> {
    let setup_d0 = u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]);
    let setup_d1 = u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]);
    {
        let mut guard = CONTROLLERS.lock();
        let c = guard
            .get_mut(ci)
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        let db = c.db;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        dev.ep0.push(
            setup_d0,
            setup_d1,
            8,
            (TRB_SETUP << TRB_TYPE_SHIFT) | TRB_IDT,
        );
        // No data stage: the status stage is IN (device acknowledges with ZLP).
        dev.ep0
            .push(0, 0, 0, (TRB_STATUS << TRB_TYPE_SHIFT) | TRB_IOC | TRB_DIR_IN);
        c.last_transfer = None;
        core::sync::atomic::fence(Ordering::SeqCst);
        write32(db, slot_id as u64 * 4, EP0_DCI as u32);
    }
    let ev = wait_transfer(ci, slot_id, EP0_DCI, timeout_us)?;
    if ev.code != COMPLETION_SUCCESS && ev.code != COMPLETION_SHORT_PACKET {
        return Err(completion_error(ev.code));
    }
    Ok(())
}

/// Standard SET_CONFIGURATION request (host-to-device, recipient device).
fn set_configuration_setup(config_value: u8) -> [u8; 8] {
    [0x00, USB_REQ_SET_CONFIGURATION, config_value, 0, 0, 0, 0, 0]
}

/// HID class request to an interface with no data stage and a `wValue`
/// argument (SET_IDLE value 0 = indefinite; SET_PROTOCOL value 0 = boot
/// protocol, 1 = report protocol).
fn hid_class_setup_value(request: u8, value: u16, interface: u8) -> [u8; 8] {
    [
        0x21,
        request,
        value as u8,
        (value >> 8) as u8,
        interface,
        0,
        0,
        0,
    ]
}

/// HID class request with `wValue` 0 (see `hid_class_setup_value`).
fn hid_class_setup(request: u8, interface: u8) -> [u8; 8] {
    hid_class_setup_value(request, 0, interface)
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

fn enable_slot(ci: usize) -> Result<u8> {
    let comp = send_command(ci, 0, 0, 0, 0, TRB_ENABLE_SLOT, 1_000_000)?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Enable Slot command failed"));
    }
    if comp.slot_id == 0 {
        return Err(Error::hardware("xhci: Enable Slot returned slot 0"));
    }
    Ok(comp.slot_id as u8)
}

/// Slot Context dwords for a device at `path` (xHCI spec 6.2.2, same field
/// layout as Linux's `struct xhci_slot_ctx`):
/// - dword0: Route String[19:0] | Speed[23:20] | MTT[25] | Hub[26] |
///   Context Entries[31:27],
/// - dword1: Root Hub Port Number[23:16] | Number of Ports[31:24] (hubs),
/// - dword2: TT Hub Slot ID[7:0] | TT Port Number[15:8] (full/low-speed
///   device behind a high-speed hub; the controller then does the split
///   transactions itself).
/// Pure so the selftest can check the field packing without a controller.
fn slot_dwords(
    path: &DevPath,
    speed: u32,
    is_hub: bool,
    hub_ports: u8,
    context_entries: u8,
) -> [u32; 4] {
    let mut d0 = (path.route & 0xF_FFFF)
        | ((speed & 0xF) << 20)
        | (((context_entries as u32) & 0x1F) << 27);
    let behind_hub_tt = path.hub_slot != 0 && path.parent_hs && speed <= 2;
    if behind_hub_tt && path.multi_tt {
        d0 |= 1 << 25; // MTT: connected through a high-speed multi-TT hub
    }
    if is_hub {
        d0 |= 1 << 26; // Hub: the slot is a hub (Number of Ports is valid)
    }
    let mut d1 = ((path.root_port as u32) & 0xFF) << 16;
    if is_hub {
        d1 |= ((hub_ports as u32) & 0xFF) << 24;
    }
    let d2 = if behind_hub_tt {
        (path.hub_slot as u32) | ((path.hub_port as u32) << 8)
    } else {
        0
    };
    [d0, d1, d2, 0]
}

/// Fill an Input Context for Address Device / Evaluate Context: Input
/// Control Context adds Slot + EP0, Slot Context carries route/speed/root
/// port/TT/context entries, EP0 Context is the control endpoint with its ring.
fn write_input_context(
    buf: &DmaBuffer,
    ctx_size: usize,
    path: &DevPath,
    speed: u32,
    mps: u16,
    ring_phys: u64,
) {
    let va = buf.virt_ptr() as u64;
    // Input Control Context: Drop = 0, Add = Slot Context + EP0 Context.
    write32(va, 0x00, 0);
    write32(va, 0x04, (1 << CTX_SLOT) | (1 << CTX_EP0));
    // Slot Context: route string, speed, context entries = 1 (EP0 only),
    // root hub port number (1-based), TT info when behind a high-speed hub.
    let s = ((1 + CTX_SLOT) * ctx_size) as u64;
    let d = slot_dwords(path, speed, false, 0, 1);
    for (i, w) in d.iter().enumerate() {
        write32(va, s + (i as u64) * 4, *w);
    }
    // Default control endpoint context.
    let e = ((1 + CTX_EP0) * ctx_size) as u64;
    write32(va, e + 0x00, 0);
    write32(va, e + 0x04, (EP_TYPE_CONTROL << 3) | ((mps as u32) << 16));
    write32(va, e + 0x08, ((ring_phys as u32) & !0xF) | 1); // deq + DCS=1
    write32(va, e + 0x0C, (ring_phys >> 32) as u32);
    write32(va, e + 0x10, 8); // average TRB length
}

/// Endpoint Context Interval field: the controller services the endpoint
/// every 2^field * 125 µs. High/Super speed bInterval already encodes the
/// period as 2^(bInterval-1) microframes, so the field is `bInterval - 1`.
/// Full/Low speed bInterval is in 1 ms frames (8 microframes each), rounded
/// down to a power of two. (QEMU's hcd-xhci reads the field as this exponent:
/// `interval = 1 << field`.)
fn interval_exponent(speed: u32, b_interval: u8) -> u8 {
    match speed {
        3 | 4 | 5 => b_interval.clamp(1, 16) - 1,
        _ => {
            let microframes = (b_interval.max(1) as u32) * 8;
            let exponent = 31 - microframes.leading_zeros();
            exponent.clamp(3, 10) as u8
        }
    }
}

/// Fill an Input Context for Configure Endpoint: Add Slot + the Interrupt IN
/// endpoint context at index `ep_dci`; the Slot Context keeps the device's
/// topology (route/TT/root port, hub bits) and raises Context Entries to the
/// highest DCI.
fn write_ep_input_context(
    buf: &DmaBuffer,
    ctx_size: usize,
    path: &DevPath,
    speed: u32,
    is_hub: bool,
    hub_ports: u8,
    info: &HidInterface,
    ring_phys: u64,
    interval: u8,
    context_entries: u8,
) {
    let va = buf.virt_ptr() as u64;
    // Input Control Context: Drop = none, Add = Slot Context + endpoint.
    write32(va, 0x00, 0);
    write32(va, 0x04, (1 << CTX_SLOT) | (1 << info.ep_dci));
    // Slot Context: route, speed, Context Entries = highest DCI of every
    // endpoint that should exist on this device (a composite device with two
    // HID interfaces keeps both endpoint contexts), root port, TT/hub bits.
    let s = ((1 + CTX_SLOT) * ctx_size) as u64;
    let d = slot_dwords(path, speed, is_hub, hub_ports, context_entries);
    for (i, w) in d.iter().enumerate() {
        write32(va, s + (i as u64) * 4, *w);
    }
    // Endpoint Context (index = DCI): Interval exponent, CErr=3, EP type
    // Interrupt IN, max packet size, ring dequeue pointer with DCS=1, average
    // TRB length.
    let e = ((1 + info.ep_dci as usize) * ctx_size) as u64;
    write32(va, e + 0x00, (interval as u32) << 16);
    write32(
        va,
        e + 0x04,
        (3 << 1) | (EP_TYPE_INTERRUPT_IN << 3) | ((info.mps as u32) << 16),
    );
    write32(va, e + 0x08, ((ring_phys as u32) & !0xF) | 1);
    write32(va, e + 0x0C, (ring_phys >> 32) as u32);
    write32(va, e + 0x10, info.mps as u32);
}

/// Fill an Input Context that updates only the Slot Context of a hub: Hub
/// bit + Number of Ports (bNbrPorts) so the controller can use the hub as a
/// Transaction Translator for its full/low-speed downstream devices.
fn write_hub_slot_context(
    buf: &DmaBuffer,
    ctx_size: usize,
    path: &DevPath,
    speed: u32,
    hub_ports: u8,
) {
    let va = buf.virt_ptr() as u64;
    write32(va, 0x00, 0);
    write32(va, 0x04, 1 << CTX_SLOT);
    let s = ((1 + CTX_SLOT) * ctx_size) as u64;
    let d = slot_dwords(path, speed, true, hub_ports, 1);
    for (i, w) in d.iter().enumerate() {
        write32(va, s + (i as u64) * 4, *w);
    }
}

/// Add one HID interrupt-IN endpoint context to its slot (Configure Endpoint
/// command, type 12).
fn configure_endpoint(ci: usize, slot_id: u8, info: &HidInterface, ring_phys: u64) -> Result<()> {
    let phys = {
        let mut guard = CONTROLLERS.lock();
        let c = guard
            .get_mut(ci)
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        let ctx_size = c.ctx_size;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        dev.in_ctx.zero();
        let interval = interval_exponent(dev.speed, info.interval);
        // Keep the slot's Context Entries at the highest DCI across all HID
        // endpoints already configured for this device (composite devices
        // expose several interfaces; a later interface with a lower DCI must
        // not truncate the endpoint context set).
        let existing_max = c
            .endpoints
            .iter()
            .filter(|e| e.ctrl == ci && e.slot_id == slot_id)
            .map(|e| e.ep_dci)
            .max()
            .unwrap_or(0);
        let context_entries = existing_max.max(info.ep_dci);
        write_ep_input_context(
            &dev.in_ctx,
            ctx_size,
            &dev.path,
            dev.speed,
            dev.is_hub,
            dev.hub_ports,
            info,
            ring_phys,
            interval,
            context_entries,
        );
        core::sync::atomic::fence(Ordering::SeqCst);
        dev.in_ctx.phys()
    };
    let comp = send_command(
        ci,
        slot_id,
        phys as u32,
        (phys >> 32) as u32,
        0,
        TRB_CONFIGURE_ENDPOINT,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Configure Endpoint command failed"));
    }
    Ok(())
}

/// Mark a slot as a hub in the controller's Slot Context (Configure Endpoint
/// with only the Slot Context added).
fn configure_hub_slot(ci: usize, slot_id: u8, hub_ports: u8) -> Result<()> {
    let phys = {
        let mut guard = CONTROLLERS.lock();
        let c = guard
            .get_mut(ci)
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        let ctx_size = c.ctx_size;
        let dev = c
            .devices
            .iter_mut()
            .find(|d| d.slot_id == slot_id)
            .ok_or(Error::missing("xhci: no such USB slot"))?;
        dev.in_ctx.zero();
        write_hub_slot_context(&dev.in_ctx, ctx_size, &dev.path, dev.speed, hub_ports);
        core::sync::atomic::fence(Ordering::SeqCst);
        dev.in_ctx.phys()
    };
    let comp = send_command(
        ci,
        slot_id,
        phys as u32,
        (phys >> 32) as u32,
        0,
        TRB_CONFIGURE_ENDPOINT,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        return Err(Error::hardware("xhci: Configure Endpoint (hub slot) command failed"));
    }
    Ok(())
}

/// Arm a HID endpoint's ring: `HID_EP_TRBS` Normal TRBs with IOC, one per
/// report slot, then ring the endpoint doorbell.
fn arm_hid_ring(ep: &mut HidEndpoint, db: u64) {
    let len = ep.trb_len();
    let base = ep.report_buf.phys();
    for i in 0..HID_EP_TRBS {
        let addr = base + (i * HID_REPORT_SLOT) as u64;
        ep.ring.push(
            addr as u32,
            (addr >> 32) as u32,
            len as u32,
            (TRB_NORMAL << TRB_TYPE_SHIFT) | TRB_IOC,
        );
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    write32(db, ep.slot_id as u64 * 4, ep.ep_dci as u32);
}

/// How one HID interface is driven after classification.
#[derive(Clone, Copy)]
enum HidSetup {
    BootKeyboard,
    BootMouse,
    /// Report-descriptor driven decoding. `boot_iface` is true when the
    /// interface is a boot HID interface (subclass 1) switched to report
    /// protocol so a secondary pointer collection can be read; false for
    /// generic subclass-0 interfaces.
    Map { map: HidReportMap, boot_iface: bool },
}

/// TRB transfer length for one report: one or more whole packets of
/// `wMaxPacketSize`, so a short packet or an exact-length report ends the
/// TRB after exactly one report, capped at the report slot size.
fn hid_trb_len(mps: u16, max_report_len: usize) -> usize {
    let mps = (mps as usize).max(1);
    let need = max_report_len.max(1);
    let len = if need <= mps {
        mps
    } else {
        ((need + mps - 1) / mps) * mps
    };
    len.min(HID_REPORT_SLOT).max(1)
}

/// Bring up one parsed HID interface (stage 5d): SET_CONFIGURATION once per
/// device, HID SET_IDLE(0) and the protocol request, Configure Endpoint,
/// then arm the interrupt-IN ring. Any failure is returned to the caller,
/// which logs it and keeps the other interfaces working.
fn setup_hid_endpoint(
    ci: usize,
    info: &HidInterface,
    setup: HidSetup,
    report_desc: &[u8],
) -> Result<HidEndpoint> {
    let slot_id = info.slot_id;

    // 1. Put the device in the Configured state (once per device).
    let need_config = {
        let guard = CONTROLLERS.lock();
        match guard
            .get(ci)
            .and_then(|c| c.devices.iter().find(|d| d.slot_id == slot_id))
        {
            Some(d) => !d.configured,
            None => return Err(Error::missing("xhci: no such USB slot")),
        }
    };
    if need_config {
        control_no_data(ci, slot_id, set_configuration_setup(info.config_value), 500_000)?;
        let mut guard = CONTROLLERS.lock();
        if let Some(c) = guard.get_mut(ci) {
            if let Some(d) = c.devices.iter_mut().find(|d| d.slot_id == slot_id) {
                d.configured = true;
            }
        }
    }

    // 2. HID class requests. Idle 0 = report only on change (boot devices
    //    require it; generic HID devices get it best-effort). Boot interfaces
    //    normally switch to the boot report format; a boot interface that
    //    also exposes a pointer collection switches to report protocol
    //    instead so its report descriptor (report IDs) is honoured. Generic
    //    interfaces keep their report-descriptor format.
    let (kbd, mouse, max_report_len, decoder) = match setup {
        HidSetup::BootKeyboard => {
            control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_IDLE, info.interface),
                500_000,
            )?;
            control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_PROTOCOL, info.interface),
                500_000,
            )?;
            (
                true,
                false,
                HID_KBD_REPORT_LEN,
                HidDecoder::Keyboard(HidKeyboardDecoder::new()),
            )
        }
        HidSetup::BootMouse => {
            control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_IDLE, info.interface),
                500_000,
            )?;
            control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_PROTOCOL, info.interface),
                500_000,
            )?;
            (
                false,
                true,
                4,
                HidDecoder::BootMouse(HidMouseDecoder::new()),
            )
        }
        HidSetup::Map { map, boot_iface } => {
            let _ = control_no_data(
                ci,
                slot_id,
                hid_class_setup(HID_REQ_SET_IDLE, info.interface),
                500_000,
            );
            if boot_iface {
                // wValue 1 = report protocol (wValue 0 is boot protocol).
                control_no_data(
                    ci,
                    slot_id,
                    hid_class_setup_value(HID_REQ_SET_PROTOCOL, 1, info.interface),
                    500_000,
                )?;
            }
            (
                map.has_keyboard(),
                map.has_pointer(),
                map.max_report_len(),
                HidDecoder::Map(HidMapDecoder::new(map)),
            )
        }
    };

    // 3. Interrupt-IN ring, report slots and the endpoint context.
    let ring = TrbRing::new(HID_EP_TRBS)?;
    let report_buf = DmaBuffer::alloc(1)?;
    report_buf.zero();
    configure_endpoint(ci, slot_id, info, ring.phys)?;

    let db = {
        let guard = CONTROLLERS.lock();
        guard
            .get(ci)
            .map(|c| c.db)
            .ok_or(Error::internal("xhci: controller vanished"))?
    };
    let mut desc_buf = [0u8; 512];
    let desc_len = report_desc.len().min(desc_buf.len());
    desc_buf[..desc_len].copy_from_slice(&report_desc[..desc_len]);
    let mut ep = HidEndpoint {
        ctrl: ci,
        slot_id,
        interface: info.interface,
        kbd,
        mouse,
        ep_addr: info.ep_addr,
        ep_dci: info.ep_dci,
        mps: info.mps,
        interval: info.interval,
        trb_len: hid_trb_len(info.mps, max_report_len),
        ring,
        report_buf,
        decoder,
        report_count: 0,
        ptr_reports: 0,
        id_counts: [0; 16],
        errors: 0,
        needs_reset: false,
        samples: [[0; 16]; 6],
        sample_len: [0; 6],
        sample_actual: [0; 6],
        sample_n: 0,
        sample_printed: 0,
        desc_buf,
        desc_len: desc_len as u16,
        desc_declared: info.report_len,
    };
    arm_hid_ring(&mut ep, db);
    Ok(ep)
}

/// Recover an errored interrupt-IN endpoint: put it in the Stopped state
/// (Reset Endpoint for a Halted endpoint, Stop Endpoint for a Running one),
/// Set TR Dequeue Pointer back to ring entry 0, restart the software ring
/// and re-arm all TRBs. Runs from `poll()` with the controller lock released.
fn recover_hid_endpoint(ci: usize, slot_id: u8, ep_dci: u8) -> Result<()> {
    let ring_phys = {
        let guard = CONTROLLERS.lock();
        let c = guard
            .get(ci)
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        c.endpoints
            .iter()
            .find(|e| e.slot_id == slot_id && e.ep_dci == ep_dci)
            .ok_or(Error::missing("xhci: no such HID endpoint"))?
            .ring
            .phys
    };
    // After a transfer error the controller normally halts the endpoint, so
    // Reset Endpoint (Halted -> Stopped, data toggle cleared) succeeds. If
    // the endpoint is still Running, Reset Endpoint fails with Context State
    // Error (19) and Stop Endpoint (Running -> Stopped) is the right command.
    let reset = send_command_ep(ci, slot_id, ep_dci, 0, 0, 0, TRB_RESET_ENDPOINT, 1_000_000)?;
    if reset.code != COMPLETION_SUCCESS {
        kprintln!(
            "[usb] HID ep slot {} dci {} reset completion code {}",
            slot_id,
            ep_dci,
            reset.code
        );
        let stop =
            send_command_ep(ci, slot_id, ep_dci, 0, 0, 0, TRB_STOP_ENDPOINT, 1_000_000)?;
        if stop.code != COMPLETION_SUCCESS && stop.code != COMPLETION_CONTEXT_STATE {
            kprintln!(
                "[usb] HID ep slot {} dci {} stop completion code {}",
                slot_id,
                ep_dci,
                stop.code
            );
        }
    }
    let ptr = ring_phys | 1; // DCS = 1
    let comp = send_command_ep(
        ci,
        slot_id,
        ep_dci,
        ptr as u32,
        (ptr >> 32) as u32,
        0,
        TRB_SET_TR_DEQUEUE,
        1_000_000,
    )?;
    if comp.code != COMPLETION_SUCCESS {
        kprintln!(
            "[usb] HID ep slot {} dci {} Set TR Dequeue Pointer completion code {}",
            slot_id,
            ep_dci,
            comp.code
        );
        return Err(Error::hardware("xhci: Set TR Dequeue Pointer command failed"));
    }
    let mut guard = CONTROLLERS.lock();
    let c = guard
        .get_mut(ci)
        .ok_or(Error::missing("xhci: controller not initialised"))?;
    let db = c.db;
    let ep = c
        .endpoints
        .iter_mut()
        .find(|e| e.slot_id == slot_id && e.ep_dci == ep_dci)
        .ok_or(Error::missing("xhci: no such HID endpoint"))?;
    ep.ring.reset();
    arm_hid_ring(ep, db);
    Ok(())
}

/// Enable a slot, allocate its contexts + EP0 ring and issue Address Device.
fn address_device(ci: usize, path: DevPath, speed: u32) -> Result<UsbDevice> {
    let slot_id = enable_slot(ci)?;
    let dev_ctx = DmaBuffer::alloc(1)?;
    dev_ctx.zero();
    let in_ctx = DmaBuffer::alloc(1)?;
    in_ctx.zero();
    let ep0 = TrbRing::new(RING_TRBS - 1)?;
    let scratch = DmaBuffer::alloc(1)?;
    scratch.zero();
    let mps = ep0_mps_for_speed(speed);
    let ctx_size = {
        let guard = CONTROLLERS.lock();
        let c = guard
            .get(ci)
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
    write_input_context(&in_ctx, ctx_size, &path, speed, mps, ep0.phys);
    core::sync::atomic::fence(Ordering::SeqCst);
    let comp = send_command(
        ci,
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
        path,
        speed,
        is_hub: false,
        hub_ports: 0,
        _dev_ctx: dev_ctx,
        in_ctx,
        ep0,
        ep0_mps: mps,
        scratch,
        configured: false,
        vendor: 0,
        product: 0,
        dev_class: 0,
        dev_subclass: 0,
        dev_protocol: 0,
        manufacturer: String::new(),
        product_name: String::new(),
        cfg_desc: Vec::new(),
    })
}

/// Read a USB string descriptor (index from the device descriptor, language
/// ID 0x0409) and approximate it as ASCII for diagnostics. Returns an empty
/// string when the descriptor is absent or the transfer fails.
fn read_usb_string(ci: usize, slot_id: u8, index: u8) -> String {
    let mut out = String::new();
    if index == 0 {
        return out;
    }
    let mut buf = [0u8; 128];
    let setup = [
        0x80,
        0x06,
        index,
        0x03,
        0x09,
        0x04,
        buf.len() as u8,
        (buf.len() >> 8) as u8,
    ];
    let Ok(n) = control_in(ci, slot_id, setup, &mut buf, 200_000) else {
        return out;
    };
    if n < 4 || buf[1] != 0x03 {
        return out;
    }
    let mut i = 2usize;
    while i + 1 < n && buf[i] != 0 {
        let ch = u16::from_le_bytes([buf[i], buf[i + 1]]);
        if ch < 0x80 {
            out.push(ch as u8 as char);
        } else {
            out.push('?');
        }
        i += 2;
    }
    out
}

/// Update the EP0 max packet size through Evaluate Context (used for
/// full-speed devices whose bMaxPacketSize0 is larger than the initial 8).
fn update_ep0_mps(ci: usize, slot_id: u8, mps: u16) -> Result<()> {
    let phys = {
        let mut guard = CONTROLLERS.lock();
        let c = guard
            .get_mut(ci)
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
            &dev.path,
            dev.speed,
            mps,
            dev.ep0.phys,
        );
        core::sync::atomic::fence(Ordering::SeqCst);
        dev.ep0_mps = mps;
        dev.in_ctx.phys()
    };
    let comp = send_command(
        ci,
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
    // Interface currently open: (number, boot protocol or 0, generic flag,
    // report descriptor length from the HID descriptor).
    let mut current: Option<(u8, u8, bool, u16)> = None;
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
                    let boot = class == HID_CLASS
                        && subclass == HID_SUBCLASS_BOOT
                        && (protocol == HID_PROTOCOL_KEYBOARD
                            || protocol == HID_PROTOCOL_MOUSE);
                    current = if boot {
                        Some((iface, protocol, false, 0))
                    } else if class == HID_CLASS {
                        // Generic HID (subclass 0): layout comes from its
                        // report descriptor (e.g. VMware's virtual mouse).
                        Some((iface, 0, true, 0))
                    } else {
                        None
                    };
                }
            }
            DESC_HID => {
                if blen >= 9 {
                    if let Some(cur) = current.as_mut() {
                        cur.3 = (buf[off + 7] as u16) | ((buf[off + 8] as u16) << 8);
                    }
                }
            }
            DESC_ENDPOINT => {
                if blen >= 7 {
                    if let Some((iface, protocol, generic, report_len)) = current {
                        let addr = buf[off + 2];
                        let attr = buf[off + 3];
                        let mps =
                            ((buf[off + 4] as u16) | ((buf[off + 5] as u16) << 8)) & 0x07FF;
                        let interval = buf[off + 6];
                        if addr & 0x80 != 0 && attr & 0x03 == 0x03 {
                            let ep_num = addr & 0x0F;
                            let (kbd, mouse) = if generic {
                                (false, false)
                            } else {
                                (
                                    protocol == HID_PROTOCOL_KEYBOARD,
                                    protocol == HID_PROTOCOL_MOUSE,
                                )
                            };
                            hids.push(HidInterface {
                                slot_id,
                                config_value,
                                interface: iface,
                                protocol,
                                generic,
                                kbd,
                                mouse,
                                ep_addr: addr,
                                ep_dci: ep_num * 2 + 1,
                                mps,
                                interval,
                                report_len,
                            });
                            // Keep `current` open: a HID interface may declare
                            // more than one Interrupt IN endpoint (composite
                            // keyboard+mouse interfaces on gaming devices put
                            // the keyboard and pointer collections on separate
                            // endpoints). Every one of them is configured.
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

/// What one `enumerate_device` call found: the number of USB devices
/// addressed (the device itself plus anything behind it if it is a hub), the
/// slot of the first device, and the usable HID interfaces to bring up.
struct EnumOutcome {
    slot: u8,
    devices: usize,
    hids: Vec<HidInterface>,
}

/// True when the configuration descriptor contains a hub-class interface
/// (hubs normally declare class 0x09 at device level too).
fn cfg_has_hub_interface(buf: &[u8]) -> bool {
    let mut off = 0usize;
    while off + 2 <= buf.len() {
        let blen = buf[off] as usize;
        let btype = buf[off + 1];
        if blen < 2 || off + blen > buf.len() {
            break;
        }
        if btype == DESC_INTERFACE && blen >= 9 && buf[off + 5] == HUB_CLASS {
            return true;
        }
        off += blen;
    }
    false
}

/// Enumerate one connected port: Address Device, read the device descriptor
/// (8 -> 18 bytes), read the configuration descriptor (9 -> wTotalLength)
/// and parse HID boot interfaces. Hubs are configured and their downstream
/// ports enumerated recursively. Logs `[usb] dev ...` and `[usb] HID ...`.
fn enumerate_device(ci: usize, path: DevPath, speed: u32) -> Result<EnumOutcome> {
    let dev = address_device(ci, path, speed)?;
    let slot_id = dev.slot_id;
    {
        let mut guard = CONTROLLERS.lock();
        let c = guard
            .get_mut(ci)
            .ok_or(Error::missing("xhci: controller not initialised"))?;
        c.devices.push(dev);
    }

    // Device descriptor: 8 bytes first (works with any EP0 max packet), then
    // the full 18-byte descriptor.
    let mut head = [0u8; 8];
    let n = control_in(
        ci,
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
        let guard = CONTROLLERS.lock();
        guard
            .get(ci)
            .and_then(|c| c.devices.iter().find(|d| d.slot_id == slot_id))
            .map(|d| d.ep0_mps)
            .unwrap_or(0)
    };
    if speed == 1 && mps0 != 0 && mps0 as u16 != cur_mps {
        update_ep0_mps(ci, slot_id, mps0 as u16)?;
    }
    let mut desc = [0u8; 18];
    let n = control_in(
        ci,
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
    let manufacturer = read_usb_string(ci, slot_id, desc[14]);
    let product_name = read_usb_string(ci, slot_id, desc[15]);
    kprintln!(
        "[usb] dev {} {:04x}:{:04x} bcdUSB {:#06x} class {:02x}:{:02x}:{:02x} mps0 {} \"{}\"",
        slot_id,
        vendor,
        product,
        bcd_usb,
        desc[4],
        desc[5],
        desc[6],
        desc[7],
        product_name
    );

    // Configuration descriptor: 9-byte header, then wTotalLength bytes.
    let mut header = [0u8; 9];
    let n = control_in(
        ci,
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
        ci,
        slot_id,
        get_descriptor_setup(DESC_CONFIG, 0, 0, want as u16),
        &mut cfg[..want],
        500_000,
    )?;
    if n < 9 {
        return Err(Error::corrupt("xhci: short configuration descriptor"));
    }
    {
        let mut guard = CONTROLLERS.lock();
        if let Some(c) = guard.get_mut(ci) {
            if let Some(d) = c.devices.iter_mut().find(|d| d.slot_id == slot_id) {
                d.vendor = vendor;
                d.product = product;
                d.dev_class = desc[4];
                d.dev_subclass = desc[5];
                d.dev_protocol = desc[6];
                d.manufacturer = manufacturer.clone();
                d.product_name = product_name.clone();
                d.cfg_desc.clear();
                d.cfg_desc.extend_from_slice(&cfg[..n]);
            }
        }
    }
    // Hub-class device: configure it and enumerate the devices on its
    // downstream ports (the HID loop below does not apply to hubs).
    if desc[4] == HUB_CLASS || cfg_has_hub_interface(&cfg[..n]) {
        return enumerate_hub(ci, slot_id, path, speed, desc[6], &cfg[..n]);
    }
    let hids = parse_config(slot_id, &cfg[..n]);
    let mut usable = Vec::new();
    for h in &hids {
        let mut info = *h;
        // Fetch and parse the report descriptor. Generic interfaces need it
        // to know what they are; boot interfaces are checked too because a
        // boot keyboard may carry an extra pointer collection (macro/mouse
        // keys under a second report ID) that only report protocol exposes.
        let mut map: Option<HidReportMap> = None;
        let mut rb = [0u8; REPORT_DESC_MAX];
        let mut rb_len = 0usize;
        let mut skip_reason: Option<String> = None;
        if info.report_len != 0 {
            let want = (info.report_len as usize).min(REPORT_DESC_MAX);
            let setup = [
                0x81,
                0x06,
                0x00,
                DESC_REPORT,
                info.interface,
                0x00,
                (info.report_len & 0xFF) as u8,
                (info.report_len >> 8) as u8,
            ];
            match control_in(ci, slot_id, setup, &mut rb[..want], 500_000) {
                Ok(m) => {
                    rb_len = m;
                    if let Some(parsed) = HidReportMap::parse(&rb[..m]) {
                        if parsed.max_report_len() <= HID_REPORT_SLOT {
                            map = Some(parsed);
                        } else {
                            kprintln!(
                                "[usb] HID iface {} report map too large ({} bytes > {} byte slot)",
                                info.interface,
                                parsed.max_report_len(),
                                HID_REPORT_SLOT
                            );
                            let mut s = String::new();
                            let _ = write!(
                                s,
                                "report map too large ({} B > {} B slot)",
                                parsed.max_report_len(),
                                HID_REPORT_SLOT
                            );
                            skip_reason = Some(s);
                        }
                    } else {
                        skip_reason = Some(String::from(
                            "no keyboard/pointer collection in report descriptor",
                        ));
                    }
                }
                Err(e) => {
                    if info.generic {
                        kprintln!(
                            "[usb] HID generic iface {} report descriptor read failed: {}",
                            info.interface,
                            e
                        );
                    }
                    let mut s = String::new();
                    let _ = write!(s, "report descriptor read failed: {}", e);
                    skip_reason = Some(s);
                }
            }
        } else {
            skip_reason = Some(String::from("no report descriptor"));
        }
        let report_desc: &[u8] = &rb[..rb_len];
        if info.generic {
            // Generic HID interface (subclass 0): keyboard, pointer or both,
            // decoded from its report descriptor (with or without report IDs).
            let Some(parsed) = map else {
                let reason = skip_reason
                    .clone()
                    .unwrap_or_else(|| String::from("no keyboard/pointer collection"));
                if info.report_len == 0 {
                    kprintln!(
                        "[usb] HID generic iface {} skipped (no report descriptor)",
                        info.interface
                    );
                } else {
                    kprintln!(
                        "[usb] HID generic iface {} ep {:#04x} skipped (no keyboard/pointer collection)",
                        info.interface,
                        info.ep_addr
                    );
                }
                record_skipped(ci, &info, report_desc, reason);
                continue;
            };
            info.kbd = parsed.has_keyboard();
            info.mouse = parsed.has_pointer();
            info.protocol = if info.kbd {
                HID_PROTOCOL_KEYBOARD
            } else {
                HID_PROTOCOL_MOUSE
            };
            let mut first_ptr: Option<HidPointerLayout> = None;
            for i in 0..parsed.len() {
                if let Some(HidReportLayout::Pointer(p)) = parsed.get(i) {
                    first_ptr = Some(p);
                    break;
                }
            }
            if let Some(layout) = first_ptr {
                let kind = if layout.absolute {
                    "absolute"
                } else {
                    "relative"
                };
                kprintln!(
                    "[usb] HID generic pointer iface {} ep {:#04x} mps {} interval {} report {} bytes ({} buttons, {} X {} bits @{} {}..={}, Y {} bits @{} {}..={})",
                    info.interface,
                    info.ep_addr,
                    info.mps,
                    info.interval,
                    layout.report_len(),
                    layout.buttons_count,
                    kind,
                    layout.x_bits,
                    layout.x_bit,
                    layout.x_min,
                    layout.x_max,
                    layout.y_bits,
                    layout.y_bit,
                    layout.y_min,
                    layout.y_max
                );
            } else {
                kprintln!(
                    "[usb] HID generic keyboard iface {} ep {:#04x} mps {} interval {} report map {} byte(s)",
                    info.interface,
                    info.ep_addr,
                    info.mps,
                    info.interval,
                    parsed.max_report_len()
                );
            }
            if parsed.len() > 1 || parsed.uses_report_ids() {
                kprintln!(
                    "[usb] HID generic iface {} report map: {} report(s), report IDs {}, max {} byte(s)",
                    info.interface,
                    parsed.len(),
                    u8::from(parsed.uses_report_ids()),
                    parsed.max_report_len()
                );
            }
            match setup_hid_endpoint(
                ci,
                &info,
                HidSetup::Map {
                    map: parsed,
                    boot_iface: false,
                },
                report_desc,
            ) {
                Ok(ep) => {
                    kprintln!(
                        "[usb] HID generic iface {} configured: ep {:#04x} dci {} mps {} interval {} trb len {} ({} TRBs armed)",
                        ep.interface,
                        ep.ep_addr,
                        ep.ep_dci,
                        ep.mps,
                        ep.interval,
                        ep.trb_len(),
                        HID_EP_TRBS
                    );
                    let mut guard = CONTROLLERS.lock();
                    if let Some(c) = guard.get_mut(ci) {
                        c.endpoints.push(ep);
                    }
                    usable.push(info);
                }
                Err(e) => {
                    kprintln!(
                        "[usb] HID generic iface {} setup failed: {}",
                        info.interface,
                        e
                    );
                    let mut s = String::new();
                    let _ = write!(s, "endpoint setup failed: {}", e);
                    record_skipped(ci, &info, report_desc, s);
                }
            }
            continue;
        }
        // Boot HID interface (keyboard / mouse). A boot keyboard interface
        // whose report descriptor also defines a pointer collection (gaming
        // keyboard macro/mouse keys) is switched to report protocol and
        // decoded through the report map so both collections work.
        if info.protocol == HID_PROTOCOL_KEYBOARD {
            if let Some(parsed) = map {
                if parsed.has_pointer() {
                    info.kbd = parsed.has_keyboard();
                    info.mouse = true;
                    kprintln!(
                        "[usb] HID boot keyboard iface {} ep {:#04x} also has pointer collection: report protocol ({} report(s), max {} byte(s))",
                        info.interface,
                        info.ep_addr,
                        parsed.len(),
                        parsed.max_report_len()
                    );
                    match setup_hid_endpoint(
                        ci,
                        &info,
                        HidSetup::Map {
                            map: parsed,
                            boot_iface: true,
                        },
                        report_desc,
                    ) {
                        Ok(ep) => {
                            kprintln!(
                                "[usb] HID keyboard+pointer configured: iface {} ep {:#04x} dci {} mps {} interval {} trb len {} ({} TRBs armed)",
                                ep.interface,
                                ep.ep_addr,
                                ep.ep_dci,
                                ep.mps,
                                ep.interval,
                                ep.trb_len(),
                                HID_EP_TRBS
                            );
                            let mut guard = CONTROLLERS.lock();
                            if let Some(c) = guard.get_mut(ci) {
                                c.endpoints.push(ep);
                            }
                            usable.push(info);
                        }
                        Err(e) => {
                            kprintln!(
                                "[usb] HID keyboard+pointer iface {} setup failed: {}",
                                info.interface,
                                e
                            );
                            let mut s = String::new();
                            let _ = write!(s, "endpoint setup failed: {}", e);
                            record_skipped(ci, &info, report_desc, s);
                        }
                    }
                    continue;
                }
            }
        }
        let kind = if info.protocol == HID_PROTOCOL_KEYBOARD {
            "keyboard"
        } else {
            "mouse"
        };
        kprintln!(
            "[usb] HID boot {} ep {:#04x} mps {} interval {}",
            kind,
            info.ep_addr,
            info.mps,
            info.interval
        );
        let setup = if info.protocol == HID_PROTOCOL_KEYBOARD {
            HidSetup::BootKeyboard
        } else {
            HidSetup::BootMouse
        };
        match setup_hid_endpoint(ci, &info, setup, report_desc) {
            Ok(ep) => {
                kprintln!(
                    "[usb] HID boot {} configured: iface {} ep {:#04x} dci {} mps {} interval {} ({} TRBs armed)",
                    kind,
                    ep.interface,
                    ep.ep_addr,
                    ep.ep_dci,
                    ep.mps,
                    ep.interval,
                    HID_EP_TRBS
                );
                let mut guard = CONTROLLERS.lock();
                if let Some(c) = guard.get_mut(ci) {
                    c.endpoints.push(ep);
                }
                usable.push(info);
            }
            Err(e) => {
                kprintln!(
                    "[usb] HID boot {} iface {} setup failed: {}",
                    kind,
                    info.interface,
                    e
                );
                let mut s = String::new();
                let _ = write!(s, "endpoint setup failed: {}", e);
                record_skipped(ci, &info, report_desc, s);
            }
        }
    }
    Ok(EnumOutcome {
        slot: slot_id,
        devices: 1,
        hids: usable,
    })
}

/// Standard hub class request setup packets (USB 2.0 11.24): GetPortStatus is
/// a class IN request to the "other" recipient (0xA3), Set/ClearPortFeature
/// are class OUT requests to the "other" recipient (0x23) with wValue =
/// feature selector and wIndex = 1-based port number.
fn hub_port_status_setup(port: u8) -> [u8; 8] {
    [0xA3, HUB_REQ_GET_STATUS, 0, 0, port, 0, 4, 0]
}

fn hub_port_feature_setup(set: bool, port: u8, feature: u16) -> [u8; 8] {
    [
        0x23,
        if set { HUB_REQ_SET_FEATURE } else { HUB_REQ_CLEAR_FEATURE },
        feature as u8,
        (feature >> 8) as u8,
        port,
        0,
        0,
        0,
    ]
}

/// GetPortStatus: returns (wPortStatus, wPortChange).
fn hub_get_port_status(ci: usize, slot_id: u8, port: u8) -> Result<(u16, u16)> {
    let mut buf = [0u8; 4];
    let n = control_in(ci, slot_id, hub_port_status_setup(port), &mut buf, 200_000)?;
    if n < 4 {
        return Err(Error::corrupt("xhci: short hub port status"));
    }
    Ok((
        u16::from_le_bytes([buf[0], buf[1]]),
        u16::from_le_bytes([buf[2], buf[3]]),
    ))
}

fn hub_set_port_feature(ci: usize, slot_id: u8, port: u8, feature: u16) -> Result<()> {
    control_no_data(ci, slot_id, hub_port_feature_setup(true, port, feature), 200_000)
}

fn hub_clear_port_feature(ci: usize, slot_id: u8, port: u8, feature: u16) -> Result<()> {
    control_no_data(ci, slot_id, hub_port_feature_setup(false, port, feature), 200_000)
}

/// Bring up a hub-class device and enumerate its downstream ports (USB 2.0
/// chapter 11). USB 2.0 hubs are followed: a high-speed hub (single- or
/// multi-TT, protocol 1/2) hands its full/low-speed downstream devices to the
/// controller's Transaction Translator through the Slot Context TT fields,
/// which is where a mouse behind a USB2 hub sits. SuperSpeed hubs use a
/// different port status layout and are left alone (the hub itself is still
/// registered and shown in the log).
fn enumerate_hub(
    ci: usize,
    slot_id: u8,
    path: DevPath,
    speed: u32,
    dev_protocol: u8,
    cfg: &[u8],
) -> Result<EnumOutcome> {
    let mut devices = 1usize;
    let mut hids: Vec<HidInterface> = Vec::new();
    let proto_name = match dev_protocol {
        0 => "full-speed",
        1 => "high-speed single-TT",
        2 => "high-speed multi-TT",
        3 => "super-speed",
        _ => "unknown",
    };

    // Hub descriptor: bNbrPorts, wHubCharacteristics, bPwrOn2PwrGood (2 ms).
    let mut hd = [0u8; 16];
    let setup = [
        0xA0,
        HUB_REQ_GET_DESCRIPTOR,
        0x00,
        DESC_HUB,
        0,
        0,
        hd.len() as u8,
        0,
    ];
    let n = match control_in(ci, slot_id, setup, &mut hd, 500_000) {
        Ok(n) if n >= 7 && hd[1] == DESC_HUB => n,
        Ok(_) => {
            kprintln!("[usb] hub slot {}: bad hub descriptor", slot_id);
            return Ok(EnumOutcome { slot: slot_id, devices, hids });
        }
        Err(e) => {
            kprintln!("[usb] hub slot {}: hub descriptor read failed: {}", slot_id, e);
            return Ok(EnumOutcome { slot: slot_id, devices, hids });
        }
    };
    let _ = n;
    let nports = hd[2];
    let chars = u16::from_le_bytes([hd[3], hd[4]]);
    let pwr_good = hd[5];
    let cfg_value = cfg.get(5).copied().unwrap_or(1);
    kprintln!(
        "[usb] hub slot {}: {} port(s), char {:#06x}, power-on {} ms, {}",
        slot_id,
        nports,
        chars,
        pwr_good as u32 * 2,
        proto_name
    );

    // Configure the hub, then mark the slot as a hub (Hub bit + Number of
    // Ports) so the controller can use it as a Transaction Translator.
    if let Err(e) = control_no_data(ci, slot_id, set_configuration_setup(cfg_value), 500_000) {
        kprintln!("[usb] hub slot {}: SET_CONFIGURATION failed: {}", slot_id, e);
        return Ok(EnumOutcome { slot: slot_id, devices, hids });
    }
    {
        let mut guard = CONTROLLERS.lock();
        if let Some(c) = guard.get_mut(ci) {
            if let Some(d) = c.devices.iter_mut().find(|d| d.slot_id == slot_id) {
                d.configured = true;
                d.is_hub = true;
                d.hub_ports = nports;
            }
        }
    }
    if let Err(e) = configure_hub_slot(ci, slot_id, nports) {
        kprintln!(
            "[usb] hub slot {}: hub slot context update failed: {}",
            slot_id,
            e
        );
        return Ok(EnumOutcome { slot: slot_id, devices, hids });
    }

    // Only USB 2.0 hubs are followed (high-speed hubs with a TT, and
    // full-speed hubs). SuperSpeed hubs use a different port status layout
    // and are left alone.
    if (speed != 3 && speed != 1) || path.level > MAX_HUB_DEPTH {
        kprintln!(
            "[usb] hub slot {}: downstream ports skipped (speed {} level {} {})",
            slot_id,
            speed,
            path.level,
            proto_name
        );
        let mut guard = CONTROLLERS.lock();
        if let Some(c) = guard.get_mut(ci) {
            c.hubs.push(HubDiag {
                slot_id,
                ports: nports,
                connected: Vec::new(),
            });
        }
        return Ok(EnumOutcome { slot: slot_id, devices, hids });
    }

    // Power the downstream ports unless the hub has no power switching
    // (wHubCharacteristics bits 1:0: 0 = ganged, 1 = individual, 2 = none).
    if chars & 0x3 != 2 {
        for p in 1..=nports {
            let _ = hub_set_port_feature(ci, slot_id, p, HUB_FEAT_POWER);
        }
    }
    crate::task::thread::sleep_ms(pwr_good as u64 * 2 + 20);

    let multi_tt = dev_protocol == 2;
    let parent_hs = speed == 3;
    let mut connected: Vec<(u8, u16, u8)> = Vec::new();
    for p in 1..=nports {
        // Clear a stale connect change latch before reading the status.
        let _ = hub_clear_port_feature(ci, slot_id, p, HUB_FEAT_C_CONNECTION);
        let Ok((status, _change)) = hub_get_port_status(ci, slot_id, p) else {
            continue;
        };
        if status & HUB_PORT_CONNECTION == 0 {
            continue;
        }
        // Reset the port and wait for the hub to report C_PORT_RESET.
        let _ = hub_clear_port_feature(ci, slot_id, p, HUB_FEAT_C_RESET);
        if let Err(e) = hub_set_port_feature(ci, slot_id, p, HUB_FEAT_RESET) {
            kprintln!("[usb] hub slot {} port {}: reset request failed: {}", slot_id, p, e);
            continue;
        }
        let mut last = (status, 0u16);
        let done = device::wait_until(500_000, || match hub_get_port_status(ci, slot_id, p) {
            Ok((s, c)) => {
                last = (s, c);
                c & HUB_C_RESET != 0
            }
            Err(_) => false,
        });
        let _ = hub_clear_port_feature(ci, slot_id, p, HUB_FEAT_C_RESET);
        let (st, _ch) = hub_get_port_status(ci, slot_id, p).unwrap_or(last);
        if !done || st & HUB_PORT_ENABLE == 0 {
            kprintln!(
                "[usb] hub slot {} port {}: reset failed (status {:#06x} change {:#06x})",
                slot_id,
                p,
                st,
                last.1
            );
            continue;
        }
        let child_speed = if st & HUB_PORT_HIGH_SPEED != 0 {
            3
        } else if st & HUB_PORT_LOW_SPEED != 0 {
            2
        } else {
            1
        };
        let child = path.child(slot_id, p, parent_hs, multi_tt);
        kprintln!(
            "[usb] hub slot {} port {} connect ({}, route {:#x})",
            slot_id,
            p,
            speed_name(child_speed),
            child.route
        );
        match enumerate_device(ci, child, child_speed) {
            Ok(out) => {
                devices += out.devices;
                hids.extend(out.hids);
                connected.push((p, st, out.slot));
            }
            Err(e) => {
                kprintln!(
                    "[usb] hub slot {} port {} enumerate failed: {}",
                    slot_id,
                    p,
                    e
                );
                connected.push((p, st, 0));
            }
        }
    }
    let mut guard = CONTROLLERS.lock();
    if let Some(c) = guard.get_mut(ci) {
        c.hubs.push(HubDiag {
            slot_id,
            ports: nports,
            connected,
        });
    }
    Ok(EnumOutcome {
        slot: slot_id,
        devices,
        hids,
    })
}

/// Remember a HID interface/endpoint that was not configured so `dump_input`
/// can print it (with its raw report descriptor) on the boot screen.
fn record_skipped(ci: usize, info: &HidInterface, desc: &[u8], reason: String) {
    let mut guard = CONTROLLERS.lock();
    if let Some(c) = guard.get_mut(ci) {
        c.skipped_hid.push(SkippedHid {
            ctrl: ci,
            slot_id: info.slot_id,
            interface: info.interface,
            ep_addr: info.ep_addr,
            mps: info.mps,
            interval: info.interval,
            report_len: info.report_len,
            desc: desc.to_vec(),
            reason,
        });
    }
}

/// Consume pending events from the event ring (thread context, IF=1): HID
/// interrupt-IN reports are decoded and pushed into the unified input ring,
/// and any endpoint marked by a failed transfer is reset and re-armed. The
/// ISR only acknowledges the controller and sets a flag; all ring work
/// happens here. Returns the number of event TRBs processed.
pub fn poll() -> usize {
    let _ = EVENT_PENDING.swap(false, Ordering::AcqRel);
    let mut processed = 0usize;
    let mut broken: Vec<(usize, u8, u8)> = Vec::new();
    let count = CONTROLLERS.lock().len();
    for ci in 0..count {
        let mut guard = CONTROLLERS.lock();
        if let Some(c) = guard.get_mut(ci) {
            processed += c.poll_events();
            for ep in c.endpoints.iter_mut() {
                if ep.needs_reset {
                    ep.needs_reset = false;
                    broken.push((ep.ctrl, ep.slot_id, ep.ep_dci));
                }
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

/// Development self-test for the stage 5d protocol helpers (pure, no
/// hardware): endpoint interval exponents and the control setup packets.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    // High speed bInterval 7 -> 2^6 = 64 microframes (8 ms); full speed
    // bInterval 10 -> 80 microframes rounded down to 2^6; low speed 1 -> 8.
    let cases: [(u32, u8, u8); 6] = [
        (3, 7, 6),
        (4, 7, 6),
        (5, 7, 6),
        (1, 10, 6),
        (1, 1, 3),
        (2, 10, 6),
    ];
    for &(speed, b_interval, want) in cases.iter() {
        if interval_exponent(speed, b_interval) != want {
            return Err(Error::internal("xhci selftest: endpoint interval exponent mismatch"));
        }
    }
    if set_configuration_setup(1) != [0x00, 0x09, 0x01, 0, 0, 0, 0, 0] {
        return Err(Error::internal("xhci selftest: SET_CONFIGURATION setup packet mismatch"));
    }
    if hid_class_setup(HID_REQ_SET_IDLE, 0) != [0x21, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00] {
        return Err(Error::internal("xhci selftest: HID SET_IDLE setup packet mismatch"));
    }
    if hid_class_setup(HID_REQ_SET_PROTOCOL, 2) != [0x21, 0x0B, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00] {
        return Err(Error::internal("xhci selftest: HID SET_PROTOCOL setup packet mismatch"));
    }
    if hid_class_setup_value(HID_REQ_SET_PROTOCOL, 1, 2)
        != [0x21, 0x0B, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00]
    {
        return Err(Error::internal(
            "xhci selftest: HID SET_PROTOCOL(report) setup packet mismatch",
        ));
    }
    // Slot Context packing: root-port device, full-speed device behind a
    // multi-TT high-speed hub, and a hub slot (Hub bit + Number of Ports).
    let root = DevPath::root(3);
    let d = slot_dwords(&root, 3, false, 0, 1);
    if d[0] != (3 << 20) | (1 << 27) || d[1] != 3 << 16 || d[2] != 0 {
        return Err(Error::internal("xhci selftest: root slot context mismatch"));
    }
    let hub_path = DevPath::root(1);
    let child = hub_path.child(2, 1, true, true);
    if child.route != 1
        || child.root_port != 1
        || child.level != 2
        || child.hub_slot != 2
        || child.hub_port != 1
    {
        return Err(Error::internal("xhci selftest: hub route path mismatch"));
    }
    let d = slot_dwords(&child, 1, false, 0, 3);
    if d[0] != (1 | (1 << 20) | (1 << 25) | (3 << 27))
        || d[1] != (1 << 16)
        || d[2] != (2 | (1 << 8))
    {
        return Err(Error::internal("xhci selftest: TT slot context mismatch"));
    }
    // Child of a full-speed hub: route nibble still set, no TT fields.
    let fs_child = DevPath::root(1).child(2, 1, false, false);
    let d = slot_dwords(&fs_child, 1, false, 0, 3);
    if d[0] != (1 | (1 << 20) | (3 << 27)) || d[2] != 0 {
        return Err(Error::internal("xhci selftest: full-speed hub child slot context mismatch"));
    }
    let d = slot_dwords(&hub_path, 3, true, 4, 1);
    if d[0] != ((3 << 20) | (1 << 26) | (1 << 27)) || d[1] != ((1 << 16) | (4 << 24)) || d[2] != 0
    {
        return Err(Error::internal("xhci selftest: hub slot context mismatch"));
    }
    let grandchild = child.child(3, 2, true, true);
    if grandchild.route != 0x21 || grandchild.level != 3 {
        return Err(Error::internal("xhci selftest: nested hub route mismatch"));
    }
    // Hub class request setup packets.
    if hub_port_status_setup(3) != [0xA3, 0x00, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00] {
        return Err(Error::internal("xhci selftest: hub GetPortStatus setup mismatch"));
    }
    if hub_port_feature_setup(true, 2, HUB_FEAT_RESET)
        != [0x23, 0x03, 0x04, 0x00, 0x02, 0x00, 0x00, 0x00]
    {
        return Err(Error::internal("xhci selftest: hub SetPortFeature setup mismatch"));
    }
    if hub_port_feature_setup(false, 1, HUB_FEAT_C_RESET)
        != [0x23, 0x01, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00]
    {
        return Err(Error::internal("xhci selftest: hub ClearPortFeature setup mismatch"));
    }
    kprintln!(
        "[xhci] selftest ok (interval exponents, slot/route/TT packing, hub class packets, SET_CONFIGURATION / HID SET_IDLE / SET_PROTOCOL packets)"
    );
    crate::report!("xhci.selftest", "ok");
    crate::report!("xhci.ep_selftest", "ok");
    Ok(())
}

/// Aggregate endpoint readiness across controllers for the boot-screen input
/// summary: (configured endpoints, any keyboard, any mouse/pointer).
pub(crate) fn ready_summary() -> (usize, bool, bool) {
    let guard = CONTROLLERS.lock();
    let mut configured = 0usize;
    let mut kbd = false;
    let mut mouse = false;
    for c in guard.iter() {
        configured += c.endpoints.len();
        kbd |= c.endpoints.iter().any(|e| e.has_keyboard());
        mouse |= c.endpoints.iter().any(|e| e.has_mouse());
    }
    (configured, kbd, mouse)
}

/// One endpoint's diagnostic snapshot (collected under the controller lock,
/// printed after it is released).
struct EpDiag {
    ctrl: usize,
    slot_id: u8,
    interface: u8,
    ep_addr: u8,
    ep_dci: u8,
    mps: u16,
    interval: u8,
    trb_len: usize,
    kbd: bool,
    mouse: bool,
    kind: &'static str,
    map: Option<(usize, bool, usize, bool, bool)>,
    layouts: Vec<String>,
    desc: Vec<u8>,
    desc_declared: u16,
    reports: u32,
    ptr_reports: u32,
    id_counts: [u32; 16],
    errors: u32,
}

struct DevDiag {
    ctrl: usize,
    slot_id: u8,
    vendor: u16,
    product: u16,
    class: u8,
    subclass: u8,
    protocol: u8,
    name: String,
    /// Parent hub slot/port (0:0 = directly on a root port).
    hub_slot: u8,
    hub_port: u8,
    cfg: String,
}

struct SkipDiag {
    ctrl: usize,
    slot_id: u8,
    interface: u8,
    ep_addr: u8,
    mps: u16,
    interval: u8,
    report_len: u16,
    desc: Vec<u8>,
    reason: String,
}

fn layout_text(l: HidReportLayout) -> String {
    let mut s = String::new();
    match l {
        HidReportLayout::Pointer(p) => {
            let kind = if p.absolute { "abs" } else { "rel" };
            let _ = write!(
                s,
                "ptr id {} body {}b ({} B total) btn@{}x{} X {}b@{} [{}..{}] {} Y {}b@{} [{}..{}] {}",
                p.report_id,
                p.report_bits,
                p.report_len() + if p.report_id != 0 { 1 } else { 0 },
                p.buttons_bit,
                p.buttons_count,
                p.x_bits,
                p.x_bit,
                p.x_min,
                p.x_max,
                kind,
                p.y_bits,
                p.y_bit,
                p.y_min,
                p.y_max,
                kind,
            );
        }
        HidReportLayout::Keyboard(k) => {
            let _ = write!(
                s,
                "kbd id {} body {}b ({} B total) keys@{}x{}x{}b",
                k.report_id,
                k.report_bits,
                k.report_len() + if k.report_id != 0 { 1 } else { 0 },
                k.keys_bit,
                k.keys_count,
                k.keys_bits
            );
        }
    }
    s
}

fn hex_text(bytes: &[u8], out: &mut [u8]) -> usize {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut pos = 0usize;
    for &b in bytes {
        if pos + 3 > out.len() {
            break;
        }
        out[pos] = DIGITS[(b >> 4) as usize];
        out[pos + 1] = DIGITS[(b & 0x0F) as usize];
        out[pos + 2] = b' ';
        pos += 3;
    }
    pos
}

/// Compact interface/endpoint listing of a raw configuration descriptor:
/// `| if 0(03:01:01) ep0x81(i1,mps 8) | if 1(ff:00:00) ...`.
fn cfg_summary(cfg: &[u8]) -> String {
    let mut s = String::new();
    let mut off = 0usize;
    while off + 2 <= cfg.len() {
        let blen = cfg[off] as usize;
        let btype = cfg[off + 1];
        if blen < 2 || off + blen > cfg.len() {
            break;
        }
        match btype {
            DESC_INTERFACE if blen >= 9 => {
                let _ = write!(
                    s,
                    " | if {}({:02x}:{:02x}:{:02x})",
                    cfg[off + 2],
                    cfg[off + 5],
                    cfg[off + 6],
                    cfg[off + 7]
                );
            }
            DESC_ENDPOINT if blen >= 7 => {
                let addr = cfg[off + 2];
                let attr = cfg[off + 3];
                let mps = (cfg[off + 4] as u16) | ((cfg[off + 5] as u16) << 8);
                let _ = write!(
                    s,
                    " ep{:#04x}({}{},mps {})",
                    addr,
                    if addr & 0x80 != 0 { "i" } else { "o" },
                    attr & 0x03,
                    mps & 0x07FF
                );
            }
            _ => {}
        }
        off += blen;
    }
    s
}

/// Boot-screen HID endpoint summary: device list with every interface /
/// endpoint from the configuration descriptor, one `[input] usb ...` line per
/// configured endpoint, the decoded report-map layouts and the raw report
/// descriptor hex. Printed near the end of boot so it stays visible instead
/// of scrolling away with the enumeration logs.
pub(crate) fn dump_input() {
    let mut devs: Vec<DevDiag> = Vec::new();
    let mut list: Vec<EpDiag> = Vec::new();
    let mut skips: Vec<SkipDiag> = Vec::new();
    let mut hubs: Vec<(usize, u8, u8, Vec<(u8, u16, u8)>)> = Vec::new();
    let mut xhci_ports: Vec<(usize, usize, Vec<String>)> = Vec::new();
    {
        let guard = CONTROLLERS.lock();
        for (ci, c) in guard.iter().enumerate() {
            // Live root-port state of this controller: shows a connected port
            // that never produced a device (e.g. a device behind a hub or a
            // port whose reset failed).
            let mut ports: Vec<String> = Vec::new();
            for p in 0..c.max_ports {
                let sc = read32(c.op, OP_PORTSC + (p as u64) * 0x10);
                let mut s = String::new();
                if sc & PORTSC_CCS != 0 {
                    let _ = write!(
                        s,
                        "p{}=C{}{}/s{}/l{}",
                        p + 1,
                        if sc & PORTSC_PED != 0 { 'E' } else { '-' },
                        if sc & PORTSC_PP != 0 { 'P' } else { '-' },
                        (sc >> PORTSC_SPEED_SHIFT) & 0xF,
                        (sc >> PORTSC_PLS_SHIFT) & 0xF
                    );
                } else {
                    let _ = write!(s, "p{}=---", p + 1);
                }
                ports.push(s);
            }
            xhci_ports.push((ci, c.max_ports, ports));
            for h in c.hubs.iter() {
                hubs.push((ci, h.slot_id, h.ports, h.connected.clone()));
            }
            for d in c.devices.iter() {
                devs.push(DevDiag {
                    ctrl: ci,
                    slot_id: d.slot_id,
                    vendor: d.vendor,
                    product: d.product,
                    class: d.dev_class,
                    subclass: d.dev_subclass,
                    protocol: d.dev_protocol,
                    name: d.product_name.clone(),
                    hub_slot: d.path.hub_slot,
                    hub_port: d.path.hub_port,
                    cfg: cfg_summary(&d.cfg_desc),
                });
            }
            for sk in c.skipped_hid.iter() {
                skips.push(SkipDiag {
                    ctrl: sk.ctrl,
                    slot_id: sk.slot_id,
                    interface: sk.interface,
                    ep_addr: sk.ep_addr,
                    mps: sk.mps,
                    interval: sk.interval,
                    report_len: sk.report_len,
                    desc: sk.desc.clone(),
                    reason: sk.reason.clone(),
                });
            }
            for ep in c.endpoints.iter() {
                let (kind, map, layouts) = match &ep.decoder {
                    HidDecoder::Keyboard(_) => ("boot-kbd", None, Vec::new()),
                    HidDecoder::BootMouse(_) => ("boot-mouse", None, Vec::new()),
                    HidDecoder::Map(m) => {
                        let mut ls = Vec::new();
                        for i in 0..m.map_len() {
                            if let Some(l) = m.map_get(i) {
                                ls.push(layout_text(l));
                            }
                        }
                        ("map", Some(m.summary()), ls)
                    }
                };
                list.push(EpDiag {
                    ctrl: ci,
                    slot_id: ep.slot_id,
                    interface: ep.interface,
                    ep_addr: ep.ep_addr,
                    ep_dci: ep.ep_dci,
                    mps: ep.mps,
                    interval: ep.interval,
                    trb_len: ep.trb_len(),
                    kbd: ep.kbd,
                    mouse: ep.mouse,
                    kind,
                    map,
                    layouts,
                    desc: ep.desc_buf[..ep.desc_len as usize].to_vec(),
                    desc_declared: ep.desc_declared,
                    reports: ep.report_count,
                    ptr_reports: ep.ptr_reports,
                    id_counts: ep.id_counts,
                    errors: ep.errors,
                });
            }
        }
    }
    for (ci, n, ports) in xhci_ports.iter() {
        let mut s = String::new();
        for p in ports.iter() {
            s.push(' ');
            s.push_str(p);
        }
        kprintln!("[input] xhci #{} ports {}:{}", ci, n, s);
    }
    for d in devs.iter() {
        let mut via = String::new();
        if d.hub_slot != 0 {
            let _ = write!(via, " via hub {}:{}", d.hub_slot, d.hub_port);
        }
        kprintln!(
            "[input] usb dev #{} slot {} {:04x}:{:04x} {:02x}:{:02x}:{:02x} \"{}\"{}{}",
            d.ctrl,
            d.slot_id,
            d.vendor,
            d.product,
            d.class,
            d.subclass,
            d.protocol,
            d.name,
            via,
            d.cfg
        );
    }
    for (ci, slot, ports, connected) in hubs.iter() {
        let mut s = String::new();
        for (p, st, child) in connected.iter() {
            let spd = if st & HUB_PORT_HIGH_SPEED != 0 {
                "high"
            } else if st & HUB_PORT_LOW_SPEED != 0 {
                "low"
            } else {
                "full"
            };
            let _ = write!(
                s,
                " p{} {}/{}->slot {}",
                p,
                if st & HUB_PORT_ENABLE != 0 { "en" } else { "dis" },
                spd,
                child
            );
        }
        if s.is_empty() {
            s.push_str(" none");
        }
        kprintln!(
            "[input] usb hub #{} slot {} {} port(s):{}",
            ci,
            slot,
            ports,
            s
        );
    }
    for e in list.iter() {
        match e.map {
            Some((nrep, ids, max_len, mk, mp)) => kprintln!(
                "[input] usb #{} slot {} iface {} ep {:#04x} dci {} mps {} int {} trb {} desc {}/{} B {} kbd {} mouse {} map {} report(s) ids {} max {} B kbd {} ptr {} reports {} ptr_reports {} errors {}",
                e.ctrl,
                e.slot_id,
                e.interface,
                e.ep_addr,
                e.ep_dci,
                e.mps,
                e.interval,
                e.trb_len,
                e.desc.len(),
                e.desc_declared,
                e.kind,
                u8::from(e.kbd),
                u8::from(e.mouse),
                nrep,
                u8::from(ids),
                max_len,
                u8::from(mk),
                u8::from(mp),
                e.reports,
                e.ptr_reports,
                e.errors
            ),
            None => kprintln!(
                "[input] usb #{} slot {} iface {} ep {:#04x} dci {} mps {} int {} trb {} desc {}/{} B {} kbd {} mouse {} reports {} ptr_reports {} errors {}",
                e.ctrl,
                e.slot_id,
                e.interface,
                e.ep_addr,
                e.ep_dci,
                e.mps,
                e.interval,
                e.trb_len,
                e.desc.len(),
                e.desc_declared,
                e.kind,
                u8::from(e.kbd),
                u8::from(e.mouse),
                e.reports,
                e.ptr_reports,
                e.errors
            ),
        }
        for (i, l) in e.layouts.iter().enumerate() {
            kprintln!("[input] usb map iface {} ep {:#04x} report {}: {}", e.interface, e.ep_addr, i, l);
        }
        let mut ids_text = String::new();
        for (id, count) in e.id_counts.iter().enumerate() {
            if *count != 0 {
                let _ = write!(ids_text, " {}:{}", id, count);
            }
        }
        if ids_text.is_empty() {
            ids_text.push_str(" none");
        }
        kprintln!(
            "[input] usb ids iface {} ep {:#04x} (id:reports):{}",
            e.interface,
            e.ep_addr,
            ids_text
        );
        let mut off = 0usize;
        while off < e.desc.len() {
            let n = (e.desc.len() - off).min(24);
            let mut hex = [b' '; 72];
            let pos = hex_text(&e.desc[off..off + n], &mut hex);
            let text = core::str::from_utf8(&hex[..pos]).unwrap_or("?");
            kprintln!(
                "[input] usb desc iface {} ep {:#04x} @{}: {}",
                e.interface,
                e.ep_addr,
                off,
                text
            );
            off += n;
        }
    }
    for sk in skips.iter() {
        kprintln!(
            "[input] usb skip #{} slot {} iface {} ep {:#04x} mps {} int {} desc {}/{} B: {}",
            sk.ctrl,
            sk.slot_id,
            sk.interface,
            sk.ep_addr,
            sk.mps,
            sk.interval,
            sk.desc.len(),
            sk.report_len,
            sk.reason
        );
        let mut off = 0usize;
        while off < sk.desc.len() {
            let n = (sk.desc.len() - off).min(24);
            let mut hex = [b' '; 72];
            let pos = hex_text(&sk.desc[off..off + n], &mut hex);
            let text = core::str::from_utf8(&hex[..pos]).unwrap_or("?");
            kprintln!(
                "[input] usb skip desc iface {} ep {:#04x} @{}: {}",
                sk.interface,
                sk.ep_addr,
                off,
                text
            );
            off += n;
        }
    }
}

/// Print any raw HID reports sampled since the last call (first reports per
/// endpoint, pointer-collection reports preferred). Lets the boot console
/// (also in the demo, via F1) show what a mouse endpoint actually sends.
/// Cheap when nothing new arrived: one atomic swap, no controller lock.
pub(crate) fn dump_new_samples() {
    if !SAMPLE_PENDING.swap(false, Ordering::Relaxed) {
        return;
    }
    let mut rows: Vec<(u8, u8, usize, u8, u8, u8, [u8; 16], u32, u32)> = Vec::new();
    {
        let mut guard = CONTROLLERS.lock();
        for c in guard.iter_mut() {
            for ep in c.endpoints.iter_mut() {
                while ep.sample_printed < ep.sample_n {
                    let i = ep.sample_printed as usize;
                    rows.push((
                        ep.slot_id,
                        ep.ep_dci,
                        i + 1,
                        ep.sample_n,
                        ep.sample_len[i],
                        ep.sample_actual[i],
                        ep.samples[i],
                        ep.report_count,
                        ep.ptr_reports,
                    ));
                    ep.sample_printed += 1;
                }
            }
        }
    }
    for (slot_id, ep_dci, nth, total, len, actual, bytes, reports, ptr_reports) in rows {
        let mut hex = [b' '; 48];
        let pos = hex_text(&bytes[..len as usize], &mut hex);
        let text = core::str::from_utf8(&hex[..pos]).unwrap_or("?");
        kprintln!(
            "[usb] ep slot {} dci {} sample #{}/{} (actual {} B, shown {} B, reports {}, ptr {}) : {}",
            slot_id,
            ep_dci,
            nth,
            total,
            actual,
            len,
            reports,
            ptr_reports,
            text
        );
    }
}
