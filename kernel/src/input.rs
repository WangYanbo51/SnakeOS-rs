//! PS/2 keyboard (i8042) polling driver.
//!
//! Compared to the classic "loop until OBF" version, every wait here is
//! bounded: a stray `0xE0` prefix byte or a controller that stops answering
//! delays the frame by a few thousand spins instead of hanging the machine
//! forever. Bytes are drained up to a fixed budget per frame, so a typematic
//! burst never stalls rendering, and the queue is a tiny ring buffer.

use crate::cpu::inb;

const KB_DATA: u16 = 0x60;
const KB_STATUS: u16 = 0x64;
const ST_OBF: u8 = 0x01;
const ST_AUX: u8 = 0x20;

const MAX_DRAIN: usize = 16;
const WAIT_SPINS: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
}

const QUEUE_LEN: usize = 16;

pub struct Keyboard {
    queue: [Option<Key>; QUEUE_LEN],
    head: usize,
    tail: usize,
}

impl Keyboard {
    pub fn new() -> Self {
        Self {
            queue: [None; QUEUE_LEN],
            head: 0,
            tail: 0,
        }
    }

    fn push(&mut self, key: Key) {
        let next = (self.tail + 1) % QUEUE_LEN;
        if next == self.head {
            // Queue full: drop the newest event rather than deadlock.
            return;
        }
        self.queue[self.tail] = Some(key);
        self.tail = next;
    }

    pub fn pop(&mut self) -> Option<Key> {
        if self.head == self.tail {
            return None;
        }
        let key = self.queue[self.head].take();
        self.head = (self.head + 1) % QUEUE_LEN;
        key
    }

    /// Read at most `MAX_DRAIN` bytes from the controller and translate
    /// make-codes into key events. Never blocks longer than `WAIT_SPINS` loops.
    pub fn poll(&mut self) {
        for _ in 0..MAX_DRAIN {
            let status = unsafe { inb(KB_STATUS) };
            if status & ST_OBF == 0 {
                return;
            }
            let byte = unsafe { inb(KB_DATA) };
            if status & ST_AUX != 0 {
                // Mouse data (AUX port); not enabled, just discard.
                continue;
            }
            if byte == 0xE0 {
                // Extended key: the second byte follows immediately in the
                // controller's output buffer. Wait for it with a bound.
                let mut second = None;
                for _ in 0..WAIT_SPINS {
                    let st = unsafe { inb(KB_STATUS) };
                    if st & ST_OBF != 0 {
                        let b = unsafe { inb(KB_DATA) };
                        if st & ST_AUX == 0 {
                            second = Some(b);
                        }
                        break;
                    }
                    core::hint::spin_loop();
                }
                if let Some(b) = second {
                    if let Some(key) = map_extended(b) {
                        self.push(key);
                    }
                }
            } else if byte & 0x80 == 0 {
                if let Some(key) = map_make(byte) {
                    self.push(key);
                }
            }
        }
    }
}

/// Set 1 make codes (after firmware's controller translation).
fn map_make(sc: u8) -> Option<Key> {
    match sc {
        0x11 => Some(Key::Up),    // W
        0x1F => Some(Key::Down),  // S
        0x1E => Some(Key::Left),  // A
        0x20 => Some(Key::Right), // D
        _ => None,
    }
}

/// Second byte after an `0xE0` prefix (cursor keys).
fn map_extended(sc: u8) -> Option<Key> {
    match sc {
        0x48 => Some(Key::Up),
        0x50 => Some(Key::Down),
        0x4B => Some(Key::Left),
        0x4D => Some(Key::Right),
        _ => None, // includes release codes (bit 7 set)
    }
}
