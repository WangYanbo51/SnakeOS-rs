//! xHCI register offsets, bit masks, TRB types and USB/HID descriptor
//! constants shared by the driver submodules.

// Capability registers (BAR0 offsets).
pub(super) const CAP_CAPLENGTH: u64 = 0x00;
pub(super) const CAP_HCSPARAMS1: u64 = 0x04;
pub(super) const CAP_HCSPARAMS2: u64 = 0x08;
pub(super) const CAP_HCCPARAMS1: u64 = 0x10;
pub(super) const CAP_DBOFF: u64 = 0x14;
pub(super) const CAP_RTSOFF: u64 = 0x18;

// Extended capabilities (xHCI spec 7): dword-offset chain starting at
// HCCPARAMS1.xECP << 2 from the BAR0 base. The Legacy Support capability's
// first dword doubles as USBLEGSUP (BIOS/OS ownership semaphores), the
// second dword is the legacy control/status register (SMI enables/events).
pub(super) const EXT_CAP_LEGACY: u32 = 1;
pub(super) const EXT_CAP_ID_MASK: u32 = 0xFF;
pub(super) const EXT_CAP_NEXT_SHIFT: u32 = 8;
pub(super) const LEGACY_BIOS_OWNED: u32 = 1 << 16;
pub(super) const LEGACY_OS_OWNED: u32 = 1 << 24;
pub(super) const LEGACY_DISABLE_SMI: u32 = (0x7 << 1) | (0xFF << 5) | (0x7 << 17);
pub(super) const LEGACY_SMI_EVENTS: u32 = 0x7 << 29;

// Operational registers (relative to BAR0 + CAPLENGTH).
pub(super) const OP_USBCMD: u64 = 0x00;
pub(super) const OP_USBSTS: u64 = 0x04;
pub(super) const OP_CRCR: u64 = 0x18;
pub(super) const OP_DCBAAP: u64 = 0x30;
pub(super) const OP_CONFIG: u64 = 0x38;
pub(super) const OP_PORTSC: u64 = 0x400;

// PORTSC bits (xHCI spec 5.4.8, one 32-bit register per port, 0x10 apart).
pub(super) const PORTSC_CCS: u32 = 1 << 0; // current connect status (RO)
pub(super) const PORTSC_PED: u32 = 1 << 1; // port enabled/disabled

// Bit 3 is OCA (over-current active, RO); PR is bit 4 (RW1S, self-clears
// when the reset completes).
pub(super) const PORTSC_PR: u32 = 1 << 4;
pub(super) const PORTSC_PLS_SHIFT: u32 = 5; // port link state (4 bits)
pub(super) const PORTSC_PP: u32 = 1 << 9; // port power (RW1S)
pub(super) const PORTSC_SPEED_SHIFT: u32 = 10; // port speed (4 bits, ROS)
pub(super) const PORTSC_CSC: u32 = 1 << 17; // connect status change (RW1C)
pub(super) const PORTSC_PEC: u32 = 1 << 18; // port enabled/disabled change (RW1C)
pub(super) const PORTSC_WRC: u32 = 1 << 19; // warm port reset change (RW1C)
pub(super) const PORTSC_OCC: u32 = 1 << 20; // over-current change (RW1C)
pub(super) const PORTSC_PRC: u32 = 1 << 21; // port reset change (RW1C)
pub(super) const PORTSC_PLC: u32 = 1 << 22; // port link state change (RW1C)
pub(super) const PORTSC_CEC: u32 = 1 << 23; // port config error change (RW1C)
pub(super) const PORTSC_CHANGE_BITS: u32 =
    PORTSC_CSC | PORTSC_PEC | PORTSC_WRC | PORTSC_OCC | PORTSC_PRC | PORTSC_PLC | PORTSC_CEC;

pub(super) const CMD_RS: u32 = 1 << 0;
pub(super) const CMD_HCRST: u32 = 1 << 1;
pub(super) const CMD_INTE: u32 = 1 << 2;

pub(super) const STS_HCH: u32 = 1 << 0;
pub(super) const STS_EINT: u32 = 1 << 3;
pub(super) const STS_CNR: u32 = 1 << 11;

// Runtime registers: interrupter 0 starts at RTSOFF + 0x20.
pub(super) const RT_IR0: u64 = 0x20;
pub(super) const IR_IMAN: u64 = 0x00;
pub(super) const IR_IMOD: u64 = 0x04;
pub(super) const IR_ERSTSZ: u64 = 0x08;
pub(super) const IR_ERSTBA: u64 = 0x10;
pub(super) const IR_ERDP: u64 = 0x18;

/// Bytes covered by interrupter 0 (IMAN..ERDP).
pub(super) const RT_IR0_SPAN: u64 = 0x20;

// IMAN: spec has IE = bit 0, IP (RW1C) = bit 1; QEMU swaps the two bits.
// Always write both bits: "IE=1, clear IP" under either layout.
pub(super) const IMAN_IE: u32 = 1 << 0;
pub(super) const IMAN_IP: u32 = 1 << 1;
pub(super) const IMAN_ENABLE_CLEAR: u32 = IMAN_IE | IMAN_IP;

// TRB control field: bits 15:10 = TRB type, bit 0 = cycle, bit 1 = TC (Link).
pub(super) const TRB_TYPE_SHIFT: u32 = 10;
pub(super) const TRB_NORMAL: u32 = 1;
pub(super) const TRB_LINK: u32 = 6;
pub(super) const TRB_NOOP_CMD: u32 = 23;
pub(super) const TRB_CMD_COMPLETION: u32 = 33;
pub(super) const TRB_TRANSFER: u32 = 32;
pub(super) const TRB_PORT_STATUS: u32 = 34;
pub(super) const LINK_TC: u32 = 1 << 1;

