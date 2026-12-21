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
//! hands each completed boot report to `HidKeyboardDecoder` /
//! `HidMouseDecoder` from `poll()` (thread context, IF=1). The keyboard
//! decoder diffs the six keycodes against the previous report (make/break,
//! no key repeat while held); the mouse decoder turns buttons + signed dx/dy
//! into a `MouseEvent` and drops no-op reports. Both are pure state machines
//! so the self-test can feed synthetic reports through them. `push_event()`
//! is safe from either an interrupt gate or a thread context: the producer
//! disables interrupts around the ring update.
//!
//! `init()` flushes stale bytes from the output buffer and makes sure the
//! controller has port-1 interrupts enabled and translation to set-1
//! scancodes switched on. Every controller wait is bounded, so a missing or
//! wedged 8042 (e.g. modern UEFI-only machines) cannot hang boot.

use core::cell::UnsafeCell;

use crate::cpu::{self, inb, outb};
use crate::kprintln;
use crate::error::{Error, Result};

const KB_DATA: u16 = 0x60;
const KB_STATUS: u16 = 0x64;
const KB_CMD: u16 = 0x64;
const ST_OBF: u8 = 0x01;
const ST_IBF: u8 = 0x02;
const ST_AUX: u8 = 0x20;

/// Ring slots; one slot stays empty to distinguish full from empty, so the
/// queue holds up to `QUEUE_LEN - 1` events.
const QUEUE_LEN: usize = 64;
const QUEUE_CAPACITY: usize = QUEUE_LEN - 1;
const WAIT_SPINS: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
}

/// USB HID boot keyboard report length (HID 1.11 appendix B.1).
pub const HID_KBD_REPORT_LEN: usize = 8;
/// Minimum USB HID boot mouse report length (buttons, dx, dy).
pub const HID_MOUSE_REPORT_LEN: usize = 3;
/// Most key events one keyboard report can produce: six releases (keys that
/// were held and vanished) plus six presses (new keys).
pub const HID_MAX_KEY_EVENTS: usize = 12;

/// USB HID boot keyboard report decoder.
///
/// Boot reports are eight bytes: modifier bitmap, reserved byte, then six
/// keycodes (HID keyboard usage IDs, 0 = empty slot). The decoder keeps the
/// previous six keycodes and emits make/break events for the difference, so
/// a held key never repeats and releasing one of several keys is reported
/// even though the report does not say which slot changed. Unmapped keys are
/// tracked (they still take part in the diff) but emit nothing.
#[derive(Clone, Copy)]
pub struct HidKeyboardDecoder {
    prev: [u8; 6],
}

impl HidKeyboardDecoder {
    pub const fn new() -> Self {
        Self { prev: [0; 6] }
    }

    /// Feed one boot report. Releases come before presses; returns how many
    /// events were written to `out` (at most `HID_MAX_KEY_EVENTS`). Reports
    /// shorter than eight bytes are ignored.
    pub fn feed(&mut self, report: &[u8], out: &mut [KeyEvent; HID_MAX_KEY_EVENTS]) -> usize {
        if report.len() < HID_KBD_REPORT_LEN {
            return 0;
        }
        let keys = [
            report[2], report[3], report[4], report[5], report[6], report[7],
        ];
        let mut n = 0usize;
        for &k in self.prev.iter() {
            if k != 0 && !keys.contains(&k) {
                if let Some(key) = map_hid_key(k) {
                    out[n] = KeyEvent {
                        key,
                        pressed: false,
                        source: Source::Usb,
                    };
                    n += 1;
                }
            }
        }
        for (i, &k) in keys.iter().enumerate() {
            // Skip empty slots, keys that were already held, and duplicates
            // inside the same report (a malformed device must not double-press).
            if k != 0 && !self.prev.contains(&k) && !keys[..i].contains(&k) {
                if let Some(key) = map_hid_key(k) {
                    out[n] = KeyEvent {
                        key,
                        pressed: true,
                        source: Source::Usb,
                    };
                    n += 1;
                }
            }
        }
        self.prev = keys;
        n
    }
}

/// USB HID boot mouse report decoder: buttons (bit 0 left, 1 right, 2 middle)
/// followed by signed 8-bit dx/dy (an optional fourth wheel byte is ignored).
#[derive(Clone, Copy)]
pub struct HidMouseDecoder {
    prev_buttons: u8,
}

