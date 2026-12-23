//! Raw COM1 crash output and the CPU exception handler.

use super::idt::ExceptionFrame;
use super::io::{halt_loop, inb, outb, read_cr2};
use super::probe::probe_handle;

// ---------------------------------------------------------------------------
// Crash output (raw COM1, independent of the logging subsystem)
// ---------------------------------------------------------------------------
//
// Exception handlers must not go through `log`/console/heap: the fault may
// have happened while those were mid-update (or with the framebuffer busy).
// These helpers write plain bytes straight to COM1, which `serial::init`
// already programmed before the IDT is loaded, and never allocate.

const CRASH_COM1: u16 = 0x3F8;

fn crash_putc(b: u8) {
    let mut spins = 0u32;
    // Bounded wait for the transmitter holding register; a broken/absent UART
    // must not hang the crash path forever.
    while spins < 100_000 {
        // SAFETY: ring-0 port I/O on the legacy COM1 LSR.
        if unsafe { inb(CRASH_COM1 + 5) } & 0x20 != 0 {
            break;
        }
        spins += 1;
    }
    // SAFETY: ring-0 port I/O on the legacy COM1 data register.
    unsafe { outb(CRASH_COM1, b) };
}

fn crash_str(s: &str) {
    for &b in s.as_bytes() {
        crash_putc(b);
    }
}

fn crash_hex(mut v: u64) {
    crash_str("0x");
    let mut buf = [0u8; 16];
    let mut len = 0usize;
    if v == 0 {
        crash_putc(b'0');
        return;
    }
    while v != 0 {
        let d = (v & 0xF) as u8;
        buf[len] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
        len += 1;
        v >>= 4;
    }
    while len > 0 {
        len -= 1;
        crash_putc(buf[len]);
    }
}

fn crash_dec(mut v: u64) {
    let mut buf = [0u8; 20];
    let mut len = 0usize;
    if v == 0 {
        crash_putc(b'0');
        return;
    }
    while v != 0 {
        buf[len] = b'0' + (v % 10) as u8;
        len += 1;
        v /= 10;
    }
    while len > 0 {
        len -= 1;
        crash_putc(buf[len]);
    }
}

#[no_mangle]
pub extern "C" fn exception_handler(frame: *mut ExceptionFrame) {
    // SAFETY: `frame` points at our own stack layout built in `isr_common`.
    let f = unsafe { &mut *frame };
    let cr2 = read_cr2();

    if f.vector == 14 {
        if let Some(recovery) = unsafe { probe_handle(cr2, f.error_code) } {
            f.rip = recovery;
            return;
        }
        let err = f.error_code;
        let p = err & 1 != 0;
        let w = err & 2 != 0;
        let u = err & 4 != 0;
        let rsvd = err & 8 != 0;
        let fetch = err & 0x10 != 0;
        let access = if fetch {
            "instruction fetch"
        } else if w {
            "write"
        } else {
            "read"
        };
        crash_str("\n[kernel] !!! PAGE FAULT !!!\n[kernel] #PF ");
        crash_str(access);
        crash_str(" at cr2=");
        crash_hex(cr2);
        crash_str(" (");
        crash_str(if p {
            "protection violation"
        } else {
            "non-present page"
        });
        crash_str(") rip=");
        crash_hex(f.rip);
        crash_str(" err=");
        crash_hex(err);
        crash_str(" [P=");
        crash_dec(u64::from(p));
        crash_str(" W=");
        crash_dec(u64::from(w));
        crash_str(" U=");
        crash_dec(u64::from(u));
        crash_str(" RSVD=");
        crash_dec(u64::from(rsvd));
        crash_str(" I/D=");
        crash_dec(u64::from(fetch));
        crash_str("] cs=");
        crash_hex(f.cs);
        crash_str(" rflags=");
        crash_hex(f.rflags);
        crash_str("\n");
        halt_loop();
    }

    crash_str("\n[kernel] !!! CPU EXCEPTION !!!\n[kernel] vector=");
    crash_dec(f.vector);
    crash_str(" error=");
    crash_hex(f.error_code);
    crash_str(" rip=");
    crash_hex(f.rip);
    crash_str(" cs=");
    crash_hex(f.cs);
    crash_str(" rflags=");
    crash_hex(f.rflags);
    crash_str(" cr2=");
    crash_hex(cr2);
    crash_str("\n");
    halt_loop();
}
