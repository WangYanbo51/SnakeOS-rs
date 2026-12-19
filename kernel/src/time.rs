//! Unified monotonic clock and frame pacing with two tick sources:
//!
//! - legacy backend: 8254 PIT (channel 0, mode 3, 1000 Hz) on PIC IRQ0;
//! - modern backend: LAPIC timer (periodic, 1000 Hz) on vector 32, calibrated
//!   against the HPET main counter (or the ACPI PM timer as fallback).
//!
//! Both backends call `on_tick()` from their interrupt handler, which only
//! bumps an `AtomicU64` (no printing, no allocation). The main loop reads
//! `ticks()`/`uptime_us()` and idles with `sti; hlt` until the next tick
//! instead of spinning on the TSC. The same tick counter backs
//! `sleep_ticks`/`sleep_ms` for later milestones.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::apic::{self, TimerInfo};
use crate::cpu::{self, outb};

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

/// Called from IRQ0 once per tick.
#[inline]
pub fn on_tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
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

/// Block until the next interrupt. Requires IF=1 (otherwise `hlt` would never
/// wake up); callers go through `wait_until_us` which checks.
#[inline]
fn halt_once() {
    // SAFETY: ring-0 instructions. No `nomem` so the compiler treats this as a
    // barrier and re-reads the atomic tick counter on every iteration.
    unsafe {
        core::arch::asm!("sti", "hlt", options(nostack));
    }
}

/// Sleep until the monotonic clock reaches `deadline_us`. Uses `sti; hlt` when
/// interrupts are enabled; falls back to spinning if they are not (the clock
/// would not advance anyway, so this only matters for misuse).
pub fn wait_until_us(deadline_us: u64) {
    loop {
        if uptime_us() >= deadline_us {
            return;
        }
        if cpu::interrupts_enabled() {
            halt_once();
        } else {
            core::hint::spin_loop();
        }
    }
}

/// Busy/idle wait for `n` timer ticks.
#[allow(dead_code)]
pub fn sleep_ticks(n: u64) {
    let start = ticks();
    while ticks().wrapping_sub(start) < n {
        if cpu::interrupts_enabled() {
            halt_once();
        } else {
            core::hint::spin_loop();
        }
    }
}

/// Busy/idle wait for `ms` milliseconds.
#[allow(dead_code)]
pub fn sleep_ms(ms: u64) {
    let deadline = uptime_us().saturating_add(ms.saturating_mul(1_000));
    wait_until_us(deadline);
}

/// Deadline of frame `frame` (1-based) for a fixed 60 Hz cadence, in
/// microseconds since boot. Computed from the frame index rather than by
/// adding a rounded frame period, so rounding error never accumulates (no
/// drift): frame 60 lands exactly on 1_000_000 us.
#[inline]
pub fn frame_deadline_us(frame: u64) -> u64 {
    frame.saturating_mul(1_000_000) / FRAME_HZ
}