impl HidMouseDecoder {
    pub const fn new() -> Self {
        Self { prev_buttons: 0 }
    }

    /// Feed one boot report. Returns a `MouseEvent` when the report carries
    /// movement or a button change, `None` for a no-op or short report.
    pub fn feed(&mut self, report: &[u8]) -> Option<MouseEvent> {
        if report.len() < HID_MOUSE_REPORT_LEN {
            return None;
        }
        let buttons = report[0] & 0x07;
        let dx = report[1] as i8 as i16;
        let dy = report[2] as i8 as i16;
        if dx == 0 && dy == 0 && buttons == self.prev_buttons {
            return None;
        }
        self.prev_buttons = buttons;
        Some(MouseEvent {
            dx,
            dy,
            buttons,
            source: Source::Usb,
        })
    }
}

/// Map a USB HID keyboard usage ID to a demo key. WASD use the HID usage
/// table (0x1A W, 0x04 A, 0x16 S, 0x07 D), not PS/2 set-1 scancodes; the
/// arrow keys are 0x52 up, 0x51 down, 0x50 left, 0x4F right.
fn map_hid_key(usage: u8) -> Option<Key> {
    match usage {
        0x52 | 0x1A => Some(Key::Up),
        0x51 | 0x16 => Some(Key::Down),
        0x50 | 0x04 => Some(Key::Left),
        0x4F | 0x07 => Some(Key::Right),
        _ => None,
    }
}

/// PS/2 set-1 scancode decoder (one instance per 8042 port).
///
/// Keeps the `0xE0` prefix state across calls because the prefix and the
/// following code can arrive in separate IRQs. Pure state machine, so the
/// self-test can feed synthetic byte sequences through it.
#[derive(Clone, Copy)]
struct Ps2Decoder {
    extended: bool,
}

impl Ps2Decoder {
    const fn new() -> Self {
        Self { extended: false }
    }

    /// Feed one data byte from port 0x60. Returns the decoded key and whether
    /// it was a press (`true`) or release (`false`); `None` for the `0xE0`
    /// prefix itself or unmapped keys.
    fn feed(&mut self, byte: u8) -> Option<(Key, bool)> {
        if byte == 0xE0 {
            self.extended = true;
            return None;
        }
        let pressed = byte & 0x80 == 0;
        let code = byte & 0x7F;
        if self.extended {
            self.extended = false;
            map_extended(code).map(|k| (k, pressed))
        } else {
            map_make(code).map(|k| (k, pressed))
        }
    }
}

struct Ring {
    slots: [Option<InputEvent>; QUEUE_LEN],
    head: usize,
    tail: usize,
    ps2: Ps2Decoder,
    /// Events dropped because the ring was full (newest dropped).
    dropped: u32,
}

struct RingCell(UnsafeCell<Ring>);
// SAFETY: single-core. The producer either runs inside an interrupt gate
// (IF=0: IRQ1/xHCI) or in the single consumer thread between `pop()` calls;
// the consumer (`pop`) disables interrupts around the read. `init` and the
// self-test touch the ring only with interrupts disabled.
unsafe impl Sync for RingCell {}

static RING: RingCell = RingCell(UnsafeCell::new(Ring {
    slots: [None; QUEUE_LEN],
    head: 0,
    tail: 0,
    ps2: Ps2Decoder::new(),
    dropped: 0,
}));

/// Producer side: push one event. Never waits; drops the newest event when
/// the ring is full (`Ring::dropped` counts them). Safe to call from an
/// interrupt gate (IF=0) or a thread context (IF=1): interrupts are disabled
/// around the ring update so a thread-context producer (xHCI `poll()`) cannot
/// be preempted by IRQ1 halfway through a push.
pub fn push_event(ev: InputEvent) {
    let was_enabled = cpu::irq_save();
    // SAFETY: interrupts are disabled, so no other producer can run.
    let r = unsafe { &mut *RING.0.get() };
    let next = (r.tail + 1) % QUEUE_LEN;
    if next == r.head {
        r.dropped = r.dropped.wrapping_add(1);
    } else {
        r.slots[r.tail] = Some(ev);
        r.tail = next;
    }
    cpu::irq_restore(was_enabled);
}

/// Push a decoded key event (PS/2 IRQ path, USB poll path, self-test).
fn push_key(key: Key, pressed: bool, source: Source) {
    push_event(InputEvent::Key(KeyEvent {
        key,
        pressed,
        source,
    }));
}

