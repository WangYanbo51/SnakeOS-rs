//! Unified interrupt path with two interchangeable backends:
//!
//! - **Legacy (`Backend::Pic`)**: 8259A PIC pair remapped to vectors 32..47
//!   (master 0x20/0x21, slave 0xA0/0xA1). IRQ0 -> vector 32 (PIT tick),
//!   IRQ1 -> vector 33 (PS/2 keyboard); the rest stay masked.
//! - **Modern (`Backend::Apic`)**: LAPIC + IOAPIC. The 8259 lines are masked
//!   (never remapped), the LAPIC timer runs on vector 32 and the PS/2
//!   keyboard arrives from IOAPIC GSI1 (resolved through the MADT ISO table)
//!   on vector 33. Vector 47 is the LAPIC spurious vector and needs no EOI.
//!
//! Selection order in `init()`: an optional fw_cfg hint (`legacy` / `apic` /
//! `auto`) from the regression harness; without a hint the kernel picks APIC
//! when CPUID and ACPI MADT advertise a usable LAPIC + IOAPIC, otherwise it
//! stays on the PIC/PIT compatibility path.
//!
//! Both backends share the IDT gates 32..63 and the `irq_dispatch` entry
//! point; the stubs in `cpu.rs` save the full register + FPU state and
//! handlers must not draw, print normal logs or allocate. Vectors 48..=63 form
//! the device/MSI pool: drivers register handlers with `register_vector` and
//! the IDT gates 48..63 are installed by `cpu::init` next to the legacy lines.

use core::sync::atomic::{AtomicU8, Ordering};

use crate::acpi::AcpiInfo;
use crate::apic;
use crate::cpu::{self, inb, outb, ExceptionFrame};
use crate::fwcfg::{self, ModeHint};
use crate::input;
use crate::sync::SpinLock;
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

/// Vectors shared by both backends.
const VECTOR_TIMER: u64 = 32;
const VECTOR_KEYBOARD: u64 = 33;
const VECTOR_SPURIOUS: u64 = apic::SPURIOUS_VECTOR as u64;

/// First vector of the device/MSI pool (48..=63). Vectors 32/33 belong to the
/// timer and keyboard, 47 is the LAPIC spurious vector.
pub const VECTOR_BASE: u8 = 48;
/// Number of vectors in the device/MSI pool (48..=63).
pub const VECTOR_COUNT: u8 = 16;

/// Device handlers indexed by vector number; only 48..=63 are ever populated.
static VECTOR_HANDLERS: SpinLock<[Option<fn()>; 64]> = SpinLock::new([None; 64]);

/// Register a device interrupt handler for `vector` (48..=63).
pub fn register_vector(vector: u8, handler: fn()) -> Result<(), &'static str> {
    if vector < VECTOR_BASE || vector >= VECTOR_BASE + VECTOR_COUNT {
        return Err("irq: vector outside device pool 48..63");
    }
    let mut table = VECTOR_HANDLERS.lock();
    if table[vector as usize].is_some() {
        return Err("irq: vector already registered");
    }
    table[vector as usize] = Some(handler);
    Ok(())
}

/// Remove a previously registered device handler. Returns true if one was set.
pub fn unregister_vector(vector: u8) -> bool {
    if vector < VECTOR_BASE || vector >= VECTOR_BASE + VECTOR_COUNT {
        return false;
    }
    let mut table = VECTOR_HANDLERS.lock();
    table[vector as usize].take().is_some()
}

/// Whether a handler is currently registered for `vector`.
pub fn vector_registered(vector: u8) -> bool {
    if vector < VECTOR_BASE || vector >= VECTOR_BASE + VECTOR_COUNT {
        return false;
    }
    let table = VECTOR_HANDLERS.lock();
    table[vector as usize].is_some()
}

/// Number of registered device handlers (48..=63).
#[allow(dead_code)]
pub fn registered_vector_count() -> usize {
    let table = VECTOR_HANDLERS.lock();
    table.iter().filter(|h| h.is_some()).count()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Pic,
    Apic,
}

