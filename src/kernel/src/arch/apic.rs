//! Modern interrupt path: Local APIC (xAPIC / x2APIC), I/O APIC redirection
//! table and the LAPIC timer.
//!
//! `init()` enables the LAPIC through `IA32_APIC_BASE`, switches to x2APIC
//! mode when CPUID advertises it, masks every LVT source, programs the
//! spurious vector (47) and masks all IOAPIC redirection entries.
//! `route_isa_irq()` resolves ISA IRQs through the MADT Interrupt Source
//! Overrides (e.g. ISA IRQ0 -> GSI2, IRQ1 -> GSI1) and installs an unmasked
//! edge/level entry targeting the BSP LAPIC.
//!
//! `start_periodic_timer()` calibrates the LAPIC timer against the HPET main
//! counter (falling back to the ACPI PM timer), then runs it periodically on
//! vector 32 at the requested rate. The unified clock API in `time.rs` calls
//! this for the APIC backend; `irq_dispatch` acknowledges through `eoi()`.

use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::arch::acpi::AcpiInfo;
use crate::arch::cpu;
use crate::arch::hpet;
use crate::error::{Error, Result};

const MSR_APIC_BASE: u32 = 0x1B;
const APIC_BASE_ENABLE: u64 = 1 << 11;
const APIC_BASE_X2APIC: u64 = 1 << 10;
const APIC_BASE_MASK: u64 = 0x000F_FFFF_FFFF_F000;

const REG_ID: u32 = 0x020;
const REG_TPR: u32 = 0x080;
const REG_EOI: u32 = 0x0B0;
const REG_SVR: u32 = 0x0F0;
const REG_ESR: u32 = 0x280;
const REG_LVT_TIMER: u32 = 0x320;
const REG_LVT_THERMAL: u32 = 0x330;
const REG_LVT_PERF: u32 = 0x340;
const REG_LVT_LINT0: u32 = 0x350;
const REG_LVT_LINT1: u32 = 0x360;
const REG_LVT_ERROR: u32 = 0x370;
const REG_TIMER_INIT: u32 = 0x380;
const REG_TIMER_CURRENT: u32 = 0x390;
const REG_TIMER_DIVIDE: u32 = 0x3E0;

const LVT_MASKED: u32 = 1 << 16;
const LVT_PERIODIC: u32 = 1 << 17;
/// Divide configuration value for /16 (0b0011).
const DIVIDE_BY_16: u32 = 0b0011;

/// Spurious vector: 0x2F (47). Vector 47 has an IDT gate (irq47 stub) and is
/// treated as a no-op in `interrupts::irq_dispatch` when the APIC is active.
pub const SPURIOUS_VECTOR: u8 = 47;
/// Timer tick vector (same vector the legacy PIC IRQ0 uses after remap).
pub const TIMER_VECTOR: u8 = 32;

static BASE: AtomicU64 = AtomicU64::new(0);
static X2APIC: AtomicBool = AtomicBool::new(false);
static LAPIC_ID: AtomicU32 = AtomicU32::new(0);
static IOAPIC_ADDR: AtomicU64 = AtomicU64::new(0);
static IOAPIC_ENTRIES: AtomicU32 = AtomicU32::new(0);

#[inline]
fn is_x2() -> bool {
    X2APIC.load(Ordering::Relaxed)
}

/// Local APIC ID of the running CPU (valid once `init` has succeeded). Used as
/// the destination in MSI address/data pairs.
pub fn lapic_id() -> u8 {
    LAPIC_ID.load(Ordering::Relaxed) as u8
}

/// True when the local APIC is running in x2APIC mode (MSR access).
#[cfg(feature = "selftest")]
pub fn x2apic_enabled() -> bool {
    is_x2()
}

fn lapic_read(offset: u32) -> u32 {
    if is_x2() {
        // SAFETY: x2APIC mode maps APIC registers at MSR 0x800 + (offset >> 4).
        unsafe { cpu::rdmsr(0x800 + (offset >> 4)) as u32 }
    } else {
        let addr = BASE.load(Ordering::Relaxed) + offset as u64;
        // SAFETY: LAPIC page is mapped UC by acpi::init.
        unsafe { ptr::read_volatile(addr as *const u32) }
    }
}

