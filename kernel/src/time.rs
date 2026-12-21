//! Unified monotonic clock and frame pacing with two tick sources:
//!
//! - legacy backend: 8254 PIT (channel 0, mode 3, 1000 Hz) on PIC IRQ0;
//! - modern backend: LAPIC timer (periodic, 1000 Hz) on vector 32, calibrated
//!   against the HPET main counter (or the ACPI PM timer as fallback).
//!
//! Both backends call `on_tick()` from their interrupt handler, which bumps an
//! `AtomicU64` and hands the new tick count to the scheduler (`thread::on_tick`
//! wakes expired sleepers and accounts the running thread's time slice; no
//! printing, no allocation). `sleep_ticks`/`sleep_ms`/`wait_until_us` block the
//! calling thread on the scheduler's sleep list instead of busy-waiting, so
//! other threads (or the idle thread) run while it waits.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::apic::{self, TimerInfo};
use crate::cpu::outb;
use crate::thread;

/// Tick rate both backends are programmed to (PIT divisor 1193 -> 1000 Hz,
/// LAPIC timer calibrated to 1000 interrupts/s).
pub const TICK_HZ: u64 = 1_000;
/// PIT input clock (14.31818 MHz / 12).
const PIT_BASE_HZ: u64 = 1_193_182;
const US_PER_TICK: u64 = 1_000_000 / TICK_HZ;
const MS_PER_TICK: u64 = 1_000 / TICK_HZ;

/// Main loop cadence: 60 frames per second.
pub const FRAME_HZ: u64 = 60;

const PIT_CH0: u16 = 0x40;
const PIT_CMD: u16 = 0x43;

static TICKS: AtomicU64 = AtomicU64::new(0);

/// Program PIT channel 0 in mode 3 (square wave) at `TICK_HZ`. IRQ0 must be
/// unmasked on the PIC for ticks to arrive; interrupts may still be disabled
/// here because the pending IRQ stays latched until `sti`.
pub fn init_pit() {
    let divisor = (PIT_BASE_HZ + TICK_HZ / 2) / TICK_HZ;
    // SAFETY: port I/O in ring 0 during single-threaded init.
    unsafe {
        outb(PIT_CMD, 0x36); // channel 0, lobyte/hibyte, mode 3, binary
        outb(PIT_CH0, (divisor & 0xFF) as u8);
        outb(PIT_CH0, ((divisor >> 8) & 0xFF) as u8);
    }
}

/// Start the LAPIC timer in periodic mode at `TICK_HZ`. Calibration and
/// programming live in `apic.rs`; this is the clock abstraction's entry point.
pub fn init_lapic_timer() -> Result<TimerInfo, &'static str> {
    apic::start_periodic_timer(TICK_HZ)
}

/// Called from the timer IRQ once per tick (IF=0).
#[inline]
pub fn on_tick() {
    let now = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    thread::on_tick(now);
}

/// Ticks elapsed since the PIT was started (1 tick = 1 ms).
#[inline]
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Milliseconds since the PIT was started.
#[inline]
#[allow(dead_code)]
pub fn millis() -> u64 {
    ticks() * MS_PER_TICK
}

/// Microseconds since the PIT was started (1 ms resolution).
#[inline]
pub fn uptime_us() -> u64 {
    ticks() * US_PER_TICK
}

/// Sleep until the monotonic clock reaches `deadline_us`. The calling thread
/// blocks on the scheduler's sleep list (the timer IRQ wakes it) and yields
/// the CPU to other threads or the idle thread meanwhile. Must be called from
/// a thread context with interrupts enabled (after `thread::init`).
pub fn wait_until_us(deadline_us: u64) {
    loop {
        if uptime_us() >= deadline_us {
            return;
        }
        let wake_tick = (deadline_us + US_PER_TICK - 1) / US_PER_TICK;
        thread::block_until_tick(wake_tick);
    }
}

/// Block the calling thread for `n` timer ticks (1 tick = 1 ms). Other
/// runnable threads and the idle thread run while it sleeps.
pub fn sleep_ticks(n: u64) {
    if n == 0 {
        return;
    }
    let wake = ticks().saturating_add(n);
    thread::block_until_tick(wake);
}

/// Block the calling thread for `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    let n = (ms + MS_PER_TICK - 1) / MS_PER_TICK;
    sleep_ticks(n);
}

/// Deadline of frame `frame` (1-based) for a fixed 60 Hz cadence, in
/// microseconds since boot. Computed from the frame index rather than by
/// adding a rounded frame period, so rounding error never accumulates (no
/// drift): frame 60 lands exactly on 1_000_000 us.
#[inline]
pub fn frame_deadline_us(frame: u64) -> u64 {
    frame.saturating_mul(1_000_000) / FRAME_HZ
}
