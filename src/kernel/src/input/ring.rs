//! Shared input event ring and the producer/consumer entry points.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::sync::IrqLock;

use super::ps2::{Ps2Decoder, Ps2MouseDecoder};
use super::{InputEvent, Key, KeyEvent, LedState, MouseEvent, Source};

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
    /// Events dropped because the ring was full (newest dropped).
    pub(super) dropped: u32,
}

/// Input event ring + PS/2 decoder state, guarded by the shared IRQ-safe
/// cell (`arch::sync::IrqLock`). Producers (IRQ1/IRQ12 gates or the thread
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
    dropped: 0,
});

/// True once a USB pointer (boot mouse, generic relative pointer or generic
/// absolute pointer such as VMware's virtual USB mouse) has produced an
/// event. From then on PS/2 mouse deltas are ignored so the two backends
/// cannot fight over the cursor when a hypervisor exposes both (VMware with
/// `mouse.vusb.enable = TRUE` keeps the PS/2 keyboard but feeds the mouse
/// through USB). PS/2 keyboard events are unaffected.
pub(super) static USB_POINTER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Producer side: push one event. Never waits; drops the newest event when
/// the ring is full (`Ring::dropped` counts them). Safe to call from an
/// interrupt gate (IF=0) or a thread context (IF=1): interrupts are disabled
/// around the ring update so a thread-context producer (xHCI `poll()`) cannot
/// be preempted by IRQ1 halfway through a push.
pub fn push_event(ev: InputEvent) {
    if matches!(
        ev,
        InputEvent::PointerAbs(_)
            | InputEvent::Mouse(MouseEvent {
                source: Source::Usb,
                ..
            })
    ) {
        USB_POINTER_ACTIVE.store(true, Ordering::Relaxed);
    }
    let mut r = RING.lock();
    push_event_locked(&mut r, ev);
}

/// Push one event while the caller already holds the ring cell.
pub(super) fn push_event_locked(r: &mut Ring, ev: InputEvent) {
    // Track lock-key presses from every backend (PS/2 and USB HID) so
    // `input::leds()` reflects the live Caps/Num/Scroll state.
    if let InputEvent::Key(k) = ev {
        if k.pressed {
            r.leds.apply_key(k.key, true);
        }
    }
    // Coalesce consecutive absolute pointer reports: only the newest position
    // matters, so overwrite the pending one instead of filling the ring while
    // the pointer moves at the device's polling rate.
    if matches!(ev, InputEvent::PointerAbs(_)) && r.head != r.tail {
        let last = (r.tail + QUEUE_LEN - 1) % QUEUE_LEN;
        if matches!(r.slots[last], Some(InputEvent::PointerAbs(_))) {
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

/// Clear queued events, decoder state and the drop counter.
pub(super) fn reset_ring() {
    let mut r = RING.lock();
    r.slots = [None; QUEUE_LEN];
    r.head = 0;
    r.tail = 0;
    r.ps2 = Ps2Decoder::new();
    r.ps2_mouse = Ps2MouseDecoder::new();
    r.leds = LedState::new();
    r.dropped = 0;
    USB_POINTER_ACTIVE.store(false, Ordering::Relaxed);
}
