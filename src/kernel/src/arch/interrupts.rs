//! Unified interrupt path with two interchangeable backends:
//!
//! - **Legacy (`Backend::Pic`)**: 8259A PIC pair remapped to vectors 32..47
//!   (master 0x20/0x21, slave 0xA0/0xA1). IRQ0 -> vector 32 (PIT tick),
//!   IRQ1 -> vector 33 (PS/2 keyboard), IRQ12 -> vector 44 (PS/2 mouse); the
//!   rest stay masked.
//! - **Modern (`Backend::Apic`)**: LAPIC + IOAPIC. The 8259 lines are masked
//!   (never remapped), the LAPIC timer runs on vector 32, the PS/2 keyboard
//!   arrives from IOAPIC GSI1 (resolved through the MADT ISO table) on
//!   vector 33 and the PS/2 mouse from GSI12 on vector 34. Vector 47 is the
//!   LAPIC spurious vector and needs no EOI.
//!
//! Selection order in `init()`: the explicit `BootConfig::irq_mode` field
//! (`IRQ_MODE_LEGACY` / `IRQ_MODE_APIC` / `IRQ_MODE_AUTO`). In automatic mode
//! the kernel picks APIC when CPUID and ACPI MADT advertise a usable mapped
//! LAPIC + IOAPIC, otherwise it stays on the PIC/PIT compatibility path.
//!
//! Both backends share the IDT gates 32..63 and the `irq_dispatch` entry
//! point; the stubs in `cpu.rs` save the full register + FPU state and
//! handlers must not draw, print or allocate. Vectors 48..=63 form the
//! device/MSI pool: this module owns both the allocation bitmap and the
//! handler table, and drivers take a vector with `alloc_vector_with_handler`
//! / give it back with `free_vector_with_handler`. The IDT gates 48..63 are
//! installed by `cpu::init` next to the legacy lines.
//!
//! Dispatch is registration-only: the timer tick, PS/2 keyboard/mouse lines
//! and the IRQ-exit preemption point are hooks registered by the assembly
//! point (`main.rs`) via `set_timer_hook` / `set_keyboard_handler` /
//! `set_mouse_handler` / `set_preempt_hook`. `arch` only owns the interrupt
//! controllers, the vector pool and EOI; it does not reference `input` or
//! `task`. Unhandled vectors are counted (never printed from an ISR) and can
//! be inspected through `unhandled_irqs` / `last_unhandled_vector`.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};

use crate::arch::acpi::AcpiInfo;
use crate::arch::apic;
use crate::arch::cpu::{self, inb, outb, ExceptionFrame};
use crate::error::{Error, Result};
use crate::kprintln;

/// Tick rate both backends are programmed to (PIT divisor 1193 -> 1000 Hz,
/// LAPIC timer calibrated to 1000 interrupts/s). The monotonic clock in
/// `task::time` shares this constant.
pub const TICK_HZ: u64 = 1_000;
/// PIT input clock (14.31818 MHz / 12).
const PIT_BASE_HZ: u64 = 1_193_182;
const PIT_CH0: u16 = 0x40;
const PIT_CMD: u16 = 0x43;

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
const VECTOR_MOUSE: u64 = 34;
const VECTOR_SPURIOUS: u64 = apic::SPURIOUS_VECTOR as u64;

/// First vector of the device/MSI pool (48..=63). Vectors 32/33/34 belong to
/// the timer, keyboard and mouse, 47 is the LAPIC spurious vector.
pub const VECTOR_BASE: u8 = 48;
/// Number of vectors in the device/MSI pool (48..=63).
pub const VECTOR_COUNT: u8 = 16;

/// Small IRQ-safe lock owned by `arch` (the task layer's `SpinLock` tracks
/// scheduler lock depth, which is an upper-layer concern). Interrupts are
/// disabled for the critical section; on a single core contention cannot
/// happen, the flag only documents the exclusion.
struct IrqLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: the value is only reachable through a guard that holds IF=0 and the
// lock flag.
unsafe impl<T> Sync for IrqLock<T> {}

impl<T> IrqLock<T> {
    const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    fn lock(&self) -> IrqLockGuard<'_, T> {
        let was_enabled = cpu::irq_save();
        while self.locked.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        IrqLockGuard {
            lock: self,
            was_enabled,
        }
    }
}

struct IrqLockGuard<'a, T> {
    lock: &'a IrqLock<T>,
    was_enabled: bool,
}

impl<T> Deref for IrqLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: lock flag held with IF=0.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for IrqLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: lock flag held with IF=0.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for IrqLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        cpu::irq_restore(self.was_enabled);
    }
}

