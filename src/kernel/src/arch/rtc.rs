//! CMOS real-time clock (MC146818-compatible) wall-clock reader.
//!
//! Only used to stamp filesystem directory entries and boot logs; the
//! scheduler's monotonic clock stays in `task::time`. The reader is
//! deliberately defensive: a missing or wedged RTC yields `None` and callers
//! fall back to a fixed timestamp instead of hanging the boot.

use super::cpu::{inb, outb};

const CMOS_INDEX: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;

const REG_SECOND: u8 = 0x00;
const REG_MINUTE: u8 = 0x02;
const REG_HOUR: u8 = 0x04;
const REG_DAY: u8 = 0x07;
const REG_MONTH: u8 = 0x08;
const REG_YEAR: u8 = 0x09;
const REG_STATUS_A: u8 = 0x0A;
const REG_STATUS_B: u8 = 0x0B;
const REG_CENTURY: u8 = 0x32;

/// Wall-clock value read from the RTC (local time, as the firmware leaves it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

unsafe fn cmos_read(reg: u8) -> u8 {
    // Keep NMI disabled while selecting the register; bit 7 of the index port
    // is the NMI mask on PC-compatible hardware.
    outb(CMOS_INDEX, 0x80 | reg);
    inb(CMOS_DATA)
}

fn from_bcd(v: u8) -> u8 {
    (v & 0x0F) + (v >> 4) * 10
}

fn wait_not_updating() -> bool {
    for _ in 0..100_000 {
        // SAFETY: port I/O on the architectural CMOS index/data ports.
        if unsafe { cmos_read(REG_STATUS_A) } & 0x80 == 0 {
            return true;
        }
    }
    false
}

fn raw_fields() -> [u8; 7] {
    // SAFETY: port I/O on the architectural CMOS index/data ports.
    unsafe {
        [
            cmos_read(REG_SECOND),
            cmos_read(REG_MINUTE),
            cmos_read(REG_HOUR),
            cmos_read(REG_DAY),
            cmos_read(REG_MONTH),
            cmos_read(REG_YEAR),
            cmos_read(REG_CENTURY),
        ]
    }
}

fn decode(fields: [u8; 7], status_b: u8) -> Option<DateTime> {
    let binary = status_b & 0x04 != 0;
    let twenty_four_hour = status_b & 0x02 != 0;
    let conv = |v: u8| if binary { v } else { from_bcd(v) };

    let second = conv(fields[0]);
    let minute = conv(fields[1]);
    let mut hour = fields[2];
    let pm = hour & 0x80 != 0;
    hour &= 0x7F;
    let mut hour = conv(hour);
    if !twenty_four_hour {
        // 12-hour mode: 12 AM -> 0, 12 PM -> 12, 1..11 PM -> +12.
        if pm && hour != 12 {
            hour += 12;
        } else if !pm && hour == 12 {
            hour = 0;
        }
    }
    let day = conv(fields[3]);
    let month = conv(fields[4]);
    let year_low = conv(fields[5]);
    let century = conv(fields[6]);
    // ACPI systems commonly expose the century in 0x32; when it is absent or
    // clearly not a century value, assume 20xx.
    let year = if (0x19..=0x30).contains(&century) {
        century as u16 * 100 + year_low as u16
    } else {
        2000 + year_low as u16
    };
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(DateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

/// Read the current RTC wall-clock time, or `None` when the update-in-progress
/// flag never clears or the decoded fields are out of range.
pub fn read_datetime() -> Option<DateTime> {
    if !wait_not_updating() {
        return None;
    }
    let first = raw_fields();
    // SAFETY: port I/O on the architectural CMOS index/data ports.
    let status_b = unsafe { cmos_read(REG_STATUS_B) };
    // Re-read after the update window to detect a tick between register reads.
    let second = raw_fields();
    let fields = if first == second { first } else { second };
    decode(fields, status_b)
}
