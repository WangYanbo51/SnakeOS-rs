//! COM1 (0x3F8) serial output. The kernel's only pre-graphics debug channel,
//! and the only thing that works after a triple fault-free crash of graphics.

use core::fmt::{self, Write};

use crate::arch::cpu::{self, inb, outb};

const COM1: u16 = 0x3F8;

pub fn init() {
    unsafe {
        outb(COM1 + 1, 0x00); // disable interrupts
        outb(COM1 + 3, 0x80); // DLAB on
        outb(COM1 + 0, 0x03); // divisor 3 = 38400 baud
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

pub fn write_byte(byte: u8) {
    if byte == b'\n' {
        write_raw(b'\r');
    }
    write_raw(byte);
}

/// Unit handle implementing [`Write`]; each call writes directly to COM1.
pub struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            write_byte(b);
        }
        Ok(())
    }
}

/// RAII guard that keeps one formatted log line atomic with respect to other
/// threads and interrupts: interrupts are disabled on acquire and the previous
/// IF state is restored on drop. On a single core this is enough to prevent
/// preemption or IRQ re-entry between the pieces of a `kprintln!` line.
pub struct SerialGuard {
    was_enabled: bool,
}

impl SerialGuard {
    pub fn acquire() -> Self {
        Self {
            was_enabled: cpu::irq_save(),
        }
    }
}

impl Drop for SerialGuard {
    fn drop(&mut self) {
        cpu::irq_restore(self.was_enabled);
    }
}