/// Device handlers indexed by vector number; only 48..=63 are ever populated.
static VECTOR_HANDLERS: IrqLock<[Option<fn()>; 64]> = IrqLock::new([None; 64]);
/// Bit `i` set = vector `VECTOR_BASE + i` is allocated (owned by `interrupts`,
/// never by drivers or the device model).
static VECTOR_BITS: IrqLock<u16> = IrqLock::new(0);

// Registered consumers (0 = not registered yet). `arch` never names `input`
// or `task`; the assembly point wires them in before interrupts are enabled.
static TIMER_HOOK: AtomicUsize = AtomicUsize::new(0);
static KEYBOARD_HANDLER: AtomicUsize = AtomicUsize::new(0);
static MOUSE_HANDLER: AtomicUsize = AtomicUsize::new(0);
static PREEMPT_HOOK: AtomicUsize = AtomicUsize::new(0);
/// Unexpected / unhandled vectors seen by the ISR (no printing in ISR).
static UNHANDLED_IRQS: AtomicU32 = AtomicU32::new(0);
static LAST_UNHANDLED: AtomicU64 = AtomicU64::new(0);

fn register_hook(slot: &AtomicUsize, hook: fn(), conflict: &'static str) -> Result<()> {
    slot.compare_exchange(0, hook as usize, Ordering::AcqRel, Ordering::Acquire)
        .map(|_| ())
        .map_err(|_| Error::conflict(conflict))
}

/// Register the timer tick hook (called on vector 32 / IRQ0 before EOI).
pub fn set_timer_hook(hook: fn()) -> Result<()> {
    register_hook(&TIMER_HOOK, hook, "irq: timer hook already registered")
}

/// Register the PS/2 keyboard handler (vector 33 on APIC, IRQ1 on PIC).
pub fn set_keyboard_handler(handler: fn()) -> Result<()> {
    register_hook(
        &KEYBOARD_HANDLER,
        handler,
        "irq: keyboard handler already registered",
    )
}

/// Register the PS/2 mouse handler (vector 34 on APIC, IRQ12 on PIC).
pub fn set_mouse_handler(handler: fn()) -> Result<()> {
    register_hook(
        &MOUSE_HANDLER,
        handler,
        "irq: mouse handler already registered",
    )
}

/// Register the hook run at the end of every IRQ (after EOI, IF=0), used by
/// the scheduler as its preemption point.
pub fn set_preempt_hook(hook: fn()) -> Result<()> {
    register_hook(&PREEMPT_HOOK, hook, "irq: preempt hook already registered")
}

#[inline]
fn call_hook(slot: &AtomicUsize) {
    let raw = slot.load(Ordering::Acquire);
    if raw != 0 {
        // SAFETY: slots only ever receive `fn()` pointers from the setters.
        let hook: fn() = unsafe { core::mem::transmute::<usize, fn()>(raw) };
        hook();
    }
}

#[inline]
fn note_unhandled(vector: u64) {
    UNHANDLED_IRQS.fetch_add(1, Ordering::Relaxed);
    LAST_UNHANDLED.store(vector, Ordering::Relaxed);
}

/// Number of unexpected or unhandled interrupt vectors seen so far.
#[cfg(feature = "selftest")]
pub fn unhandled_irqs() -> u32 {
    UNHANDLED_IRQS.load(Ordering::Relaxed)
}

/// Vector of the most recent unexpected/unhandled interrupt.
#[cfg(feature = "selftest")]
pub fn last_unhandled_vector() -> u64 {
    LAST_UNHANDLED.load(Ordering::Relaxed)
}

/// Requested interrupt backend, carried in `BootConfig::irq_mode`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModeHint {
    Auto,
    Legacy,
    Apic,
}

impl ModeHint {
    pub fn from_boot(value: u32) -> Self {
        match value {
            boot_abi::IRQ_MODE_LEGACY => Self::Legacy,
            boot_abi::IRQ_MODE_APIC => Self::Apic,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Legacy => "legacy",
            Self::Apic => "apic",
        }
    }
}

/// Allocate one vector from the shared device/MSI pool (48..=63).
pub fn alloc_vector() -> Result<u8> {
    let mut bits = VECTOR_BITS.lock();
    for i in 0..VECTOR_COUNT {
        let mask = 1u16 << i;
        if *bits & mask == 0 {
            *bits |= mask;
            return Ok(VECTOR_BASE + i);
        }
    }
    Err(Error::exhausted("irq: vector pool exhausted (48..63 all in use)"))
}

