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
//!
//! Wall-clock time is separate from the monotonic tick counter: `wall_now`
//! calls the RTC reader injected at boot (`drivers::rtc::read_datetime` via
//! `set_wall_clock`, keeping `task` independent of `drivers`) and returns
//! `None` when no reader is registered or the hardware is unreadable.
//! Callers decide the fallback (`fat_now` uses a fixed deterministic stamp;
//! stage 7 syscalls surface an error).

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::sync::IrqLock;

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

/// Wall-clock value read from the platform RTC (local time, as firmware
/// leaves it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WallClock {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// ABI realtime treats the platform RTC as UTC.
pub(crate) fn unix_seconds() -> Option<i64> {
    let dt = wall_now()?;
    let y = i64::from(dt.year);
    let leap = |year: i64| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let before = |year: i64| {
        let n = year - 1;
        365 * n + n / 4 - n / 100 + n / 400
    };
    let mut months = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if leap(y) {
        months[1] = 29;
    }
    let m = usize::from(dt.month.checked_sub(1)?);
    if y < 1970
        || dt.day == 0
        || dt.day > *months.get(m)?
        || dt.hour > 23
        || dt.minute > 59
        || dt.second > 59
    {
        return None;
    }
    let days = before(y) - before(1970)
        + months[..m].iter().copied().map(i64::from).sum::<i64>()
        + i64::from(dt.day)
        - 1;
    Some(
        days * 86400 + i64::from(dt.hour) * 3600 + i64::from(dt.minute) * 60 + i64::from(dt.second),
    )
}

type WallClockReader = fn() -> Option<WallClock>;

/// Injected wall-clock reader (`drivers::rtc::read_datetime`). Kept as a
/// function pointer so `task` never depends on `drivers`; the boot
/// orchestration context registers it before any consumer runs.
static WALL_CLOCK: IrqLock<Option<WallClockReader>> = IrqLock::new(None);

/// Register the platform wall-clock reader (called once from `BootContext`).
pub fn set_wall_clock(reader: WallClockReader) {
    *WALL_CLOCK.lock() = Some(reader);
}

/// Read the current wall-clock time from the platform RTC.
///
/// Returns `None` when no reader was registered, the RTC is absent, wedged
/// or returns out-of-range fields; the monotonic clock (`ticks`/`uptime_us`)
/// is independent and never fails. Callers choose the fallback policy:
/// `fat_now` keeps a fixed stamp, while stage 7 syscalls report an error to
/// user space.
pub fn wall_now() -> Option<WallClock> {
    let reader = *WALL_CLOCK.lock();
    reader?()
}

/// Fallback FAT timestamp: 2024-01-01 09:17:02, used when no usable RTC is
/// present (keeps directory entries deterministic on such systems).
const FALLBACK_FAT_DATE: u16 = 0x5821;
const FALLBACK_FAT_TIME: u16 = 0x4A21;

/// Encode a wall-clock value as an MS-DOS FAT `(date, time)` pair. Years
/// outside the FAT range (1980..=2107) are clamped; seconds are truncated to
/// the 2-second granularity FAT stores.
fn fat_timestamp(dt: WallClock) -> (u16, u16) {
    let year = (dt.year as u32).clamp(1980, 2107) - 1980;
    let date = ((year as u16) << 9) | ((dt.month as u16 & 0x0F) << 5) | (dt.day as u16 & 0x1F);
    let time = ((dt.hour as u16 & 0x1F) << 11)
        | ((dt.minute as u16 & 0x3F) << 5)
        | ((dt.second as u16 >> 1) & 0x1F);
    (date, time)
}

/// Encode the current wall clock as an MS-DOS FAT `(date, time)` pair.
/// Falls back to the fixed 2024-01-01 09:17:02 stamp when the RTC cannot be
/// read, so callers never fail on missing hardware.
pub fn fat_now() -> (u16, u16) {
    match wall_now() {
        Some(dt) => fat_timestamp(dt),
        None => (FALLBACK_FAT_DATE, FALLBACK_FAT_TIME),
    }
}

/// Development self-test: the wall clock must either be a valid calendar
/// value or `None` (no RTC), and `fat_now` must always yield an encodable
/// pair (RTC time or the fixed fallback).
#[cfg(feature = "selftest")]
pub fn selftest() -> crate::error::Result<()> {
    match wall_now() {
        Some(dt) => {
            if !(1..=12).contains(&dt.month)
                || !(1..=31).contains(&dt.day)
                || dt.hour > 23
                || dt.minute > 59
                || dt.second > 59
            {
                return Err(crate::error::Error::corrupt(
                    "time: wall clock out of range",
                ));
            }
            crate::report!("time.wall", "ok");
            crate::report!(
                "time.wall.local",
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                dt.year,
                dt.month,
                dt.day,
                dt.hour,
                dt.minute,
                dt.second
            );
        }
        None => {
            crate::report!("time.wall", "none");
            crate::report!("time.wall.local", "-");
        }
    }
    let (date, time) = fat_now();
    let month = (date >> 5) & 0x0F;
    let day = date & 0x1F;
    let hour = (time >> 11) & 0x1F;
    let minute = (time >> 5) & 0x3F;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return Err(crate::error::Error::corrupt(
            "time: FAT timestamp out of range",
        ));
    }
    crate::report!("time.fat", "{:#06x}:{:#06x}", date, time);
    Ok(())
}