fn lapic_write(offset: u32, value: u32) {
    if is_x2() {
        // SAFETY: as above.
        unsafe { cpu::wrmsr(0x800 + (offset >> 4), value as u64) };
    } else {
        let addr = BASE.load(Ordering::Relaxed) + offset as u64;
        // SAFETY: as above.
        unsafe { ptr::write_volatile(addr as *mut u32, value) };
    }
}

fn ioapic_read(reg: u32) -> u32 {
    let base = IOAPIC_ADDR.load(Ordering::Relaxed);
    // SAFETY: IOAPIC page is mapped UC by acpi::init.
    unsafe {
        ptr::write_volatile(base as *mut u32, reg);
        ptr::read_volatile((base + 0x10) as *const u32)
    }
}

fn ioapic_write(reg: u32, value: u32) {
    let base = IOAPIC_ADDR.load(Ordering::Relaxed);
    // SAFETY: as above.
    unsafe {
        ptr::write_volatile(base as *mut u32, reg);
        ptr::write_volatile((base + 0x10) as *mut u32, value);
    }
}

fn ioapic_write_entry(gsi: u32, low: u32, high: u32) {
    ioapic_write(0x10 + 2 * gsi, low);
    ioapic_write(0x10 + 2 * gsi + 1, high);
}

pub struct ApicInfo {
    pub lapic_base: u64,
    pub x2apic: bool,
    pub lapic_id: u8,
    pub ioapic_addr: u64,
    pub ioapic_entries: u32,
    pub spurious_vector: u8,
}

pub struct TimerInfo {
    pub counts_per_ms: u32,
    pub source: &'static str,
}

/// Enable the LAPIC, mask all local vectors and mask every IOAPIC entry.
pub fn init(acpi: &AcpiInfo) -> Result<ApicInfo> {
    if !cpu::apic_supported() {
        return Err(Error::missing("CPUID reports no local APIC"));
    }
    if !acpi.can_apic() {
        return Err(Error::missing("ACPI MADT has no LAPIC/IOAPIC"));
    }
    let base = acpi.lapic_base & APIC_BASE_MASK;
    BASE.store(base, Ordering::Relaxed);
    let x2 = cpu::x2apic_supported();
    X2APIC.store(x2, Ordering::Relaxed);

    // Program IA32_APIC_BASE: base address + global enable + x2APIC (if any).
    // SAFETY: MSR access is ring-0 and interrupts are disabled during init.
    unsafe {
        let mut msr = cpu::rdmsr(MSR_APIC_BASE);
        msr &= !(APIC_BASE_MASK | APIC_BASE_X2APIC);
        msr |= (base & APIC_BASE_MASK) | APIC_BASE_ENABLE;
        if x2 {
            msr |= APIC_BASE_X2APIC;
        }
        cpu::wrmsr(MSR_APIC_BASE, msr);
    }

    // Accept all priorities, software-enable the LAPIC with the spurious
    // vector, and clear any stale error status.
    lapic_write(REG_TPR, 0);
    lapic_write(REG_SVR, (1 << 8) | SPURIOUS_VECTOR as u32);
    lapic_write(REG_ESR, 0);
    // Reading the ESR acknowledges any latched error; the value is unused.
    let _ = lapic_read(REG_ESR);

    // Mask every LVT source; the timer setup unmasks its own entry later.
    for reg in [
        REG_LVT_TIMER,
        REG_LVT_THERMAL,
        REG_LVT_PERF,
        REG_LVT_LINT0,
        REG_LVT_LINT1,
        REG_LVT_ERROR,
    ] {
        lapic_write(reg, LVT_MASKED);
    }

    // In x2APIC mode REG_ID (MSR 0x802) returns the full 32-bit x2APIC ID in
    // bits 31:0; in xAPIC mode the 8-bit ID sits in bits 31:24 of the MMIO
    // register. Shifting unconditionally would read 0 for every x2APIC ID
    // below 2^24 and send all IOAPIC / MSI interrupts to the wrong LAPIC.
    let raw_id = lapic_read(REG_ID);
    let lapic_id = if x2 {
        raw_id as u8
    } else {
        (raw_id >> 24) as u8
    };
    LAPIC_ID.store(lapic_id as u32, Ordering::Relaxed);

    // IOAPIC: learn the number of redirection entries and mask them all.
    IOAPIC_ADDR.store(acpi.ioapic_addr, Ordering::Relaxed);
    let version = ioapic_read(0x01);
    let entries = ((version >> 16) & 0xFF) + 1;
    IOAPIC_ENTRIES.store(entries, Ordering::Relaxed);
    for gsi in 0..entries {
        ioapic_write_entry(gsi, LVT_MASKED, 0);
    }

    Ok(ApicInfo {
        lapic_base: base,
        x2apic: x2,
        lapic_id,
        ioapic_addr: acpi.ioapic_addr,
        ioapic_entries: entries,
        spurious_vector: SPURIOUS_VECTOR,
    })
}

