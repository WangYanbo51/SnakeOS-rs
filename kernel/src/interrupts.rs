//! Compatibility interrupt path: 8259 PIC remap + IRQ dispatch.
//!
//! Vectors 32..47 are wired to the legacy 8259A PIC pair (master 0x20/0x21,
//! slave 0xA0/0xA1) remapped away from the CPU exception vectors:
//!
//!   master: IRQ0..7  -> vectors 32..39   (PIT on IRQ0, PS/2 keyboard on IRQ1)
//!   slave : IRQ8..15 -> vectors 40..47   (masked for now)
//!
//! Only IRQ0 and IRQ1 are unmasked. The stubs in `cpu.rs` save the full
//! register + FPU state and call `irq_dispatch(frame)`; handlers must not
//! draw, print normal logs or allocate. An unexpected vector is logged once,
//! masked on the PIC and acknowledged so the machine keeps running.
//!
//! The modern APIC/IOAPIC backend (stage 1b) will feed the same
//! `irq_dispatch` entry point.

use crate::cpu::{inb, outb, ExceptionFrame};
use crate::input;
use crate::time;
use crate::kprintln;

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;
const PIC_EOI: u8 = 0x20;
const PIC_READ_ISR: u8 = 0x0B;

/// Vector number of IRQ0; IRQn arrives on vector `IRQ_BASE + n`.
const IRQ_BASE: u64 = 32;

/// Post remap offsets: master vectors 32..39, slave vectors 40..47.
const PIC1_OFFSET: u8 = 0x20;
const PIC2_OFFSET: u8 = 0x28;

#[inline]
unsafe fn io_wait() {
    // Port 0x80 (POST) is a classic short delay between PIC ICW writes.
    outb(0x80, 0);
}

/// Full ICW1..ICW4 re-initialisation of both PICs with every line masked.
fn remap_pic() {
    // SAFETY: port I/O in ring 0 during single-threaded init (IF=0).
    unsafe {
        // Start with everything masked so nothing fires mid-remap.
        outb(PIC1_DATA, 0xFF);
        outb(PIC2_DATA, 0xFF);
        io_wait();

        outb(PIC1_CMD, 0x11); // ICW1: edge triggered, cascade, ICW4 needed
        io_wait();
        outb(PIC2_CMD, 0x11);
        io_wait();
        outb(PIC1_DATA, PIC1_OFFSET); // ICW2: master vector base
        io_wait();
        outb(PIC2_DATA, PIC2_OFFSET); // ICW2: slave vector base
        io_wait();
        outb(PIC1_DATA, 0x04); // ICW3: slave is attached to IRQ2
        io_wait();
        outb(PIC2_DATA, 0x02); // ICW3: slave cascade identity
        io_wait();
        outb(PIC1_DATA, 0x01); // ICW4: 8086/88 mode, normal EOI
        io_wait();
        outb(PIC2_DATA, 0x01);
        io_wait();

        outb(PIC1_DATA, 0xFF);
        outb(PIC2_DATA, 0xFF);
    }
}

/// Clear the mask bit for `irq` (0..15).
fn unmask(irq: u64) {
    // SAFETY: port I/O in ring 0 during init.
    unsafe {
        if irq < 8 {
            outb(PIC1_DATA, inb(PIC1_DATA) & !(1u8 << irq));
        } else {
            outb(PIC2_DATA, inb(PIC2_DATA) & !(1u8 << (irq - 8)));
            // Make sure the cascade line (IRQ2) is open on the master.
            outb(PIC1_DATA, inb(PIC1_DATA) & !(1u8 << 2));
        }
    }
}

/// Set the mask bit for `irq` (0..15).
fn mask(irq: u64) {
    // SAFETY: port I/O in ring 0.
    unsafe {
        if irq < 8 {
            outb(PIC1_DATA, inb(PIC1_DATA) | (1u8 << irq));
        } else {
            outb(PIC2_DATA, inb(PIC2_DATA) | (1u8 << (irq - 8)));
        }
    }
}

/// End-of-interrupt: slave first, then master.
fn eoi(irq: u64) {
    // SAFETY: port I/O in ring 0.
    unsafe {
        if irq >= 8 {
            outb(PIC2_CMD, PIC_EOI);
        }
        outb(PIC1_CMD, PIC_EOI);
    }
}

/// Initialise the compatibility interrupt path. Call after `cpu::init` (IDT
/// gates 32..47 installed) and `Gfx::new`, with interrupts still disabled.
/// Order: PIC remap -> PIT -> 8042 keyboard flush -> unmask IRQ0/IRQ1.
pub fn init() {
    remap_pic();
    time::init_pit();
    input::init();
    unmask(0); // IRQ0: 8254 PIT
    unmask(1); // IRQ1: PS/2 keyboard
    kprintln!(
        "[kernel] irq: PIC remapped to 0x20/0x28, PIT {} Hz, unmask IRQ0/IRQ1",
        time::TICK_HZ
    );
}

/// C entry point called by `irq_common` (vectors 32..47). The frame layout is
/// `ExceptionFrame`: 15 GP registers, vector, dummy error code, then the
/// CPU-pushed RIP/CS/RFLAGS.
#[no_mangle]
pub extern "C" fn irq_dispatch(frame: *mut ExceptionFrame) {
    // SAFETY: `frame` points at the layout built on the interrupted stack.
    let vector = unsafe { (*frame).vector };
    if vector < IRQ_BASE || vector >= IRQ_BASE + 16 {
        return;
    }
    let irq = vector - IRQ_BASE;
    match irq {
        0 => {
            time::on_tick();
            eoi(0);
        }
        1 => {
            input::on_irq();
            eoi(1);
        }
        7 => {
            // IRQ7 can be a spurious raise: only acknowledge when the line is
            // actually in service (ISR bit 7 set).
            // SAFETY: port I/O in ring 0.
            unsafe {
                outb(PIC1_CMD, PIC_READ_ISR);
                if inb(PIC1_CMD) & 0x80 != 0 {
                    eoi(7);
                }
            }
        }
        15 => {
            // Spurious IRQ15 still requires an EOI to the master for IRQ2.
            // SAFETY: port I/O in ring 0.
            unsafe {
                outb(PIC2_CMD, PIC_READ_ISR);
                if inb(PIC2_CMD) & 0x80 != 0 {
                    eoi(15);
                } else {
                    outb(PIC1_CMD, PIC_EOI);
                }
            }
        }
        _ => {
            // Unexpected vector: report, mask the line, acknowledge. This is
            // the only place an IRQ handler prints anything.
            kprintln!(
                "[kernel] irq: unexpected vector {} (IRQ{}), masking line",
                vector,
                irq
            );
            mask(irq);
            eoi(irq);
        }
    }
}