// Command TRB types (xHCI spec table 6-91).
pub(super) const TRB_ENABLE_SLOT: u32 = 9;
pub(super) const TRB_ADDRESS_DEVICE: u32 = 11;
pub(super) const TRB_CONFIGURE_ENDPOINT: u32 = 12;
pub(super) const TRB_EVAL_CONTEXT: u32 = 13;
pub(super) const TRB_RESET_ENDPOINT: u32 = 14;
pub(super) const TRB_STOP_ENDPOINT: u32 = 15;
pub(super) const TRB_SET_TR_DEQUEUE: u32 = 16;

// Transfer TRB types and flags.
pub(super) const TRB_SETUP: u32 = 2;
pub(super) const TRB_DATA: u32 = 3;
pub(super) const TRB_STATUS: u32 = 4;
pub(super) const TRB_IOC: u32 = 1 << 5;
pub(super) const TRB_IDT: u32 = 1 << 6;
pub(super) const TRB_DIR_IN: u32 = 1 << 16;

// Setup Stage TRB transfer type (bits 17:16): 0 = no data stage, 3 = IN data.
pub(super) const TRT_IN_DATA: u32 = 3 << 16;

// Completion codes (xHCI spec 6.4.2.1).
pub(super) const COMPLETION_SUCCESS: u32 = 1;
pub(super) const COMPLETION_SHORT_PACKET: u32 = 13;
pub(super) const COMPLETION_CONTEXT_STATE: u32 = 19;

// Endpoint Context types and default control endpoint (EP0, DCI 1).
pub(super) const EP_TYPE_CONTROL: u32 = 4;
pub(super) const EP_TYPE_INTERRUPT_IN: u32 = 7;
pub(super) const EP0_DCI: u8 = 1;
pub(super) const CTX_SLOT: usize = 0;
pub(super) const CTX_EP0: usize = 1;

// Hub class (USB 2.0 chapter 11): device class, hub descriptor type, class
// requests and the port status/feature bits used to bring up devices behind
// a hub (the firmware's hub driver normally does this; the kernel has to do
// it itself once it owns the controller).
pub(super) const HUB_CLASS: u8 = 0x09;
pub(super) const DESC_HUB: u8 = 0x29;
pub(super) const HUB_REQ_GET_STATUS: u8 = 0x00;
pub(super) const HUB_REQ_CLEAR_FEATURE: u8 = 0x01;
pub(super) const HUB_REQ_SET_FEATURE: u8 = 0x03;
pub(super) const HUB_REQ_GET_DESCRIPTOR: u8 = 0x06;
pub(super) const HUB_FEAT_RESET: u16 = 4;
pub(super) const HUB_FEAT_POWER: u16 = 8;
pub(super) const HUB_FEAT_C_CONNECTION: u16 = 16;
pub(super) const HUB_FEAT_C_RESET: u16 = 20;
pub(super) const HUB_PORT_CONNECTION: u16 = 1 << 0;
pub(super) const HUB_PORT_ENABLE: u16 = 1 << 1;
pub(super) const HUB_PORT_LOW_SPEED: u16 = 1 << 9;
pub(super) const HUB_PORT_HIGH_SPEED: u16 = 1 << 10;
pub(super) const HUB_C_RESET: u16 = 1 << 4;

/// Deepest hub chain we follow (route string has 4 bits per tier, 5 tiers).
pub(super) const MAX_HUB_DEPTH: u8 = 3;

/// TRBs armed per HID interrupt-IN endpoint; each one has its own report slot
/// in the endpoint's report buffer (16 x 64 bytes = 1 KiB, one DMA page).
pub(super) const HID_EP_TRBS: usize = 16;

/// Largest HID input report (including a report ID byte) we buffer. Boot
/// reports are 3-8 bytes; composite keyboard+mouse interfaces send 9+ byte
/// reports prefixed with their report ID.
pub(super) const HID_REPORT_SLOT: usize = 64;

// Standard / HID class control requests used by stage 5d.
pub(super) const USB_REQ_SET_CONFIGURATION: u8 = 0x09;
pub(super) const HID_REQ_SET_IDLE: u8 = 0x0A;
pub(super) const HID_REQ_SET_PROTOCOL: u8 = 0x0B;

/// TRBs per ring (16 bytes each -> one 4 KiB page).
pub(super) const RING_TRBS: usize = 256;

/// Usable command slots: the last TRB of the command ring is the Link TRB.
pub(super) const CMD_SLOTS: usize = RING_TRBS - 1;
pub(super) const ERST_ENTRIES: u16 = 1;

// USB descriptor types.
pub(super) const DESC_DEVICE: u8 = 0x01;
pub(super) const DESC_CONFIG: u8 = 0x02;
pub(super) const DESC_INTERFACE: u8 = 0x04;
pub(super) const DESC_ENDPOINT: u8 = 0x05;
pub(super) const DESC_HID: u8 = 0x21;
pub(super) const DESC_REPORT: u8 = 0x22;
pub(super) const HID_CLASS: u8 = 0x03;
pub(super) const HID_SUBCLASS_BOOT: u8 = 0x01;
pub(super) const HID_PROTOCOL_KEYBOARD: u8 = 0x01;
pub(super) const HID_PROTOCOL_MOUSE: u8 = 0x02;

/// Largest configuration descriptor we read over EP0 (one page scratch is
/// bigger; 512 bytes covers every HID boot device seen so far).
pub(super) const CONFIG_BUF_MAX: usize = 512;
pub(super) const REPORT_DESC_MAX: usize = 512;