/// Undo enough state to fall back to the legacy PIC/PIT path if a later
/// APIC-only step fails during automatic backend selection.
pub fn shutdown() {
    if BASE.load(Ordering::Relaxed) == 0 {
        return;
    }
    // Disable the LAPIC and mask every IOAPIC entry.
    lapic_write(REG_SVR, 0);
    for reg in [
        REG_LVT_TIMER,
        REG_LVT_THERMAL,
        REG_LVT_PERF,
        REG_LVT_LINT0,
        REG_LVT_LINT1,
        REG_LVT_ERROR,
    ] {
        lapic_write(reg, LVT_MASKED);
    }
    let entries = IOAPIC_ENTRIES.load(Ordering::Relaxed);
    if IOAPIC_ADDR.load(Ordering::Relaxed) != 0 {
        for gsi in 0..entries {
            ioapic_write_entry(gsi, LVT_MASKED, 0);
        }
    }
    X2APIC.store(false, Ordering::Relaxed);
}

/// End-of-interrupt for the LAPIC.
pub fn eoi() {
    if is_x2() {
        // SAFETY: x2APIC EOI is MSR 0x80B (0x800 + 0xB).
        unsafe { cpu::wrmsr(0x800 + (REG_EOI >> 4), 0) };
    } else {
        let addr = BASE.load(Ordering::Relaxed) + REG_EOI as u64;
        // SAFETY: LAPIC page is mapped UC.
        unsafe { ptr::write_volatile(addr as *mut u32, 0) };
    }
}

/// Route ISA IRQ `isa` to `vector` through the IOAPIC, honouring MADT ISO
/// overrides (GSI, polarity, trigger mode). Returns the resolved GSI.
pub fn route_isa_irq(acpi: &AcpiInfo, isa: u8, vector: u8) -> Result<u32> {
    let (gsi, flags) = acpi.isa_gsi(isa);
    if gsi >= IOAPIC_ENTRIES.load(Ordering::Relaxed) {
        return Err(Error::invalid("GSI outside IOAPIC redirection table"));
    }
    let mut low = vector as u32;
    // MADT ISO flags: bits 0-1 polarity (2 = active low), bits 2-3 trigger
    // mode (2 = level). 0/1 mean "conforms" / active-high / edge.
    if (flags & 0x3) == 2 {
        low |= 1 << 13;
    }
    if ((flags >> 2) & 0x3) == 2 {
        low |= 1 << 15;
    }
    // Physical destination mode, BSP LAPIC id in bits 56..63.
    let dest = LAPIC_ID.load(Ordering::Relaxed);
    let high = dest << 24;
    ioapic_write_entry(gsi, low, high);
    Ok(gsi)
}

