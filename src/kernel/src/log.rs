//! Kernel log base: the single formatting path behind `kprint!`,
//! `kprintln!` and `report!`.
//!
//! This module sits below every other kernel module and depends on `core`
//! only. No layer has to compile against `ui` or `serial` just because it
//! logs: output sinks (`fn(&str)`) are registered by the assembly point
//! (`main.rs`), and the interrupt-disable hooks are injected the same way so
//! `log` does not depend on `arch`.
//!
//! A log call is emitted atomically with respect to interrupts and threads on
//! the single core: the registered guard clears IF, a spin flag serialises
//! writers, the formatted text is fanned out to every registered sink, then
//! the previous IF state is restored. Formatting goes straight to the sinks
//! (`core::fmt::Write`), so nothing is allocated and lines are never
//! truncated by a fixed buffer.
//!
//! Failure semantics: with no sink registered (before `log` is wired up, or
//! if registration failed) lines are dropped; selftest builds count them in
//! [`dropped`] for the boot summary. The write path never panics.

use core::fmt::{self, Write};
#[cfg(feature = "selftest")]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Maximum number of registered output sinks (serial, framebuffer console).
pub const MAX_SINKS: usize = 4;

static SINKS: [AtomicUsize; MAX_SINKS] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
static SINK_COUNT: AtomicUsize = AtomicUsize::new(0);
static SAVE_IRQ: AtomicUsize = AtomicUsize::new(0);
static RESTORE_IRQ: AtomicUsize = AtomicUsize::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "selftest")]
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Register an output sink. Returns false when the sink table is full.
/// Intended to be called during single-threaded boot.
pub fn register_sink(sink: fn(&str)) -> bool {
    let idx = SINK_COUNT.load(Ordering::Acquire);
    if idx >= MAX_SINKS {
        return false;
    }
    SINKS[idx].store(sink as usize, Ordering::Release);
    SINK_COUNT.store(idx + 1, Ordering::Release);
    true
}

/// Inject the architecture critical-section primitives (`arch::cpu::irq_save`
/// / `irq_restore`). Kept as function pointers so `log` never depends on
/// `arch`. Before this is called, log calls run without changing IF (boot is
/// single-threaded with interrupts off at that point).
pub fn set_irq_guard(save: fn() -> bool, restore: fn(bool)) {
    SAVE_IRQ.store(save as usize, Ordering::Release);
    RESTORE_IRQ.store(restore as usize, Ordering::Release);
}

/// Number of log lines dropped because no sink was registered (selftest
/// builds only: production has no consumer for the counter).
#[cfg(feature = "selftest")]
pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// RAII critical section: IF cleared through the registered guard and the
/// writer flag held until drop.
struct EmitGuard {
    was_enabled: bool,
    restore: fn(bool),
}

impl Drop for EmitGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
        (self.restore)(self.was_enabled);
    }
}

fn enter() -> EmitGuard {
    let save = SAVE_IRQ.load(Ordering::Acquire);
    let restore = RESTORE_IRQ.load(Ordering::Acquire);
    let was_enabled = if save != 0 {
        // SAFETY: only `fn() -> bool` pointers are stored in SAVE_IRQ.
        let f: fn() -> bool = unsafe { core::mem::transmute::<usize, fn() -> bool>(save) };
        f()
    } else {
        false
    };
    while BUSY.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let restore = if restore != 0 {
        // SAFETY: only `fn(bool)` pointers are stored in RESTORE_IRQ.
        unsafe { core::mem::transmute::<usize, fn(bool)>(restore) }
    } else {
        fn noop(_: bool) {}
        noop
    };
    EmitGuard {
        was_enabled,
        restore,
    }
}

/// `fmt::Write` adapter that forwards every formatted piece to all sinks.
struct Fanout;

impl Write for Fanout {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let n = SINK_COUNT.load(Ordering::Acquire).min(MAX_SINKS);
        for slot in SINKS.iter().take(n) {
            let raw = slot.load(Ordering::Acquire);
            if raw != 0 {
                // SAFETY: only `fn(&str)` pointers are stored in SINKS.
                let sink: fn(&str) = unsafe { core::mem::transmute::<usize, fn(&str)>(raw) };
                sink(s);
            }
        }
        Ok(())
    }
}

fn emit(args: fmt::Arguments, prefix: &str, suffix: &str) {
    if SINK_COUNT.load(Ordering::Acquire) == 0 {
        #[cfg(feature = "selftest")]
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let _guard = enter();
    let mut out = Fanout;
    // Fanout sinks are `fn(&str)`: they cannot report failure, so the
    // formatting results are structurally infallible.
    let _ = out.write_str(prefix);
    let _ = out.write_fmt(args);
    let _ = out.write_str(suffix);
}

/// Write formatted text without a trailing newline (`kprint!`).
pub fn write_fmt(args: fmt::Arguments) {
    emit(args, "", "");
}

/// Write formatted text followed by a newline (`kprintln!`).
pub fn write_line(args: fmt::Arguments) {
    emit(args, "", "\n");
}

/// Write one machine-readable status line: `[report] key=value` (`report!`).
pub fn report(key: &str, args: fmt::Arguments) {
    write_line(format_args!("[report] {}={}", key, args));
}
