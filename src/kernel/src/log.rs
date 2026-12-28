//! Kernel log base: the single formatting path behind `kprint!`,
//! `kprintln!` and `report!`, plus the static log ring (`dmesg` stage 1).
//!
//! This module sits below every other kernel module and depends on `core`
//! only. No layer has to compile against `ui` or `serial` just because it
//! logs: output sinks (`fn(&str)`) are registered by the assembly point
//! (`main.rs`), and the interrupt-disable hooks are injected the same way so
//! `log` does not depend on `arch`.
//!
//! A log call is emitted atomically with respect to interrupts and threads on
//! the single core: the registered guard clears IF, a spin flag serialises
//! writers, the formatted text is fanned out to every registered sink and
//! appended to a static byte ring, then the previous IF state is restored.
//! Formatting goes straight to the sinks (`core::fmt::Write`), so nothing is
//! allocated and lines are never truncated by a fixed buffer.
//!
//! The ring keeps the most recent [`RING_SIZE`] bytes of formatted log
//! output (no allocation; the oldest bytes are overwritten and counted in
//! [`RingStats::lost`]). Consumers replay it oldest-to-newest with
//! [`replay`]: the framebuffer console rebuilds its grid from it on `attach`
//! and `show` (F1 in the diagnostic console), so the console keeps no duplicate history.
//!
//! Failure semantics: with no sink registered (before `log` is wired up, or
//! if registration failed) lines are still recorded in the ring but counted
//! as dropped in [`dropped`] for the boot summary. The write path never
//! panics.

mod kmsg;
use core::cell::UnsafeCell;
use core::fmt::{self, Write};
#[cfg(feature = "selftest")]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Maximum number of registered output sinks (serial, framebuffer console).
pub const MAX_SINKS: usize = 4;

/// Size of the static log ring in bytes (power of two, no allocation).
pub const RING_SIZE: usize = 32 * 1024;

const _: () = assert!(RING_SIZE.is_power_of_two());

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

/// Static byte ring holding the most recent formatted log output.
struct Ring {
    history: kmsg::History<RING_SIZE>,
    // Keep both zero-filled rings in BSS until boot supplies the clock.
    clock: Option<fn() -> u64>,
    buf: [u8; RING_SIZE],
    /// Index of the oldest valid byte.
    head: usize,
    /// Number of valid bytes (`<= RING_SIZE`).
    len: usize,
    /// Number of oldest bytes overwritten because the ring was full.
    lost: u64,
}

impl Ring {
    const fn new() -> Self {
        Self {
            history: kmsg::History::new(),
            clock: None,
            buf: [0; RING_SIZE],
            head: 0,
            len: 0,
            lost: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.len == RING_SIZE {
                self.head = (self.head + 1) & (RING_SIZE - 1);
                self.len -= 1;
                self.lost += 1;
            }
            let idx = (self.head + self.len) & (RING_SIZE - 1);
            self.buf[idx] = b;
            self.len += 1;
        }
    }
}

struct RingCell(UnsafeCell<Ring>);

// SAFETY: every access to the inner `Ring` happens inside `enter()` (IF=0
// plus the `BUSY` writer flag), which serialises all readers and writers on
// the single core. `replay`'s callback must not re-enter the log layer.
unsafe impl Sync for RingCell {}

static RING: RingCell = RingCell(UnsafeCell::new(Ring::new()));

/// Snapshot of the static log ring (selftest builds only: production has no
/// consumer for the counters).
#[cfg(feature = "selftest")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingStats {
    pub capacity: usize,
    /// Bytes currently replayable from the ring.
    pub bytes: usize,
    /// Oldest bytes overwritten because the ring was full.
    pub lost: u64,
}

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

/// `fmt::Write` adapter that appends to the log ring and forwards every
/// formatted piece to all sinks.
struct Fanout<'a>(&'a mut Ring);

impl Write for Fanout<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.history.write_str(s)?;
        self.raw(s);
        Ok(())
    }
}

impl Fanout<'_> {
    fn raw(&mut self, s: &str) {
        self.0.push(s.as_bytes());
        let n = SINK_COUNT.load(Ordering::Acquire).min(MAX_SINKS);
        for slot in SINKS.iter().take(n) {
            let raw = slot.load(Ordering::Acquire);
            if raw != 0 {
                // SAFETY: only `fn(&str)` pointers are stored in SINKS.
                let sink: fn(&str) = unsafe { core::mem::transmute::<usize, fn(&str)>(raw) };
                sink(s);
            }
        }
    }
}

/// The callback must be lock-free and must never log.
pub(crate) fn set_clock(clock: fn() -> u64) {
    let _guard = enter();
    // SAFETY: all accesses to RING are serialized by enter().
    unsafe { (*RING.0.get()).clock = Some(clock) };
}

pub(crate) fn bounds() -> (u64, u64) {
    let _guard = enter();
    // SAFETY: serialized by enter().
    unsafe { (*RING.0.get()).history.bounds() }
}

pub(crate) fn read(offset: u64, limit: u64, out: &mut [u8]) -> Result<usize, u64> {
    let _guard = enter();
    // SAFETY: serialized by enter(). The caller supplies a kernel buffer.
    unsafe { (*RING.0.get()).history.read(offset, limit, out) }
}

#[cfg(feature = "selftest")]
pub(crate) fn check_history() {
    kmsg::selftest()
}

#[derive(Clone, Copy)]
pub(crate) enum Level {
    Info,
    Warn,
    Error,
}

pub(crate) fn emit(source: &str, level: Level, args: fmt::Arguments, newline: bool) {
    let _guard = enter();
    #[cfg(feature = "selftest")]
    if SINK_COUNT.load(Ordering::Acquire) == 0 {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: enter() excludes other log readers and writers until return.
    let ring = unsafe { &mut *RING.0.get() };
    let ms = ring.clock.map_or(0, |clock| clock() / 1000);
    let tag = match level {
        Level::Info => "info",
        Level::Warn => "warn",
        Level::Error => "error",
    };
    let source = source.split_once("::").map_or(source, |(_, name)| name);
    let _ = write!(
        ring.history,
        "{tag} [{}.{:03}] {source}: ",
        ms / 1000,
        ms % 1000
    );
    let mut out = Fanout(ring);
    let _ = out.write_fmt(args);
    out.0.history.finish();
    if newline {
        out.raw("\n")
    }
}

/// Replay the log ring oldest-to-newest as raw byte chunks under the log
/// critical section (IF=0), so the ring cannot change while the callback
/// runs. The callback must not call back into the log layer.
pub fn replay<F: FnMut(&[u8])>(mut f: F) {
    let _guard = enter();
    // SAFETY: serialized by `enter()`; the callback cannot log.
    let ring = unsafe { &*RING.0.get() };
    if ring.len == 0 {
        return;
    }
    let first = ring.len.min(RING_SIZE - ring.head);
    f(&ring.buf[ring.head..ring.head + first]);
    let rest = ring.len - first;
    if rest > 0 {
        f(&ring.buf[..rest]);
    }
}

/// Current ring occupancy and overflow accounting.
#[cfg(feature = "selftest")]
pub fn ring_stats() -> RingStats {
    let _guard = enter();
    // SAFETY: serialized by `enter()`.
    let ring = unsafe { &*RING.0.get() };
    RingStats {
        capacity: RING_SIZE,
        bytes: ring.len,
        lost: ring.lost,
    }
}
