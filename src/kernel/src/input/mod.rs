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
pub use ring::{pop, push_event};

pub use ps2::{init, on_irq, on_mouse_irq, poll_ps2};
#[cfg(feature = "selftest")]
pub(crate) use ps2::{
    ps2_cmd_debug, ps2_first_byte, ps2_irq_hits, ps2_poll_first, ps2_poll_hits, ps2_port_status,
    ps2_status,
};
#[cfg(feature = "selftest")]
pub use selftest::selftest;

/// Logical key codes. Covers the full PC keyboard core (letters, digits,
/// arrows, editing/navigation keys, function keys) so the console and future
/// user-mode programs are not limited to the demo's six keys. Both the PS/2
/// set-1 decoder and the USB HID usage table map into this single model.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum Key {
    A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    Up,
    Down,
    Left,
    Right,
    /// Enter/Return: starts the demo from the boot console.
    Enter,
    Esc,
    Backspace,
    Tab,
    Space,
    /// F1: toggles the boot console in the demo.
    F1,
    F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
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
/// Most key events one keyboard report can produce: six releases (keys that
/// were held and vanished) plus six presses (new keys).
pub const HID_MAX_KEY_EVENTS: usize = 12;

