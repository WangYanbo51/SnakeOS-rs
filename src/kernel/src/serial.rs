//! COM1 (0x3F8) serial output. The kernel's only pre-graphics debug channel,
//! and the only thing that works after a triple fault-free crash of graphics.
//!
//! Exposed to the log layer as a sink (`sink`), registered by `main.rs` right
//! after `serial::init()`; `log` owns the critical section, this module only
//! touches the UART. Runs at 115200 8N1 (divisor 1) so boot/report output and
//! diagnostic logging stay cheap in wall-clock time.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu::{inb, outb};

static RAW_USER: AtomicBool = AtomicBool::new(false);

const COM1: u16 = 0x3F8;

pub fn init() {
    unsafe {
        outb(COM1 + 1, 0x00); // disable interrupts
        outb(COM1 + 3, 0x80); // DLAB on
        outb(COM1, 0x01); // divisor 1 = 115200 baud
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03); // 8 bits, no parity, one stop bit
        outb(COM1 + 2, 0xC7); // FIFO enabled, cleared
        outb(COM1 + 4, 0x0B); // IRQs off, RTS/DSR set
    }
}

fn write_raw(byte: u8) {
    for _ in 0..200_000 {
        if unsafe { inb(COM1 + 5) } & 0x20 != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    unsafe { outb(COM1, byte) };
}

fn write_byte(byte: u8) {
    if byte == b'\n' {
        write_raw(b'\r');
    }
    write_raw(byte);
}

/// `log` sink: write one formatted piece to COM1 (LF expanded to CRLF).
pub fn sink(s: &str) {
    for &b in s.as_bytes() {
        write_byte(b);
    }
}

pub fn set_raw_user(enabled: bool) {
    RAW_USER.store(enabled, Ordering::Relaxed);
}

pub fn raw_user() -> bool {
    RAW_USER.load(Ordering::Relaxed)
}

/// Mirror user stdout/stderr to COM1 as a real serial TTY: original bytes
/// (including ESC sequences and cursor control) with LF expanded to CRLF,
/// no `[user]` tags and no extra per-write line breaks.
pub fn user_raw(bytes: &[u8]) {
    for &b in bytes {
        write_byte(b);
    }
}