/// Calibrate the LAPIC timer and start it in periodic mode at `hz`.
pub fn start_periodic_timer(acpi: &AcpiInfo, hz: u64) -> Result<TimerInfo> {
    if hz == 0 {
        return Err(Error::invalid("invalid timer rate"));
    }
    // Stop and mask the timer; set divide-by-16 before programming counts.
    lapic_write(REG_LVT_TIMER, LVT_MASKED);
    lapic_write(REG_TIMER_INIT, 0);
    lapic_write(REG_TIMER_DIVIDE, DIVIDE_BY_16);

    const WINDOW_US: u64 = 20_000;
    let counts: u64;
    let measured_us: u64;
    let source: &'static str;

    if hpet::available() {
        // Start the timer first, then timestamp with the HPET, so the small
        // delay between the two reads does not bias the measurement.
        lapic_write(REG_TIMER_INIT, 0xFFFF_FFFF);
        let start = hpet::counter();
        if !hpet::wait_us(WINDOW_US) {
            lapic_write(REG_TIMER_INIT, 0);
            return Err(Error::timeout("HPET calibration window timed out"));
        }
        let cur = lapic_read(REG_TIMER_CURRENT);
        let elapsed = hpet::counter().wrapping_sub(start);
        lapic_write(REG_TIMER_INIT, 0);
        if cur == 0 || cur == 0xFFFF_FFFF {
            return Err(Error::hardware(
                "LAPIC timer did not count (HPET calibration)",
            ));
        }
        counts = 0xFFFF_FFFF - cur as u64;
        measured_us = ((elapsed as u128 * hpet::period_fs() as u128) / 1_000_000_000u128) as u64;
        source = "HPET";
    } else if acpi.pm_tmr != 0 {
        // ACPI PM timer fallback: 3.579545 MHz, 24-bit wrapping counter.
        const PM_HZ: u64 = 3_579_545;
        let port = acpi.pm_tmr as u16;
        // SAFETY: PM_TMR_BLK is a 32-bit system I/O port from the FADT.
        lapic_write(REG_TIMER_INIT, 0xFFFF_FFFF);
        let start = unsafe { cpu::inl(port) } & 0x00FF_FFFF;
        let want = (PM_HZ * WINDOW_US / 1_000_000) as u32;
        let elapsed;
        let mut spins = 0u64;
        loop {
            let now = unsafe { cpu::inl(port) } & 0x00FF_FFFF;
            let e = now.wrapping_sub(start) & 0x00FF_FFFF;
            if e >= want {
                elapsed = e;
                break;
            }
            core::hint::spin_loop();
            spins += 1;
            if spins > 500_000_000 {
                lapic_write(REG_TIMER_INIT, 0);
                return Err(Error::timeout("PM timer calibration window timed out"));
            }
        }
        let cur = lapic_read(REG_TIMER_CURRENT);
        lapic_write(REG_TIMER_INIT, 0);
        if cur == 0 || cur == 0xFFFF_FFFF {
            return Err(Error::hardware(
                "LAPIC timer did not count (PM timer calibration)",
            ));
        }
        counts = 0xFFFF_FFFF - cur as u64;
        measured_us = ((elapsed as u128 * 1_000_000u128) / PM_HZ as u128) as u64;
        source = "PM timer";
    } else {
        return Err(Error::missing(
            "no calibration clock (neither HPET nor PM timer)",
        ));
    }

    let counts_per_ms = ((counts as u128 * 1000u128) / measured_us.max(1) as u128) as u32;
    if counts_per_ms < 16 {
        return Err(Error::hardware("LAPIC timer calibration implausible"));
    }
    // Periodic mode on the timer vector, one interrupt per tick (1/hz s).
    lapic_write(REG_LVT_TIMER, LVT_PERIODIC | TIMER_VECTOR as u32);
    let initial = if hz == 1000 {
        counts_per_ms
    } else {
        (((counts_per_ms as u64) * 1000) / hz).max(1) as u32
    };
    lapic_write(REG_TIMER_INIT, initial);
    Ok(TimerInfo {
        counts_per_ms,
        source,
    })
}
