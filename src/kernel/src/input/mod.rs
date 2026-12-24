//! Input subsystem: unified input events (stage 5a) with the USB HID boot
//! report decoders (stage 5d).
//!
//! Every input backend (the PS/2 8042 and the USB HID interrupt-IN endpoints)
//! decodes raw hardware reports into `InputEvent`s and pushes them into one
//! 64-slot ring (capacity 63; one empty slot tells full from empty). The main
//! loop drains the ring with `pop()`, which disables interrupts around the
//! read so it cannot race the producer.
//!
//! Events carry absolute semantics: a key press *and* a key release, each
//! tagged with the backend it came from (`Source::Ps2` / `Source::Usb`), plus
//! relative mouse deltas with the button bitmask. Backends only decode and
//! enqueue (no allocation, no printing, no waiting); policy and UI live in the
//! main loop.
//!
//! PS/2 specifics: IRQ1 runs inside the interrupt gate (IF=0). `on_irq` reads
//! the status/data ports, feeds the byte to the set-1 decoder and pushes a
//! `KeyEvent` for make (bit7=0) and break (bit7=1) codes, including the
//! `0xE0`-prefixed cursor keys. The old bounded polling path and the
//! press-only queue are gone.
//!
//! USB HID specifics: the xHCI driver owns the interrupt-IN transfers and
//! hands each completed report to a decoder from `poll()` (thread context,
//! IF=1). Boot keyboard/mouse interfaces use `HidKeyboardDecoder` /
//! `HidMouseDecoder`; generic and composite interfaces use `HidReportMap` +
//! `HidMapDecoder`, which locates keyboard key arrays and pointer X/Y/button
//! fields from the HID report descriptor and dispatches reports by report ID
//! (so one endpoint can carry a keyboard collection and a mouse collection).
//! The keyboard decoder diffs the key codes against the previous report
//! (make/break, no key repeat while held); the mouse decoder turns buttons +
//! signed dx/dy into a `MouseEvent` and drops no-op reports. All decoders are
//! pure state machines so the self-test can feed synthetic reports through
//! them. `push_event()` is safe from either an interrupt gate or a thread
//! context: the producer disables interrupts around the ring update.
//!
//! `init(ps2: bool)` flushes stale bytes from the output buffer and makes sure
//! the controller has port-1 interrupts enabled and translation to set-1
//! scancodes switched on. Every controller wait is bounded, so a missing or
//! wedged 8042 (e.g. modern UEFI-only machines) cannot hang boot. With
//! `ps2 == false` (`BootConfig::ps2_mode == none`) the 8042 is left untouched,
//! the PS/2 IRQ lines stay masked/unrouted and the handlers ignore traffic, so
//! only USB HID feeds the ring.

//! Layout: `hid` holds the USB HID boot/generic report decoders and the
//! report-map parser, `ps2` holds the 8042 driver, PS/2 decoders and
//! IRQ/poll paths, `ring` owns the shared event ring and the `push_event` /
//! `pop` entry points, and `selftest` exercises all three.

mod hid;
mod ps2;
mod ring;
#[cfg(feature = "selftest")]
mod selftest;

pub use hid::*;
pub use ring::{leds, pop, push_event};

pub use ps2::{init, on_irq, on_mouse_irq, poll_ps2};
#[cfg(feature = "selftest")]
pub(crate) use ps2::{
    ps2_cmd_debug, ps2_first_byte, ps2_irq_hits, ps2_poll_first, ps2_poll_hits, ps2_port_status,
    ps2_status,
};
#[cfg(feature = "selftest")]
pub use selftest::selftest;

/// Logical key codes: the complete USB HID keyboard/keypad usage page 0x07
/// (usages 0x04..=0x73 plus the eight modifier usages 0xE0..=0xE7) mapped
/// into one hardware-independent model. Both the PS/2 set-1 decoder and the
/// USB HID usage table map into this enum, so the console and future
/// user-mode programs get letters, digits, punctuation, modifiers, lock
/// keys, function keys, navigation cluster, keypad and modifier keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
// Complete HID usage-page key model: every decoded key is represented even
// when the demo only reacts to a subset.
#[allow(dead_code)]
#[repr(u8)]
pub enum Key {
    // Letters (HID 0x04..=0x1D).
    A = 0x04,

