//! PS/2 keyboard (i8042) IRQ1 driver.
//!
//! The 8042 raises IRQ1 when a scancode is waiting in its output buffer.
//! `on_irq` runs inside the IRQ1 stub (interrupt gate -> IF=0): it reads the
//! status/data ports, runs the set-1 `0xE0` prefix state machine and pushes
//! decoded key *presses* into a 16-entry ring buffer (full -> newest event is
//! dropped). The main loop drains the ring with `pop()`, which disables
//! interrupts around the read so it cannot race the producer.
//!
//! The old bounded polling path (`Keyboard::poll`) is gone: input now arrives
//! only through IRQ1. `init()` flushes stale bytes from the output buffer and
//! makes sure the controller has port-1 interrupts enabled and translation to
//! set-1 scancodes switched on. Every controller wait is bounded, so a
//! missing or wedged 8042 (e.g. modern UEFI-only machines) cannot hang boot.

use core::cell::UnsafeCell;

use crate::cpu::{self, inb, outb};
use crate::kprintln;

const KB_DATA: u16 = 0x60;
const KB_STATUS: u16 = 0x64;
const KB_CMD: u16 = 0x64;
const ST_OBF: u8 = 0x01;
const ST_IBF: u8 = 0x02;
const ST_AUX: u8 = 0x20;

const QUEUE_LEN: usize = 16;
const WAIT_SPINS: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
}

struct Ring {
    slots: [Option<Key>; QUEUE_LEN],
    head: usize,
    tail: usize,
    /// Set after an `0xE0` prefix; the next byte is decoded with the extended
    /// (cursor key) table.
    extended: bool,
}

struct RingCell(UnsafeCell<Ring>);
// SAFETY: single-core. The producer (`on_irq`) only runs inside IRQ1, whose
// interrupt gate clears IF; the consumer (`pop`) disables interrupts around
// the read. `init` touches the ring only before interrupts are enabled.
unsafe impl Sync for RingCell {}

static RING: RingCell = RingCell(UnsafeCell::new(Ring {
    slots: [None; QUEUE_LEN],
    head: 0,
    tail: 0,
    extended: false,
}));

/// Producer side: only called from the IRQ1 handler (IF=0).
fn push(key: Key) {
    // SAFETY: no other code can touch the ring while IF=0 on this CPU.
    let r = unsafe { &mut *RING.0.get() };
    let next = (r.tail + 1) % QUEUE_LEN;
    if next == r.head {
        // Queue full: drop the newest event rather than overwrite old ones.
        return;
    }
    r.slots[r.tail] = Some(key);
    r.tail = next;
}

/// Pop the oldest decoded key press. Safe to call with interrupts enabled.
pub fn pop() -> Option<Key> {
    let was_enabled = cpu::irq_save();
    // SAFETY: interrupts are disabled, so the IRQ1 producer cannot run.
    let r = unsafe { &mut *RING.0.get() };
    let key = if r.head == r.tail {
        None
    } else {
        let k = r.slots[r.head].take();
        r.head = (r.head + 1) % QUEUE_LEN;
        k
    };
    cpu::irq_restore(was_enabled);
    key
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

/// Prepare the 8042 and the ring before IRQ1 is unmasked. Called with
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

    // SAFETY: single-threaded, interrupts are still disabled.
    let r = unsafe { &mut *RING.0.get() };
    r.slots = [None; QUEUE_LEN];
    r.head = 0;
    r.tail = 0;
    r.extended = false;

    kprintln!("[kernel] input: PS/2 keyboard on IRQ1, 8042 output buffer flushed");
}

/// IRQ1 handler: read one byte from the controller and decode key presses.
/// Must stay allocation-free, print-free and fast.
pub fn on_irq() {
    let status = unsafe { inb(KB_STATUS) };
    if status & ST_OBF == 0 {
        return;
    }
    let byte = unsafe { inb(KB_DATA) };
    if status & ST_AUX != 0 {
        // Mouse data on the AUX port; not enabled, just discard.
        return;
    }

    // SAFETY: runs inside IRQ1, IF=0. We avoid holding a `&mut Ring` across
    // `push()` so there is never more than one live reference.
    let cell = RING.0.get();
    if byte == 0xE0 {
        unsafe { (*cell).extended = true };
        return;
    }
    let extended = unsafe { (*cell).extended };
    if extended {
        unsafe { (*cell).extended = false };
        if let Some(key) = map_extended(byte) {
            push(key);
        }
    } else if byte & 0x80 == 0 {
        if let Some(key) = map_make(byte) {
            push(key);
        }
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

/// Second byte after an `0xE0` prefix (cursor keys). Release codes have bit 7
/// set and do not match.
fn map_extended(sc: u8) -> Option<Key> {
    match sc {
        0x48 => Some(Key::Up),
        0x50 => Some(Key::Down),
        0x4B => Some(Key::Left),
        0x4D => Some(Key::Right),
        _ => None,
    }
}
