//! Input subsystem: unified input events, bounded event ring and source
//! arbitration.
//!
//! Hardware drivers (`drivers::ps2` for the 8042, `drivers::xhci` for USB
//! HID) move raw bytes/reports to the pure decoders in `snake-logic`
//! (`snake_logic::ps2`, `snake_logic::hid`) and push decoded `InputEvent`s
//! here. The event model, `Key`, `LedState` and the decoders live in
//! `snake-logic` so host unit tests exercise them without QEMU; this module
//! re-exports them unchanged and owns the shared 64-slot ring.
//!
//! Every event is tagged with the backend it came from (`Source::Ps2` /
//! `Source::Usb`). Source arbitration lives here, not in the drivers: once a
//! USB pointer (boot mouse, generic relative or absolute pointer such as
//! VMware's virtual USB mouse) has produced an event, PS/2 mouse deltas are
//! suppressed so the two backends cannot fight over the cursor; PS/2
//! keyboard events are unaffected.
//!
//! Producers (IRQ1/IRQ12 gates or the thread-context xHCI poll) disable
//! interrupts around the ring update; `pop()` drains the ring from the main
//! loop. Backends only decode and enqueue (no allocation, no printing, no
//! waiting); policy and UI live in the main loop.
//!
//! PS/2 specifics: `drivers::ps2` owns the 8042 controller (port I/O,
//! bring-up, IRQ handlers, polling fallback, LED sync). With
//! `BootConfig::ps2_mode == none` the 8042 is left untouched and the PS/2
//! IRQ handlers stay inert, so only USB HID feeds the ring.
//!
//! USB HID specifics: the xHCI driver owns the interrupt-IN transfers and
//! hands each completed report to a decoder from `poll()` (thread context,
//! IF=1). Boot keyboard/mouse interfaces use `HidKeyboardDecoder` /
//! `HidMouseDecoder`; generic and composite interfaces use `HidReportMap` +
//! `HidMapDecoder`, which locates keyboard key arrays and pointer X/Y/button
//! fields from the HID report descriptor and dispatches reports by report ID.

mod pointer;
mod ring;
pub(crate) use pointer::UsbPointer;
#[cfg(feature = "selftest")]
mod selftest;

pub use snake_logic::hid::{
    HidKeyboardDecoder, HidMapDecoder, HidMouseDecoder, HidPointerLayout, HidReportLayout,
    HidReportMap,
};
pub use snake_logic::input::*;

pub(crate) use ring::{feed_ps2_keyboard, feed_ps2_mouse, reset_ring};
pub use ring::{leds, pop, push_event};
#[cfg(feature = "selftest")]
pub use selftest::selftest;