    B = 0x05,

    C = 0x06,

    D = 0x07,

    E = 0x08,

    F = 0x09,

    G = 0x0A,

    H = 0x0B,

    I = 0x0C,

    J = 0x0D,

    K = 0x0E,

    L = 0x0F,

    M = 0x10,

    N = 0x11,

    O = 0x12,

    P = 0x13,

    Q = 0x14,

    R = 0x15,

    S = 0x16,

    T = 0x17,

    U = 0x18,

    V = 0x19,

    W = 0x1A,

    X = 0x1B,

    Y = 0x1C,

    Z = 0x1D,

    // Top-row digits (HID 0x1E..=0x27: 1..9, 0).
    Digit0 = 0x27,

    Digit1 = 0x1E,

    Digit2 = 0x1F,

    Digit3 = 0x20,

    Digit4 = 0x21,

    Digit5 = 0x22,

    Digit6 = 0x23,

    Digit7 = 0x24,

    Digit8 = 0x25,

    Digit9 = 0x26,

    // Main-block punctuation and symbols (HID 0x2D..=0x38).
    Minus = 0x2D,

    Equal = 0x2E,

    LeftBracket = 0x2F,

    RightBracket = 0x30,

    Backslash = 0x31,

    NonUsHash = 0x32,

    Semicolon = 0x33,

    Apostrophe = 0x34,

    Grave = 0x35,

    Comma = 0x36,

    Period = 0x37,

    Slash = 0x38,

    // Editing / whitespace (HID 0x28..=0x2C).
    /// Enter/Return: starts the demo from the boot console.
    Enter = 0x28,

    Esc = 0x29,

    Backspace = 0x2A,

    Tab = 0x2B,

    Space = 0x2C,

    // Lock keys (HID 0x39, 0x47, 0x53): toggle the LED state in `LedState`.
    CapsLock = 0x39,

    NumLock = 0x53,

    ScrollLock = 0x47,

    // Function keys (HID 0x3A..=0x45, 0x68..=0x73).
    /// F1: toggles the boot console in the demo.
    F1 = 0x3A,

    F2 = 0x3B,

    F3 = 0x3C,

    F4 = 0x3D,

    F5 = 0x3E,

    F6 = 0x3F,

    F7 = 0x40,

    F8 = 0x41,

    F9 = 0x42,

    F10 = 0x43,

    F11 = 0x44,

    F12 = 0x45,

    F13 = 0x68,

    F14 = 0x69,

    F15 = 0x6A,

    F16 = 0x6B,

    F17 = 0x6C,

    F18 = 0x6D,

    F19 = 0x6E,

    F20 = 0x6F,

    F21 = 0x70,

    F22 = 0x71,

    F23 = 0x72,

    F24 = 0x73,

    // System keys (HID 0x46, 0x48, 0x65, 0x66).
    PrintScreen = 0x46,

    Pause = 0x48,

    Menu = 0x65,

    Power = 0x66,

    // Navigation cluster (HID 0x49..=0x52).
    Up = 0x52,

    Down = 0x51,

    Left = 0x50,

    Right = 0x4F,

    Insert = 0x49,

    Delete = 0x4C,

    Home = 0x4A,

    End = 0x4D,

    PageUp = 0x4B,

    PageDown = 0x4E,

    // Keypad (HID 0x54..=0x63, 0x67, 0x64).
    NumPadDivide = 0x54,

    NumPadMultiply = 0x55,

    NumPadMinus = 0x56,

    NumPadPlus = 0x57,

    NumPadEnter = 0x58,

    NumPadEqual = 0x67,

    NumPadDecimal = 0x63,

    NumPad0 = 0x62,

    NumPad1 = 0x59,

    NumPad2 = 0x5A,

    NumPad3 = 0x5B,

    NumPad4 = 0x5C,

    NumPad5 = 0x5D,

