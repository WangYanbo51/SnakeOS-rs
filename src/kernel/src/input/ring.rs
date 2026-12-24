//! Shared input event ring, source arbitration and the producer/consumer
//! entry points.

use crate::arch::sync::IrqLock;

use snake_logic::ps2::{Ps2Decoder, Ps2MouseDecoder};

use super::{InputEvent, Key, KeyEvent, LedState, Source};

/// Ring slots; one slot stays empty to distinguish full from empty, so the
/// queue holds up to `QUEUE_LEN - 1` events.
const QUEUE_LEN: usize = 64;
#[cfg(feature = "selftest")]
pub(super) const QUEUE_CAPACITY: usize = QUEUE_LEN - 1;

pub(super) struct Ring {
    pub(super) slots: [Option<InputEvent>; QUEUE_LEN],
    pub(super) head: usize,
    pub(super) tail: usize,
    pub(super) ps2: Ps2Decoder,
    pub(super) ps2_mouse: Ps2MouseDecoder,
    /// Lock LED state (Caps/Num/Scroll) toggled by lock-key presses from any
    /// backend; mirrored onto the PS/2 keyboard by the driver.
    pub(super) leds: LedState,
    /// Backend that currently owns the pointer. Once a USB pointer reports,
    /// PS/2 mouse deltas are suppressed (`Source` arbitration at the
    /// convergence layer instead of a driver-visible global flag).
    pub(super) pointer_source: Option<Source>,
    /// Events dropped because the ring was full (newest dropped).
    pub(super) dropped: u32,
}

/// Input event ring + decoder state, guarded by the shared IRQ-safe cell
/// (`arch::sync::IrqLock`). Producers (IRQ1/IRQ12 gates or the thread
/// polling xHCI) and the consumer (`pop`) each acquire the cell once, which
/// disables interrupts for the update; helper functions take `&mut Ring` so
/// the cell is never acquired recursively.
pub(super) static RING: IrqLock<Ring> = IrqLock::new(Ring {
    slots: [None; QUEUE_LEN],
    head: 0,
    tail: 0,
    ps2: Ps2Decoder::new(),
    ps2_mouse: Ps2MouseDecoder::new(),
    leds: LedState::new(),
    pointer_source: None,
    dropped: 0,
});

/// Producer side: push one event. Never waits; drops the newest event when
/// the ring is full (`Ring::dropped` counts them). Safe to call from an
/// interrupt gate (IF=0) or a thread context (IF=1): interrupts are disabled
/// around the ring update so a thread-context producer (xHCI `poll()`) cannot
/// be preempted by IRQ1 halfway through a push.
pub fn push_event(ev: InputEvent) {
    let mut r = RING.lock();
    push_event_locked(&mut r, ev);
}

/// Push one event while the caller already holds the ring cell.
///
/// Source arbitration happens here: a USB pointer (`Mouse` or `PointerAbs`
/// with `Source::Usb`) claims the pointer, and subsequent PS/2 mouse deltas
/// are dropped before they enter the ring. Keyboard events are never
/// filtered.
pub(crate) fn push_event_locked(r: &mut Ring, ev: InputEvent) {
    if let InputEvent::Mouse(m) = ev {
        if m.source == Source::Ps2 && r.pointer_source == Some(Source::Usb) {
            return;
        }
        if m.source == Source::Usb {
            r.pointer_source = Some(Source::Usb);
        }
    } else if matches!(ev, InputEvent::PointerAbs(_)) {
        r.pointer_source = Some(Source::Usb);
    }
    // Track lock-key presses from every backend (PS/2 and USB HID) so
    // `input::leds()` reflects the live Caps/Num/Scroll state.
    if let InputEvent::Key(k) = ev {
        if k.pressed {
            r.leds.apply_key(k.key, true);
        }
    }
    // Only coalesce motion. Keep press/release edges even within one poll.
    if let InputEvent::PointerAbs(next) = ev {
        let last = (r.tail + QUEUE_LEN - 1) % QUEUE_LEN;
        if r.head != r.tail
            && matches!(r.slots[last], Some(InputEvent::PointerAbs(prev)) if prev.buttons == next.buttons && prev.source == next.source)
        {
            r.slots[last] = Some(ev);
            return;
        }
    }
    let next = (r.tail + 1) % QUEUE_LEN;
    if next == r.head {
        r.dropped = r.dropped.wrapping_add(1);
    } else {
        r.slots[r.tail] = Some(ev);
        r.tail = next;
    }
}

/// Push a decoded key event (PS/2 IRQ path, USB poll path, self-test).
pub(super) fn push_key_locked(r: &mut Ring, key: Key, pressed: bool, source: Source) {
    push_event_locked(
        r,
        InputEvent::Key(KeyEvent {
            key,
            pressed,
            source,
        }),
    );
}

/// Decode one PS/2 port-1 (keyboard) byte and enqueue the resulting key
/// event. Allocation-free and print-free (safe from an IRQ gate).
pub(crate) fn feed_ps2_keyboard(byte: u8) {
    let mut r = RING.lock();
    if let Some((key, pressed)) = r.ps2.feed(byte) {
        push_key_locked(&mut r, key, pressed, Source::Ps2);
    }
}

/// Decode one PS/2 aux (mouse) byte and enqueue the resulting mouse event
/// (subject to source arbitration in `push_event_locked`).
pub(crate) fn feed_ps2_mouse(byte: u8) {
    let mut r = RING.lock();
    if let Some(ev) = r.ps2_mouse.feed(byte) {
        push_event_locked(&mut r, InputEvent::Mouse(ev));
    }
}

/// Pop the oldest input event. Safe to call with interrupts enabled.
pub fn pop() -> Option<InputEvent> {
    let mut r = RING.lock();
    let head = r.head;
    if head == r.tail {
        None
    } else {
        let ev = r.slots[head].take();
        r.head = (head + 1) % QUEUE_LEN;
        ev
    }
}

/// Current keyboard lock LED state (Caps/Num/Scroll).
pub fn leds() -> LedState {
    RING.lock().leds
}

/// Backend that currently owns the pointer, if any (`Some(Source::Usb)` once
/// a USB pointer has reported; PS/2 deltas are suppressed from then on).
#[cfg(feature = "selftest")]
pub(super) fn pointer_source() -> Option<Source> {
    RING.lock().pointer_source
}

/// Clear queued events, decoder state, pointer ownership and the drop
/// counter.
pub(crate) fn reset_ring() {
    let mut r = RING.lock();
    r.slots = [None; QUEUE_LEN];
    r.head = 0;
    r.tail = 0;
    r.ps2 = Ps2Decoder::new();
    r.ps2_mouse = Ps2MouseDecoder::new();
    r.leds = LedState::new();
    r.pointer_source = None;
    r.dropped = 0;
}
