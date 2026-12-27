//! COM1 (0x3F8) carries diagnostics and reports. COM2 (0x2F8) optionally
//! mirrors raw user output for the host terminal.
//!
//! Exposed to the log layer as a sink (`sink`), registered by `main.rs` right
//! after `serial::init()`; `log` owns the critical section, this module only
//! touches the UART. Runs at 115200 8N1 (divisor 1) so boot/report output and
//! diagnostic logging stay cheap in wall-clock time.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu::{inb, outb};

static RAW_USER: AtomicBool = AtomicBool::new(false);

const COM2: u16 = 0x2F8;
const COM1: u16 = 0x3F8;

pub fn init() {
    configure(COM1);
}

fn configure(port: u16) {
    unsafe {
        outb(port + 1, 0x00); // disable interrupts
        outb(port + 3, 0x80); // DLAB on
        outb(port, 0x01); // divisor 1 = 115200 baud
        outb(port + 1, 0x00);
        outb(port + 3, 0x03); // 8 bits, no parity, one stop bit
        outb(port + 2, 0xC7); // FIFO enabled, cleared
        outb(port + 4, 0x0B); // IRQs off, RTS/DSR set
    }
}

fn write_raw(port: u16, byte: u8) {
    for _ in 0..200_000 {
        if unsafe { inb(port + 5) } & 0x20 != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    unsafe { outb(port, byte) };
}

fn write_byte(port: u16, byte: u8) {
    if byte == b'\n' {
        write_raw(port, b'\r');
    }
    write_raw(port, byte);
}

/// `log` sink: write one formatted piece to COM1 (LF expanded to CRLF).
pub fn sink(s: &str) {
    for &b in s.as_bytes() {
        write_byte(COM1, b);
    }
}

pub fn set_raw_user(enabled: bool) {
    if enabled {
        configure(COM2);
        // OVMF can mirror its ConOut to both UARTs before handoff.
        // The relay starts at this boundary, never inside firmware output.
        for &b in b"\0SnakeOS-TTY\x01" {
            write_raw(COM2, b);
        }
    }
    RAW_USER.store(enabled, Ordering::Relaxed);
}

pub fn raw_user() -> bool {
    RAW_USER.load(Ordering::Relaxed)
}

/// Mirror user stdout/stderr to COM2 as a real serial TTY: original bytes
/// (including ESC sequences and cursor control) with LF expanded to CRLF,
/// no `[user]` tags and no extra per-write line breaks.
pub fn user_raw(bytes: &[u8]) {
    for &b in bytes {
        write_byte(COM2, b);
    }
}
