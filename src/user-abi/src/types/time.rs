/// `SYS_TIME_MS` clock id: milliseconds since boot.
pub const CLOCK_MONOTONIC: u32 = 0;
/// `SYS_TIME_MS` clock id: milliseconds since the Unix epoch (`SYS_TIME_MS`
/// returns `-ENOSYS` for this clock when the RTC is unavailable).
pub const CLOCK_REALTIME: u32 = 1;
