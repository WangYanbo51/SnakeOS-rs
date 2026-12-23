//! Unified monotonic clock and frame pacing with two tick sources:
//!
//! - legacy backend: 8254 PIT (channel 0, mode 3, 1000 Hz) on PIC IRQ0;
//! - modern backend: LAPIC timer (periodic, 1000 Hz) on vector 32, calibrated
//!   against the HPET main counter (or the ACPI PM timer as fallback).
//!
//! Both backends are programmed by `arch::interrupts` (PIC/PIT or
//! LAPIC/IOAPIC) and call a registered timer hook with IF=0, which bumps an
//! `AtomicU64` (`advance_tick`) and hands the new tick count to the scheduler
//! (`thread::on_tick` wakes expired sleepers and accounts the running
//! thread's time slice; no printing, no allocation).
//! `sleep_ticks`/`sleep_ms`/`wait_until_us` block the calling thread on the
//! scheduler's sleep list instead of busy-waiting, so other threads (or the
//! idle thread) run while it waits.

use core::sync::atomic::{AtomicU64, Ordering};

/// Tick rate both backends are programmed to (PIT divisor 1193 -> 1000 Hz,
/// LAPIC timer calibrated to 1000 interrupts/s). Owned by the interrupt layer.
pub use crate::arch::interrupts::TICK_HZ;

const US_PER_TICK: u64 = 1_000_000 / TICK_HZ;

/// Main loop cadence: 60 frames per second.
pub const FRAME_HZ: u64 = 60;

static TICKS: AtomicU64 = AtomicU64::new(0);

/// Advance the monotonic tick counter once (called from the timer hook with
/// IF=0) and return the new tick count. The scheduler is woken by the same
/// hook, keeping the clock free of scheduler dependencies.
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

/// Fallback FAT timestamp: 2024-01-01 09:17:02, used when no usable RTC is
/// present (keeps directory entries deterministic on such systems).
const FALLBACK_FAT_DATE: u16 = 0x5821;
const FALLBACK_FAT_TIME: u16 = 0x4A21;

/// Encode the CMOS RTC wall clock as an MS-DOS FAT `(date, time)` pair.
/// Falls back to the fixed 2024-01-01 09:17:02 stamp when the RTC cannot be
/// read, so callers never fail on missing hardware. Years outside the FAT
/// range (1980..=2107) are clamped.
pub fn fat_now() -> (u16, u16) {
    let Some(dt) = crate::arch::rtc::read_datetime() else {
        return (FALLBACK_FAT_DATE, FALLBACK_FAT_TIME);
    };
    let year = (dt.year as u32).clamp(1980, 2107) - 1980;
    let date = ((year as u16) << 9) | ((dt.month as u16 & 0x0F) << 5) | (dt.day as u16 & 0x1F);
    let time = ((dt.hour as u16 & 0x1F) << 11)
        | ((dt.minute as u16 & 0x3F) << 5)
        | ((dt.second as u16 >> 1) & 0x1F);
    (date, time)
}
