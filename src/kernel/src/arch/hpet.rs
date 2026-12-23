//! HPET (High Precision Event Timer) driver: main counter and calibration
//! reference for the LAPIC timer.
//!
//! The HPET MMIO page is mapped uncached by `acpi::init` before `init` runs.
//! Only the main counter is used for now (no comparators / interrupts); it is
//! enabled in non-legacy-replacement mode and serves as a high-resolution
//! monotonic reference.

use crate::error::{Error, Result};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const REG_CAPABILITIES: u64 = 0x000;
const REG_GENERAL_CONFIG: u64 = 0x010;
const REG_MAIN_COUNTER: u64 = 0x0F0;

const CFG_ENABLE: u64 = 1 << 0;
const CFG_LEGACY_REPLACEMENT: u64 = 1 << 1;

static BASE: AtomicU64 = AtomicU64::new(0);
static PERIOD_FS: AtomicU64 = AtomicU64::new(0);
static READY: AtomicBool = AtomicBool::new(false);

#[inline]
fn rd64(offset: u64) -> u64 {
    let addr = BASE.load(Ordering::Relaxed) + offset;
    // SAFETY: HPET page is mapped UC by acpi::init.
    unsafe { ptr::read_volatile(addr as *const u64) }
}

#[inline]
fn wr64(offset: u64, value: u64) {
    let addr = BASE.load(Ordering::Relaxed) + offset;
    // SAFETY: as above.
    unsafe { ptr::write_volatile(addr as *mut u64, value) };
}

pub struct HpetInfo {
    pub period_ns: u64,
    pub timers: u8,
    pub counter_hz: u64,
}

/// Read capabilities, enable the main counter and record the clock period.
pub fn init(base: u64) -> Result<HpetInfo> {
    if base == 0 {
        return Err(Error::missing("no HPET base address"));
    }
    BASE.store(base, Ordering::Relaxed);
    let cap = rd64(REG_CAPABILITIES);
    let period_fs = (cap >> 32) & 0xFFFF_FFFF;
    if period_fs == 0 || period_fs > 1_000_000_000 {
        return Err(Error::hardware("implausible HPET period"));
    }
    let timers = (((cap >> 8) & 0x1F) as u8) + 1;
    let cfg = rd64(REG_GENERAL_CONFIG);
    // Enable the main counter; clear legacy-replacement so the timer is free
    // for later comparator use.
    wr64(
        REG_GENERAL_CONFIG,
        (cfg & !CFG_LEGACY_REPLACEMENT) | CFG_ENABLE,
    );
    let counter_hz = 1_000_000_000_000_000u64 / period_fs;
    PERIOD_FS.store(period_fs, Ordering::Relaxed);
    READY.store(true, Ordering::Relaxed);
    Ok(HpetInfo {
        period_ns: period_fs / 1_000_000,
        timers,
        counter_hz,
    })
}

#[inline]
pub fn available() -> bool {
    READY.load(Ordering::Relaxed)
}

#[inline]
pub fn period_fs() -> u64 {
    PERIOD_FS.load(Ordering::Relaxed)
}

#[inline]
pub fn counter() -> u64 {
    rd64(REG_MAIN_COUNTER)
}

/// Number of main-counter ticks covering `us` microseconds.
#[inline]
pub fn ticks_for_us(us: u64) -> u64 {
    let period = PERIOD_FS.load(Ordering::Relaxed).max(1);
    ((us as u128 * 1_000_000_000u128) / period as u128) as u64
}

/// Spin until the main counter has advanced by `us` microseconds. Returns
/// `false` if the counter does not move (bounded loop).
pub fn wait_us(us: u64) -> bool {
    if !available() {
        return false;
    }
    let start = counter();
    let delta = ticks_for_us(us);
    let mut spins = 0u64;
    while counter().wrapping_sub(start) < delta {
        core::hint::spin_loop();
        spins += 1;
        if spins > 500_000_000 {
            return false;
        }
    }
    true
}