const BACKEND_PIC: u8 = 0;
const BACKEND_APIC: u8 = 1;
static BACKEND: AtomicU8 = AtomicU8::new(BACKEND_PIC);

/// Active interrupt backend.
pub fn backend() -> Backend {
    if BACKEND.load(Ordering::Relaxed) == BACKEND_APIC {
        Backend::Apic
    } else {
        Backend::Pic
    }
}

#[inline]
unsafe fn io_wait() {
    // Port 0x80 (POST) is a classic short delay between PIC ICW writes.
    outb(0x80, 0);
}

// ---------------------------------------------------------------------------
// Legacy 8259 PIC backend
// ---------------------------------------------------------------------------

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

/// Mask every 8259 line without remapping it (APIC backend: the PIC must
/// never deliver anything, and its reset vectors 0x08..0x0F overlap the CPU
/// exception vectors).
fn mask_pic_all() {
    // SAFETY: port I/O in ring 0 during single-threaded init.
    unsafe {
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

/// Legacy end-of-interrupt: slave first, then master.
fn pic_eoi(irq: u64) {
    // SAFETY: port I/O in ring 0.
    unsafe {
        if irq >= 8 {
            outb(PIC2_CMD, PIC_EOI);
        }
        outb(PIC1_CMD, PIC_EOI);
    }
}

/// Legacy backend: PIC remap -> PIT -> 8042 keyboard flush -> unmask IRQ0/IRQ1.
fn init_legacy() {
    remap_pic();
    time::init_pit();
    input::init();
    unmask(0); // IRQ0: 8254 PIT
    unmask(1); // IRQ1: PS/2 keyboard
    BACKEND.store(BACKEND_PIC, Ordering::Relaxed);
    kprintln!(
        "[kernel] irq: PIC remapped to 0x20/0x28, PIT {} Hz, unmask IRQ0/IRQ1",
        time::TICK_HZ
    );
}

/// Modern backend: mask 8259 -> LAPIC + IOAPIC -> route ISA IRQ1 -> LAPIC
/// timer -> 8042 keyboard. Returns an error without touching the PIC remap
/// state so the caller can fall back to the legacy backend.
fn try_init_apic(acpi: &AcpiInfo) -> Result<(), &'static str> {
    mask_pic_all();
    let ai = match apic::init(acpi) {
        Ok(ai) => ai,
        Err(e) => {
            apic::shutdown();
            return Err(e);
        }
    };
    // ISA IRQ1 (PS/2 keyboard) -> GSI via MADT ISO (QEMU: GSI1) -> vector 33.
    let gsi = match apic::route_isa_irq(1, VECTOR_KEYBOARD as u8) {
        Ok(gsi) => gsi,
        Err(e) => {
            apic::shutdown();
            return Err(e);
        }
    };
    let timer = match time::init_lapic_timer() {
        Ok(t) => t,
        Err(e) => {
            apic::shutdown();
            return Err(e);
        }
    };
    input::init();
    BACKEND.store(BACKEND_APIC, Ordering::Relaxed);

    kprintln!(
        "[kernel] irq: backend=apic (x2apic={}), LAPIC {:#x} id {}, SVR {:#x} spurious vec {}, 8259 masked",
        u8::from(ai.x2apic),
        ai.lapic_base,
        ai.lapic_id,
        0x100 | ai.spurious_vector as u32,
        ai.spurious_vector
    );
    kprintln!(
        "[kernel] apic: IOAPIC at {:#x}, {} redir entries, GSI{} -> vector 33 (edge, high, dest {})",
        ai.ioapic_addr,
        ai.ioapic_entries,
        gsi,
        ai.lapic_id
    );
    kprintln!(
        "[kernel] apic: LAPIC timer calibrated {} counts/ms via {}, divider 16, periodic {} Hz on vector {}",
        timer.counts_per_ms,
        timer.source,
        time::TICK_HZ,
        apic::TIMER_VECTOR
    );
    Ok(())
}

/// Initialise the interrupt path. Call after `cpu::init` (IDT gates 32..63
/// installed), `acpi::init` (LAPIC/IOAPIC/HPET MMIO mapped, MADT parsed) and
/// `Gfx::new`, with interrupts still disabled.
pub fn init(acpi: &AcpiInfo) {
    let hint = fwcfg::mode_hint();
    match hint {
        Some(h) => kprintln!("[kernel] fw_cfg: irq mode hint \"{}\"", h.as_str()),
        None => kprintln!("[kernel] fw_cfg: no irq mode hint (auto)"),
    }

    let want_apic = match hint {
        Some(ModeHint::Apic) => true,
        Some(ModeHint::Legacy) => false,
        Some(ModeHint::Auto) | None => acpi.can_apic() && cpu::apic_supported(),
    };

    if want_apic {
        match try_init_apic(acpi) {
            Ok(()) => return,
            Err(e) => {
                kprintln!("[kernel] irq: APIC backend unavailable: {}", e);
                if hint == Some(ModeHint::Apic) {
                    // Explicitly requested APIC-only mode: do not silently
                    // fall back to PIC/PIT, the configuration is invalid.
                    cpu::halt_loop();
                }
                // Automatic selection: fall through to the legacy backend.
            }
        }
    }
    init_legacy();
}

/// C entry point called by `irq_common` (vectors 32..63). The frame layout is
/// `ExceptionFrame`: 15 GP registers, vector, dummy error code, then the
/// CPU-pushed RIP/CS/RFLAGS.
#[no_mangle]
pub extern "C" fn irq_dispatch(frame: *mut ExceptionFrame) {
    // SAFETY: `frame` points at the layout built on the interrupted stack.
    let vector = unsafe { (*frame).vector };
    match backend() {
        Backend::Apic => dispatch_apic(vector),
        Backend::Pic => dispatch_pic(vector),
    }
    // Preemption point: the EOI has been sent and IF is still 0 (interrupt
    // gate). If the timer tick asked for a reschedule, switch threads here;
    // the interrupted thread's IRQ frame stays on its own stack.
    crate::thread::preempt_point();
}

/// APIC backend dispatch: the vector identifies the source directly.
fn dispatch_apic(vector: u64) {
    match vector {
        VECTOR_TIMER => {
            time::on_tick();
            apic::eoi();
        }
        VECTOR_KEYBOARD => {
            input::on_irq();
            apic::eoi();
        }
        VECTOR_SPURIOUS => {
            // Spurious LAPIC interrupt: no EOI may be sent.
        }
        v if v >= VECTOR_BASE as u64 && v < (VECTOR_BASE + VECTOR_COUNT) as u64 => {
            let handler = {
                let table = VECTOR_HANDLERS.lock();
                table[v as usize]
            };
            match handler {
                Some(f) => f(),
                None => kprintln!(
                    "[kernel] irq: no handler registered for vector {} (APIC), ignoring",
                    v
                ),
            }
            apic::eoi();
        }
        _ => {
            kprintln!(
                "[kernel] irq: unexpected vector {} (APIC), ignoring",
                vector
            );
            apic::eoi();
        }
    }
}

/// Legacy PIC backend dispatch: vector = 32 + IRQ number.
fn dispatch_pic(vector: u64) {
    if vector < IRQ_BASE || vector >= IRQ_BASE + 16 {
        return;
    }
    let irq = vector - IRQ_BASE;
    match irq {
        0 => {
            time::on_tick();
            pic_eoi(0);
        }
        1 => {
            input::on_irq();
            pic_eoi(1);
        }
        7 => {
            // IRQ7 can be a spurious raise: only acknowledge when the line is
            // actually in service (ISR bit 7 set).
            // SAFETY: port I/O in ring 0.
            unsafe {
                outb(PIC1_CMD, PIC_READ_ISR);
                if inb(PIC1_CMD) & 0x80 != 0 {
                    pic_eoi(7);
                }
            }
        }
        15 => {
            // Spurious IRQ15 still requires an EOI to the master for IRQ2.
            // SAFETY: port I/O in ring 0.
            unsafe {
                outb(PIC2_CMD, PIC_READ_ISR);
                if inb(PIC2_CMD) & 0x80 != 0 {
                    pic_eoi(15);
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
            pic_eoi(irq);
        }
    }
}