/// Return a vector to the pool.
pub fn free_vector(vector: u8) -> Result<()> {
    if vector < VECTOR_BASE || vector >= VECTOR_BASE + VECTOR_COUNT {
        return Err(Error::invalid("irq: vector outside device pool 48..63"));
    }
    let mut bits = VECTOR_BITS.lock();
    let mask = 1u16 << (vector - VECTOR_BASE);
    if *bits & mask == 0 {
        return Err(Error::invalid("irq: vector was not allocated"));
    }
    *bits &= !mask;
    Ok(())
}

/// Number of vectors currently allocated from the pool.
pub fn vectors_in_use() -> u32 {
    VECTOR_BITS.lock().count_ones()
}

/// Register a device interrupt handler for `vector` (48..=63).
pub fn register_vector(vector: u8, handler: fn()) -> Result<()> {
    if vector < VECTOR_BASE || vector >= VECTOR_BASE + VECTOR_COUNT {
        return Err(Error::invalid("irq: vector outside device pool 48..63"));
    }
    let mut table = VECTOR_HANDLERS.lock();
    if table[vector as usize].is_some() {
        return Err(Error::conflict("irq: vector already registered"));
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
#[cfg(feature = "selftest")]
pub fn vector_registered(vector: u8) -> bool {
    if vector < VECTOR_BASE || vector >= VECTOR_BASE + VECTOR_COUNT {
        return false;
    }
    let table = VECTOR_HANDLERS.lock();
    table[vector as usize].is_some()
}

/// Allocate a vector and register its handler as one atomic ownership step.
pub fn alloc_vector_with_handler(handler: fn()) -> Result<u8> {
    let vector = alloc_vector()?;
    if let Err(e) = register_vector(vector, handler) {
        let _ = free_vector(vector);
        return Err(e);
    }
    Ok(vector)
}

/// Unregister the handler and return the vector to the pool.
pub fn free_vector_with_handler(vector: u8) -> Result<()> {
    let had_handler = unregister_vector(vector);
    free_vector(vector)?;
    if !had_handler {
        return Err(Error::missing("irq: vector had no registered handler"));
    }
    Ok(())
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

/// Program PIT channel 0 in mode 3 (square wave) at [`TICK_HZ`]. IRQ0 must be
/// unmasked on the PIC for ticks to arrive; interrupts may still be disabled
/// here because the pending IRQ stays latched until `sti`.
fn init_pit() {
    let divisor = (PIT_BASE_HZ + TICK_HZ / 2) / TICK_HZ;
    // SAFETY: port I/O in ring 0 during single-threaded init.
    unsafe {
        outb(PIT_CMD, 0x36); // channel 0, lobyte/hibyte, mode 3, binary
        outb(PIT_CH0, (divisor & 0xFF) as u8);
        outb(PIT_CH0, ((divisor >> 8) & 0xFF) as u8);
    }
}

/// Legacy backend: PIC remap -> PIT -> unmask IRQ0 (+ IRQ1/IRQ12 when PS/2
/// is enabled).
fn init_legacy(ps2: bool) {
    remap_pic();
    init_pit();
    unmask(0); // IRQ0: 8254 PIT
    if ps2 {
        unmask(1); // IRQ1: PS/2 keyboard
        unmask(12); // IRQ12: PS/2 mouse
    }
    BACKEND.store(BACKEND_PIC, Ordering::Relaxed);
    if ps2 {
        kprintln!(
            "[kernel] irq: PIC remapped to 0x20/0x28, PIT {} Hz, unmask IRQ0/IRQ1/IRQ12",
            TICK_HZ
        );
    } else {
        kprintln!(
            "[kernel] irq: PIC remapped to 0x20/0x28, PIT {} Hz, unmask IRQ0 (PS/2 disabled)",
            TICK_HZ
        );
    }
    crate::report!("irq.backend", "pic");
    crate::report!("irq.pic_remap", "1");
    crate::report!("irq.pit_hz", "{}", TICK_HZ);
}

/// Modern backend: mask 8259 -> LAPIC + IOAPIC -> route ISA IRQ1/IRQ12 (when
/// PS/2 is enabled) -> LAPIC timer -> 8042 keyboard. Returns an error without
/// touching the PIC remap state so the caller can fall back to the legacy
/// backend.
fn try_init_apic(acpi: &AcpiInfo, ps2: bool) -> Result<()> {
    mask_pic_all();
    let ai = match apic::init(acpi) {
        Ok(ai) => ai,
        Err(e) => {
            apic::shutdown();
            return Err(e);
        }
    };
    // ISA IRQ1 (PS/2 keyboard) -> GSI via MADT ISO (QEMU: GSI1) -> vector 33;
    // ISA IRQ12 (PS/2 mouse) -> GSI12 -> vector 34. With PS/2 disabled neither
    // line is routed, so the IOAPIC entries stay masked.
    let (gsi, gsi_mouse) = if ps2 {
        let gsi = match apic::route_isa_irq(acpi, 1, VECTOR_KEYBOARD as u8) {
            Ok(gsi) => gsi,
            Err(e) => {
                apic::shutdown();
                return Err(e);
            }
        };
        let gsi_mouse = match apic::route_isa_irq(acpi, 12, VECTOR_MOUSE as u8) {
            Ok(gsi) => gsi,
            Err(e) => {
                apic::shutdown();
                return Err(e);
            }
        };
        (Some(gsi), Some(gsi_mouse))
    } else {
        (None, None)
    };
    let timer = match apic::start_periodic_timer(acpi, TICK_HZ) {
        Ok(t) => t,
        Err(e) => {
            apic::shutdown();
            return Err(e);
        }
    };
    BACKEND.store(BACKEND_APIC, Ordering::Relaxed);

    kprintln!(
        "[kernel] irq: backend=apic (x2apic={}), LAPIC {:#x} id {}, SVR {:#x} spurious vec {}, 8259 masked",
        u8::from(ai.x2apic),
        ai.lapic_base,
        ai.lapic_id,
        0x100 | ai.spurious_vector as u32,
        ai.spurious_vector
    );
    match (gsi, gsi_mouse) {
        (Some(gsi), Some(gsi_mouse)) => kprintln!(
            "[kernel] apic: IOAPIC at {:#x}, {} redir entries, GSI{} -> vector 33 (edge, high, dest {}), GSI{} -> vector 34 (mouse)",
            ai.ioapic_addr,
            ai.ioapic_entries,
            gsi,
            ai.lapic_id,
            gsi_mouse
        ),
        _ => kprintln!(
            "[kernel] apic: IOAPIC at {:#x}, {} redir entries, PS/2 disabled (GSI1/GSI12 not routed)",
            ai.ioapic_addr,
            ai.ioapic_entries
        ),
    }
    kprintln!(
        "[kernel] apic: LAPIC timer calibrated {} counts/ms via {}, divider 16, periodic {} Hz on vector {}",
        timer.counts_per_ms,
        timer.source,
        TICK_HZ,
        apic::TIMER_VECTOR
    );
    crate::report!("irq.backend", "apic");
    crate::report!("irq.x2apic", "{}", u8::from(ai.x2apic));
    crate::report!("irq.lapic_base", "{:#x}", ai.lapic_base);
    crate::report!("irq.lapic_id", "{}", ai.lapic_id);
    crate::report!("irq.ioapic_addr", "{:#x}", ai.ioapic_addr);
    crate::report!("irq.ioapic_entries", "{}", ai.ioapic_entries);
    crate::report!("irq.spurious_vec", "{}", ai.spurious_vector);
    if let (Some(gsi), Some(gsi_mouse)) = (gsi, gsi_mouse) {
        crate::report!("irq.gsi_kbd", "{}", gsi);
        crate::report!("irq.gsi_mouse", "{}", gsi_mouse);
    }
    crate::report!("irq.timer_counts_per_ms", "{}", timer.counts_per_ms);
    crate::report!("irq.timer_source", "{}", timer.source);
    crate::report!("irq.timer_hz", "{}", TICK_HZ);
    Ok(())
}

/// Initialise the interrupt path. Call after `cpu::init` (IDT gates 32..63
/// installed), `acpi::init` (LAPIC/IOAPIC/HPET MMIO mapped, MADT parsed) and
/// `Gfx::new`, with interrupts still disabled. `ps2` comes from
/// `BootConfig::ps2_mode`; when false the 8042 is never touched and the PS/2
/// IRQ lines are left masked/unrouted (USB HID input is unaffected).
pub fn init(acpi: &AcpiInfo, hint: ModeHint, ps2: bool) {
    kprintln!(
        "[kernel] irq: requested backend hint \"{}\", ps2 {}",
        hint.as_str(),
        if ps2 { "enabled" } else { "disabled" }
    );
    crate::report!("irq.mode", "{}", hint.as_str());

    let want_apic = match hint {
        ModeHint::Apic => true,
        ModeHint::Legacy => false,
        ModeHint::Auto => acpi.can_apic() && cpu::apic_supported(),
    };

    if want_apic {
        match try_init_apic(acpi, ps2) {
            Ok(()) => return,
            Err(e) => {
                kprintln!("[kernel] irq: APIC backend unavailable: {}", e);
                if hint == ModeHint::Apic {
                    // Explicitly requested APIC-only mode: do not silently
                    // fall back to PIC/PIT, the configuration is invalid.
                    cpu::halt_loop();
                }
                // Automatic selection: fall through to the legacy backend.
            }
        }
    }
    init_legacy(ps2);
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
    // gate). If the timer tick asked for a reschedule, the scheduler hook
    // switches threads here; the interrupted thread's IRQ frame stays on its
    // own stack.
    call_hook(&PREEMPT_HOOK);
}

/// APIC backend dispatch: the vector identifies the source directly.
fn dispatch_apic(vector: u64) {
    match vector {
        VECTOR_TIMER => {
            call_hook(&TIMER_HOOK);
            apic::eoi();
        }
        VECTOR_KEYBOARD => {
            call_hook(&KEYBOARD_HANDLER);
            apic::eoi();
        }
        VECTOR_MOUSE => {
            call_hook(&MOUSE_HANDLER);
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
                None => note_unhandled(v),
            }
            apic::eoi();
        }
        _ => {
            note_unhandled(vector);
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
            call_hook(&TIMER_HOOK);
            pic_eoi(0);
        }
        1 => {
            call_hook(&KEYBOARD_HANDLER);
            pic_eoi(1);
        }
        12 => {
            call_hook(&MOUSE_HANDLER);
            pic_eoi(12);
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
            // Unexpected vector: count it, mask the line, acknowledge. No
            // printing from interrupt context (C-LAYER-3).
            note_unhandled(vector);
            mask(irq);
            pic_eoi(irq);
        }
    }
}


/// Development-only invariants of the interrupt layer: the vector pool and
/// handler registry are one ownership step (`alloc_vector_with_handler` /
/// `free_vector_with_handler`), out-of-range and duplicate operations are
/// rejected, and nothing leaks.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    fn selftest_handler() {}

    let base = vectors_in_use();
    if base != 0 {
        return Err(Error::corrupt("irq selftest: vector pool not empty before selftest"));
    }
    let mut got = [0u8; VECTOR_COUNT as usize];
    for slot in got.iter_mut() {
        *slot = alloc_vector_with_handler(selftest_handler)?;
    }
    if got[0] != VECTOR_BASE || got[got.len() - 1] != VECTOR_BASE + VECTOR_COUNT - 1 {
        return Err(Error::corrupt("irq selftest: vector pool range wrong"));
    }
    for w in got.windows(2) {
        if w[1] != w[0] + 1 {
            return Err(Error::corrupt("irq selftest: vector pool not sequential"));
        }
    }
    if alloc_vector_with_handler(selftest_handler).is_ok() {
        return Err(Error::corrupt("irq selftest: exhausted pool still allocated"));
    }
    for v in got.iter() {
        if !vector_registered(*v) {
            return Err(Error::missing("irq selftest: allocated vector has no handler"));
        }
    }
    if free_vector_with_handler(VECTOR_BASE - 1).is_ok()
        || free_vector_with_handler(VECTOR_BASE + VECTOR_COUNT).is_ok()
        || register_vector(VECTOR_BASE - 1, selftest_handler).is_ok()
        || register_vector(VECTOR_BASE + VECTOR_COUNT, selftest_handler).is_ok()
    {
        return Err(Error::corrupt("irq selftest: out-of-range vector accepted"));
    }
    if register_vector(got[0], selftest_handler).is_ok() {
        return Err(Error::corrupt("irq selftest: duplicate registration accepted"));
    }
    free_vector_with_handler(got[0])?;
    if vectors_in_use() != VECTOR_COUNT as u32 - 1 {
        return Err(Error::corrupt("irq selftest: free did not return the vector"));
    }
    if vector_registered(got[0]) || free_vector_with_handler(got[0]).is_ok() {
        return Err(Error::corrupt("irq selftest: double free accepted or handler left behind"));
    }
    for v in got.iter().skip(1) {
        free_vector_with_handler(*v)?;
    }
    if vectors_in_use() != base {
        return Err(Error::corrupt("irq selftest: vector pool leaked"));
    }
    if vector_registered(VECTOR_BASE) || unregister_vector(VECTOR_BASE) {
        return Err(Error::corrupt("irq selftest: stray handler after free"));
    }

    crate::report!("irq.selftest", "ok");
    crate::report!("irq.vectors", "ok");
    crate::report!("irq.vector_base", "{}", VECTOR_BASE);
    crate::report!("irq.vector_count", "{}", VECTOR_COUNT);
    crate::report!("irq.unhandled", "{}", unhandled_irqs());
    if unhandled_irqs() != 0 {
        crate::report!("irq.last_unhandled_vector", "{}", last_unhandled_vector());
    }
    Ok(())
}
