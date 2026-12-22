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

use crate::arch::apic::{self, TimerInfo};
use crate::arch::cpu::outb;
use crate::error::Result;

/// Tick rate both backends are programmed to (PIT divisor 1193 -> 1000 Hz,
/// LAPIC timer calibrated to 1000 interrupts/s).
pub const TICK_HZ: u64 = 1_000;
/// PIT input clock (14.31818 MHz / 12).
const PIT_BASE_HZ: u64 = 1_193_182;
const US_PER_TICK: u64 = 1_000_000 / TICK_HZ;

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
pub fn init_lapic_timer() -> Result<TimerInfo> {
    apic::start_periodic_timer(TICK_HZ)
}

/// Advance the monotonic tick counter once (called from the timer IRQ with
/// IF=0) and return the new tick count. The scheduler hook is invoked by the
/// interrupt layer, keeping the clock free of scheduler dependencies.
#[inline]
pub fn advance_tick() -> u64 {
    TICKS.fetch_add(1, Ordering::Relaxed) + 1
}

/// Ticks elapsed since the PIT was started (1 tick = 1 ms).
#[inline]
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Microseconds since the clock started (1 ms resolution).
#[inline]
pub fn uptime_us() -> u64 {
    ticks() * US_PER_TICK
}

/// Deadline of frame `frame` (1-based) for a fixed 60 Hz cadence, in
/// microseconds since boot. Computed from the frame index rather than by
/// adding a rounded frame period, so rounding error never accumulates (no
/// drift): frame 60 lands exactly on 1_000_000 us.
#[inline]
pub fn frame_deadline_us(frame: u64) -> u64 {
    frame.saturating_mul(1_000_000) / FRAME_HZ
}