/// Pop the oldest input event. Safe to call with interrupts enabled.
pub fn pop() -> Option<InputEvent> {
    let was_enabled = cpu::irq_save();
    // SAFETY: interrupts are disabled, so no producer can run.
    let r = unsafe { &mut *RING.0.get() };
    let ev = if r.head == r.tail {
        None
    } else {
        let ev = r.slots[r.head].take();
        r.head = (r.head + 1) % QUEUE_LEN;
        ev
    };
    cpu::irq_restore(was_enabled);
    ev
}

/// Clear queued events, decoder state and the drop counter (IF=0 callers).
fn reset_ring() {
    // SAFETY: callers hold interrupts disabled (init, self-test, start).
    let r = unsafe { &mut *RING.0.get() };
    r.slots = [None; QUEUE_LEN];
    r.head = 0;
    r.tail = 0;
    r.ps2 = Ps2Decoder::new();
    r.dropped = 0;
}

#[inline]
fn wait_input_empty() -> bool {
    for _ in 0..WAIT_SPINS {
        if unsafe { inb(KB_STATUS) } & ST_IBF == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

#[inline]
fn wait_output_full() -> bool {
    for _ in 0..WAIT_SPINS {
        if unsafe { inb(KB_STATUS) } & ST_OBF != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Discard up to 64 stale bytes sitting in the controller's output buffer.
fn drain_output() {
    for _ in 0..64 {
        let st = unsafe { inb(KB_STATUS) };
        if st & ST_OBF == 0 {
            break;
        }
        let _ = unsafe { inb(KB_DATA) };
    }
}

/// Prepare the 8042 and the event ring before IRQ1 is unmasked. Called with
/// interrupts still disabled.
pub fn init() {
    drain_output();

    // Read-modify-write the 8042 command byte:
    //   bit 0 = enable IRQ1 (first PS/2 port interrupt)
    //   bit 4 = disable keyboard clock -> clear it
    //   bit 6 = translate scancodes to set 1 -> set it
    // Every step is bounded; if the controller does not answer we simply move
    // on (no PS/2 keyboard on this machine).
    if wait_input_empty() {
        // SAFETY: port I/O in ring 0 during single-threaded init.
        unsafe { outb(KB_CMD, 0x20) }; // read command byte
        if wait_output_full() {
            let cmd = unsafe { inb(KB_DATA) };
            let new = (cmd | 0x41) & !0x10;
            if wait_input_empty() {
                unsafe { outb(KB_CMD, 0x60) }; // write command byte
                if wait_input_empty() {
                    unsafe { outb(KB_DATA, new) };
                }
            }
        }
    }
    drain_output();

    reset_ring();

    kprintln!("[kernel] input: PS/2 keyboard on IRQ1, 8042 output buffer flushed");
    crate::report!("input.ps2_irq", "1");
}

/// IRQ1 handler: read one byte from the controller and decode make/break into
/// a `KeyEvent`. Must stay allocation-free, print-free and fast.
pub fn on_irq() {
    let status = unsafe { inb(KB_STATUS) };
    if status & ST_OBF == 0 {
        return;
    }
    let byte = unsafe { inb(KB_DATA) };
    if status & ST_AUX != 0 {
        // Mouse data on the AUX port; the PS/2 mouse is not enabled.
        return;
    }

    // Feed the state machine with IF=0, then release the ring borrow before
    // pushing the decoded event (never two live `&mut Ring`).
    let decoded = {
        // SAFETY: runs inside IRQ1, IF=0.
        let r = unsafe { &mut *RING.0.get() };
        r.ps2.feed(byte)
    };
    if let Some((key, pressed)) = decoded {
        push_key(key, pressed, Source::Ps2);
    }
}

/// Set 1 make codes (after the controller's translation): WASD.
fn map_make(sc: u8) -> Option<Key> {
    match sc {
        0x11 => Some(Key::Up),    // W
        0x1F => Some(Key::Down),  // S
        0x1E => Some(Key::Left),  // A
        0x20 => Some(Key::Right), // D
        _ => None,
    }
}

/// Second byte after an `0xE0` prefix (cursor keys), with bit 7 stripped.
fn map_extended(sc: u8) -> Option<Key> {
    match sc {
        0x48 => Some(Key::Up),
        0x50 => Some(Key::Down),
        0x4B => Some(Key::Left),
        0x4D => Some(Key::Right),
        _ => None,
    }
}

/// Self-test for the event ring, the PS/2 decoder and the USB HID boot
/// report decoders. Interrupts are disabled across the check so the IRQ1
/// producer cannot interleave; the ring is left empty afterwards. Logs one
/// line on success.
pub fn selftest() -> Result<()> {
    let was_enabled = cpu::irq_save();
    let result = selftest_inner();
    reset_ring();
    cpu::irq_restore(was_enabled);
    result?;
    kprintln!(
        "[kernel] input: event queue ok (63 entries, full drops newest, FIFO, press/release, ps2/usb sources)"
    );
    kprintln!(
        "[kernel] input: HID boot report decoders ok (keyboard 6-key diff, WASD/arrows, mouse signed dx/dy + buttons)"
    );
    crate::report!("input.selftest", "ok");
    crate::report!("input.hid", "ok");
    crate::report!("input.queue_capacity", "{}", QUEUE_CAPACITY);
    Ok(())
}

fn selftest_inner() -> Result<()> {
    reset_ring();

    // 1. FIFO order and full event content (press/release/source/mouse).
    let seq = [
        InputEvent::Key(KeyEvent {
            key: Key::Left,
            pressed: true,
            source: Source::Ps2,
        }),
        InputEvent::Key(KeyEvent {
            key: Key::Left,
            pressed: false,
            source: Source::Ps2,
        }),
        InputEvent::Key(KeyEvent {
            key: Key::Right,
            pressed: true,
            source: Source::Usb,
        }),
        InputEvent::Mouse(MouseEvent {
            dx: 3,
            dy: -2,
            buttons: 0x1,
            source: Source::Usb,
        }),
    ];
    for ev in seq {
        push_event(ev);
    }
    for ev in seq {
        if pop() != Some(ev) {
            return Err(Error::corrupt("input selftest: FIFO order/content mismatch"));
        }
    }
    if pop().is_some() {
        return Err(Error::corrupt("input selftest: queue not empty after draining"));
    }

    // 2. PS/2 set-1 decoder: make/break for WASD and 0xE0-prefixed arrows.
    let mut dec = Ps2Decoder::new();
    let cases: [(u8, Option<(Key, bool)>); 16] = [
        (0xE0, None),
        (0x4B, Some((Key::Left, true))),
        (0xE0, None),
        (0xCB, Some((Key::Left, false))),
        (0xE0, None),
        (0x48, Some((Key::Up, true))),
        (0xE0, None),
        (0xC8, Some((Key::Up, false))),
        (0x1E, Some((Key::Left, true))),  // A
        (0x9E, Some((Key::Left, false))), // A release
        (0x11, Some((Key::Up, true))),    // W
        (0x9F, Some((Key::Down, false))), // S release
        (0x20, Some((Key::Right, true))), // D
        (0xE0, None),
        (0x5E, None), // unmapped extended key
        (0x1D, None), // unmapped control key
    ];
    for &(byte, want) in cases.iter() {
        if dec.feed(byte) != want {
            return Err(Error::corrupt("input selftest: PS/2 decode mismatch"));
        }
    }

    // 3. Capacity: 63 events fit (no drops), further events are dropped
    //    (newest), and the oldest 63 stay in FIFO order.
    for _ in 0..QUEUE_CAPACITY {
        push_event(InputEvent::Key(KeyEvent {
            key: Key::Up,
            pressed: true,
            source: Source::Ps2,
        }));
    }
    {
        // SAFETY: self-test holds interrupts disabled.
        let r = unsafe { &*RING.0.get() };
        if r.dropped != 0 {
            return Err(Error::corrupt("input selftest: capacity smaller than QUEUE_LEN - 1"));
        }
    }
    push_event(InputEvent::Key(KeyEvent {
        key: Key::Down,
        pressed: true,
        source: Source::Usb,
    }));
    push_event(InputEvent::Key(KeyEvent {
        key: Key::Down,
        pressed: true,
        source: Source::Usb,
    }));
    {
        // SAFETY: self-test holds interrupts disabled.
        let r = unsafe { &*RING.0.get() };
        if r.dropped != 2 {
            return Err(Error::corrupt("input selftest: full ring did not drop newest events"));
        }
    }
    let mut count = 0usize;
    while let Some(ev) = pop() {
        match ev {
            InputEvent::Key(k) if k.key == Key::Up && k.pressed && k.source == Source::Ps2 => {}
            _ => return Err(Error::corrupt("input selftest: FIFO corrupted while full")),
        }
        count += 1;
    }
    if count != QUEUE_CAPACITY {
        return Err(Error::corrupt("input selftest: drained count mismatch"));
    }

    // 4. USB HID boot report decoders (stage 5d): keyboard make/break diff
    //    over the six keycode slots and mouse signed deltas / buttons.
    let usb_key = |key: Key, pressed: bool| KeyEvent {
        key,
        pressed,
        source: Source::Usb,
    };
    let mut kbd = HidKeyboardDecoder::new();
    let mut out = [usb_key(Key::Up, false); HID_MAX_KEY_EVENTS];

    // W + Right arrow pressed together -> two presses in one report.
    let n = kbd.feed(&[0, 0, 0x1A, 0x4F, 0, 0, 0, 0], &mut out);
    if n != 2 || out[0] != usb_key(Key::Up, true) || out[1] != usb_key(Key::Right, true) {
        return Err(Error::corrupt("input selftest: HID keyboard press decode mismatch"));
    }
    // Same report again: a held key must not repeat.
    if kbd.feed(&[0, 0, 0x1A, 0x4F, 0, 0, 0, 0], &mut out) != 0 {
        return Err(Error::corrupt("input selftest: HID keyboard repeated a held key"));
    }
    // W released and Right arrow released, A pressed, unmapped '1' (0x1E)
    // pressed -> releases come first (in previous-slot order), then the press.
    let n = kbd.feed(&[0, 0, 0x04, 0x1E, 0, 0, 0, 0], &mut out);
    if n != 3
        || out[0] != usb_key(Key::Up, false)
        || out[1] != usb_key(Key::Right, false)
        || out[2] != usb_key(Key::Left, true)
    {
        return Err(Error::corrupt("input selftest: HID keyboard rollover mismatch"));
    }
    // All released: only the mapped A emits a release; the unmapped key is
    // ignored but still tracked.
    let n = kbd.feed(&[0, 0, 0, 0, 0, 0, 0, 0], &mut out);
    if n != 1 || out[0] != usb_key(Key::Left, false) {
        return Err(Error::corrupt("input selftest: HID keyboard release mismatch"));
    }
    // S + D -> Down + Right; Down arrow + Left arrow next -> four events
    // (releases first, then presses).
    let n = kbd.feed(&[0, 0, 0x16, 0x07, 0, 0, 0, 0], &mut out);
    if n != 2 || out[0] != usb_key(Key::Down, true) || out[1] != usb_key(Key::Right, true) {
        return Err(Error::corrupt("input selftest: HID WASD decode mismatch"));
    }
    let n = kbd.feed(&[0, 0, 0x51, 0x50, 0, 0, 0, 0], &mut out);
    if n != 4
        || out[0] != usb_key(Key::Down, false)
        || out[1] != usb_key(Key::Right, false)
        || out[2] != usb_key(Key::Down, true)
        || out[3] != usb_key(Key::Left, true)
    {
        return Err(Error::corrupt("input selftest: HID arrow decode mismatch"));
    }
    // Short report is ignored and leaves the decoder state untouched.
    if kbd.feed(&[0, 0, 0x51], &mut out) != 0 {
        return Err(Error::corrupt("input selftest: HID short keyboard report accepted"));
    }

    let mut mouse = HidMouseDecoder::new();
    let want = MouseEvent {
        dx: 5,
        dy: -5,
        buttons: 0x1,
        source: Source::Usb,
    };
    if mouse.feed(&[0x01, 0x05, 0xFB]) != Some(want) {
        return Err(Error::corrupt("input selftest: HID mouse delta/button decode mismatch"));
    }
    // No movement and no button change -> no event.
    if mouse.feed(&[0x01, 0x00, 0x00]).is_some() {
        return Err(Error::corrupt("input selftest: HID mouse no-op report produced an event"));
    }
    // Extremes of the signed 8-bit range and a button release.
    let want = MouseEvent {
        dx: -128,
        dy: 127,
        buttons: 0x0,
        source: Source::Usb,
    };
    if mouse.feed(&[0x00, 0x80, 0x7F]) != Some(want) {
        return Err(Error::corrupt("input selftest: HID mouse signed delta mismatch"));
    }
    if mouse.feed(&[0x00]).is_some() {
        return Err(Error::corrupt("input selftest: HID short mouse report accepted"));
    }
    Ok(())
}