    NumPad6 = 0x5E,

    NumPad7 = 0x5F,

    NumPad8 = 0x60,

    NumPad9 = 0x61,

    IntlBackslash = 0x64,

    // Modifier keys (HID 0xE0..=0xE7).
    LeftCtrl = 0xE0,

    LeftShift = 0xE1,

    LeftAlt = 0xE2,

    LeftMeta = 0xE3,

    RightCtrl = 0xE4,

    RightShift = 0xE5,

    RightAlt = 0xE6,

    RightMeta = 0xE7,
}

/// HID keyboard/keypad usage (page 0x07) of `key`; equals its discriminant
/// and the matching `KEY_*` constant in `snake-user-abi` (checked by
/// `scripts/check_abi_docs.py`).
// Canonical bridge to the user ABI `EV_KEY.code` (`KEY_*`) values; consumed
// by the `/dev/input` syscall path in stage 7e.
#[allow(dead_code)]
pub const fn key_hid_usage(key: Key) -> u8 {
    key as u8
}

/// LED / lock state bits tracked by the input layer.
pub const LED_NUM_LOCK: u8 = 1 << 0;
pub const LED_CAPS_LOCK: u8 = 1 << 1;
pub const LED_SCROLL_LOCK: u8 = 1 << 2;

/// Keyboard LED / lock state (Caps Lock, Num Lock, Scroll Lock). The input
/// layer toggles these from lock-key presses (both PS/2 and USB HID) and
/// exposes the live state through `input::leds()`; the PS/2 driver mirrors it
/// onto the keyboard LEDs via the `0xED` set-LEDs command.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LedState(u8);

impl LedState {
    pub const fn new() -> Self {
        Self(0)
    }

    #[cfg(feature = "selftest")]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & (LED_NUM_LOCK | LED_CAPS_LOCK | LED_SCROLL_LOCK))
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn caps_lock(self) -> bool {
        self.0 & LED_CAPS_LOCK != 0
    }

    pub const fn num_lock(self) -> bool {
        self.0 & LED_NUM_LOCK != 0
    }

    pub const fn scroll_lock(self) -> bool {
        self.0 & LED_SCROLL_LOCK != 0
    }

    /// Toggle the lock state for a lock-key press. Returns the new state.
    pub fn apply_key(&mut self, key: Key, pressed: bool) -> Self {
        if pressed {
            match key {
                Key::CapsLock => self.0 ^= LED_CAPS_LOCK,
                Key::NumLock => self.0 ^= LED_NUM_LOCK,
                Key::ScrollLock => self.0 ^= LED_SCROLL_LOCK,
                _ => {}
            }
        }
        *self
    }
}

/// Which input backend produced an event.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Ps2,
    Usb,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Ps2 => "ps2",
            Source::Usb => "usb",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeyEvent {
    pub key: Key,
    pub pressed: bool,
    pub source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MouseEvent {
    pub dx: i16,
    pub dy: i16,
    /// Bit 0 = left, 1 = right, 2 = middle.
    pub buttons: u8,
    pub source: Source,
}

/// Absolute pointer position (HID absolute pointer / tablet, e.g. VMware's
/// virtual USB mouse). `x`/`y` are in the device's logical range
/// `0..=x_max` / `0..=y_max`; the UI maps that range onto the screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AbsPointerEvent {
    pub x: i32,
    pub y: i32,
    pub x_max: i32,
    pub y_max: i32,
    /// Bit 0 = left, 1 = right, 2 = middle.
    pub buttons: u8,
    pub source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
    PointerAbs(AbsPointerEvent),
}

/// USB HID boot keyboard report length (HID 1.11 appendix B.1).
pub const HID_KBD_REPORT_LEN: usize = 8;
/// Minimum USB HID boot mouse report length (buttons, dx, dy).
pub const HID_MOUSE_REPORT_LEN: usize = 3;
/// Most key events one keyboard report can produce: up to eight modifier
/// changes, six releases (keys that were held and vanished) and six presses
/// (new keys).
pub const HID_MAX_KEY_EVENTS: usize = 20;
