//! ACPI table discovery and parsing (RSDP -> RSDT/XSDT -> MADT/FADT/MCFG/HPET
//! + minimal DSDT `_S5_` lookup).
//!
//! `init()` runs with interrupts disabled after `paging::init`/`selftest`.
//! Every table page is mapped on demand through `paging::map_extra` because
//! firmware ROM / reserved regions and the MMIO hole are not covered by the
//! RAM descriptors the kernel maps initially. Device MMIO windows discovered
//! here (LAPIC, IOAPIC, HPET) are mapped uncached (UC).
//!
//! The parsed facts feed two consumers:
//! - `interrupts::init` / `apic` (MADT LAPIC, IOAPIC, ISO overrides),
//! - `acpi::poweroff` / `acpi::reboot` (FADT PM1a_CNT + reset register, with
//!   `SLP_TYP` taken from the DSDT `_S5_` package).

use core::ptr;

use boot_abi::PAGE_SIZE;

use crate::arch::cpu;
use crate::arch::hpet;
use crate::arch::paging::{self, PageAlloc};
use crate::error::{Error, Result};
use crate::kprintln;

const MAX_ISO: usize = 16;
const MAX_TABLES: usize = 64;
const MAX_TABLE_LEN: u64 = 1 << 20;

#[derive(Clone, Copy)]
pub struct IsoOverride {
    pub source: u8,
    pub gsi: u32,
    pub flags: u16,
}

impl IsoOverride {
    const EMPTY: Self = Self {
        source: 0,
        gsi: 0,
        flags: 0,
    };
}

#[derive(Clone, Copy)]
pub struct ResetReg {
    pub space: u8,
    pub address: u64,
}

impl ResetReg {
    const EMPTY: Self = Self {
        space: 0,
        address: 0,
    };
}

#[derive(Clone, Copy)]
pub struct AcpiInfo {
    pub present: bool,
    pub rsdp: u64,
    pub revision: u8,
    pub xsdt: bool,
    pub table_count: usize,
    pub tables_parsed: usize,
    pub apic_mmio_ready: bool,

    pub has_madt: bool,
    pub lapic_base: u64,
    pub lapic_override: bool,
    pub cpu_count: usize,
    pub bsp_lapic_id: u8,
    pub ioapic_addr: u64,
    pub ioapic_gsi_base: u32,
    pub ioapic_id: u8,
    pub ioapic_count: usize,
    pub iso: [IsoOverride; MAX_ISO],
    pub iso_count: usize,

    pub has_fadt: bool,
    pub pm1a_cnt: u32,
    pub pm1_cnt_len: u8,
    pub pm_tmr: u32,
    pub reset_reg: ResetReg,
    pub reset_value: u8,
    pub reset_supported: bool,
    pub s5_typa: u8,
    pub s5_typb: u8,
    pub has_dsdt: bool,

    pub has_mcfg: bool,
    pub mcfg_base: u64,
    pub mcfg_segments: usize,

    pub has_hpet: bool,
    pub hpet_base: u64,
}

impl AcpiInfo {
    pub const EMPTY: Self = Self {
        present: false,
        rsdp: 0,
        revision: 0,
        xsdt: false,
        table_count: 0,
        tables_parsed: 0,
        apic_mmio_ready: false,
        has_madt: false,
        lapic_base: 0,
        lapic_override: false,
        cpu_count: 0,
        bsp_lapic_id: 0,
        ioapic_addr: 0,
        ioapic_gsi_base: 0,
        ioapic_id: 0,
        ioapic_count: 0,
        iso: [IsoOverride::EMPTY; MAX_ISO],
        iso_count: 0,
        has_fadt: false,
        pm1a_cnt: 0,
        pm1_cnt_len: 0,
        pm_tmr: 0,
        reset_reg: ResetReg::EMPTY,
        reset_value: 0,
        reset_supported: false,
        s5_typa: 0,
        s5_typb: 0,
        has_dsdt: false,
        has_mcfg: false,
        mcfg_base: 0,
        mcfg_segments: 0,
        has_hpet: false,
        hpet_base: 0,
    };

    /// True when the ACPI tables describe a usable LAPIC + IOAPIC pair.
    pub fn can_apic(&self) -> bool {
        self.present
            && self.has_madt
            && self.apic_mmio_ready
            && self.lapic_base != 0
            && self.ioapic_addr != 0
    }

    /// Resolve an ISA IRQ to `(GSI, flags)` using the MADT Interrupt Source
    /// Overrides; defaults to the identity mapping (edge, active-high) when
    /// no override exists.
    pub fn isa_gsi(&self, isa: u8) -> (u32, u16) {
        for entry in &self.iso[..self.iso_count] {
            if entry.source == isa {
                return (entry.gsi, entry.flags);
            }
        }
        (isa as u32, 0)
    }
}

// ---------------------------------------------------------------------------
// Raw table access helpers (identity-mapped physical addresses)
// ---------------------------------------------------------------------------

#[inline]
unsafe fn rd8(addr: u64, off: usize) -> u8 {
    ptr::read_volatile((addr + off as u64) as *const u8)
}

#[inline]
unsafe fn rd16(addr: u64, off: usize) -> u16 {
    ptr::read_unaligned((addr + off as u64) as *const u16)
}

#[inline]
unsafe fn rd32(addr: u64, off: usize) -> u32 {
    ptr::read_unaligned((addr + off as u64) as *const u32)
}

#[inline]
unsafe fn rd64(addr: u64, off: usize) -> u64 {
    ptr::read_unaligned((addr + off as u64) as *const u64)
}

unsafe fn sig_eq(addr: u64, sig: &[u8]) -> bool {
    (0..sig.len()).all(|i| rd8(addr, i) == sig[i])
}

unsafe fn checksum_ok(addr: u64, len: usize) -> bool {
    let mut sum = 0u8;
    for i in 0..len {
        sum = sum.wrapping_add(rd8(addr, i));
    }
    sum == 0
}

fn map_range(phys: &mut dyn PageAlloc, root: u64, addr: u64, len: u64) -> Result<()> {
    let end = addr
        .checked_add(len)
        .ok_or(Error::corrupt("ACPI table address overflow"))?;
    paging::map_extra(phys, root, addr, end, false)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Table parsers
// ---------------------------------------------------------------------------

unsafe fn parse_madt(info: &mut AcpiInfo, addr: u64, len: u64) {
    info.has_madt = true;
    let len = len as usize;
    if len < 44 {
        return;
    }
    info.lapic_base = rd32(addr, 36) as u64;
    let mut off = 44usize;
    while off + 2 <= len {
        let ty = rd8(addr, off);
        let elen = rd8(addr, off + 1) as usize;
        if elen < 2 || off + elen > len {
            break;
        }
        match ty {
            // Processor Local APIC
            0 if elen >= 8 => {
                let flags = rd32(addr, off + 4);
                if flags & 1 != 0 {
                    info.cpu_count += 1;
                }
            }
            // I/O APIC
            1 if elen >= 12 => {
                let id = rd8(addr, off + 2);
                let io_addr = rd32(addr, off + 4) as u64;
                let gsi_base = rd32(addr, off + 8);
                info.ioapic_count += 1;
                if info.ioapic_addr == 0 {
                    info.ioapic_addr = io_addr;
                    info.ioapic_gsi_base = gsi_base;
                    info.ioapic_id = id;
                }
            }
            // Interrupt Source Override (bus 0 = ISA)
            2 if elen >= 10 => {
                let bus = rd8(addr, off + 2);
                let source = rd8(addr, off + 3);
                let gsi = rd32(addr, off + 4);
                let flags = rd16(addr, off + 8);
                if bus == 0 && info.iso_count < MAX_ISO {
                    info.iso[info.iso_count] = IsoOverride { source, gsi, flags };
                    info.iso_count += 1;
                }
            }
            // Local APIC Address Override (64-bit)
            5 if elen >= 12 => {
                let over = rd64(addr, off + 4);
                if over != 0 {
                    info.lapic_base = over;
                    info.lapic_override = true;
                }
            }
            // Processor Local x2APIC
            10 if elen >= 16 => {
                let flags = rd32(addr, off + 8);
                if flags & 1 != 0 {
                    info.cpu_count += 1;
                }
            }
            _ => {}
        }
        off += elen;
    }
}

unsafe fn parse_fadt(
    info: &mut AcpiInfo,
    addr: u64,
    len: u64,
    dsdt_addr: &mut u64,
    dsdt_len: &mut u64,
) {
    info.has_fadt = true;
    let len = len as usize;
    if len >= 76 {
        info.pm1a_cnt = rd32(addr, 64);
    }
    if len >= 77 {
        info.pm_tmr = rd32(addr, 76);
    }
    if len >= 90 {
        info.pm1_cnt_len = rd8(addr, 89);
    }
    if len >= 116 {
        let flags = rd32(addr, 112);
        info.reset_supported = flags & (1 << 10) != 0;
        info.reset_reg.space = rd8(addr, 116);
        info.reset_reg.address = rd64(addr, 120);
    }
    if len >= 129 {
        info.reset_value = rd8(addr, 128);
    }
    // DSDT: prefer the 64-bit X_DSDT pointer when present and non-zero.
    let mut dsdt = if len >= 44 { rd32(addr, 40) as u64 } else { 0 };
    if len >= 147 {
        let x = rd64(addr, 139);
        if x != 0 {
            dsdt = x;
        }
    }
    if dsdt != 0 {
        *dsdt_addr = dsdt;
        *dsdt_len = MAX_TABLE_LEN;
    }
}

unsafe fn parse_mcfg(info: &mut AcpiInfo, addr: u64, len: u64) {
    let len = len as usize;
    if len < 60 {
        return;
    }
    info.has_mcfg = true;
    info.mcfg_base = rd64(addr, 44);
    info.mcfg_segments = (len - 44) / 16;
}

unsafe fn parse_hpet_table(info: &mut AcpiInfo, addr: u64, len: u64) {
    let len = len as usize;
    if len < 56 {
        return;
    }
    info.has_hpet = true;
    info.hpet_base = rd64(addr, 44);
}

/// Minimal AML scanner for `Name (_S5, Package (2) { SLP_TYPa, SLP_TYPb })`.
///
/// Only integer encodings (Zero/One/Byte/Word/DWord/QWord prefixes) are
/// understood. Every `_S5_` byte match is validated as an AML context:
/// - the preceding byte must be the NameOp (`0x08`), so the name is a real
///   `Name` declaration rather than a substring of a longer name or data;
/// - the byte after the name must not continue a NameSeg (no `_S5_X`);
/// - the value must be a `Package` (`0x12`) whose PkgLength stays inside the
///   table and whose element count is exactly 2;
/// - both SLP_TYP values must fit the 3-bit field used in PM1_CNT.
///
/// Anything else is ignored, leaving the default `(0, 0)`.
fn parse_s5(info: &mut AcpiInfo, dsdt_addr: u64, len: u64) {
    let bytes = unsafe { core::slice::from_raw_parts(dsdt_addr as *const u8, len as usize) };
    if let Some((a, b)) = parse_s5_bytes(bytes) {
        info.s5_typa = a;
        info.s5_typb = b;
    }
}

fn is_name_char(b: u8) -> bool {
    b == b'_' || b.is_ascii_uppercase() || b.is_ascii_digit()
}

fn parse_s5_bytes(bytes: &[u8]) -> Option<(u8, u8)> {
    const NAME_OP: u8 = 0x08;
    const PACKAGE_OP: u8 = 0x12;
    let mut from = 0usize;
    while from + 4 <= bytes.len() {
        let rel = bytes[from..].windows(4).position(|w| w == b"_S5_")?;
        let pos = from + rel;
        from = pos + 4;
        // NameOp must directly precede the 4-char NameSeg, and the segment
        // must not continue into a longer name.
        if pos == 0 || bytes[pos - 1] != NAME_OP {
            continue;
        }
        if bytes.get(pos + 4).copied().is_some_and(is_name_char) {
            continue;
        }
        let mut i = pos + 4;
        if bytes.get(i) != Some(&PACKAGE_OP) {
            continue;
        }
        i += 1;
        let lead = *bytes.get(i)?;
        let extra = ((lead >> 6) & 0x3) as usize;
        if extra == 0 {
            // PkgLength counts from its own lead byte, so a 1-byte package
            // ends at `i + body` (body includes the element-count byte).
            let body = (lead & 0x3F) as usize;
            if body < 3 || i + body > bytes.len() {
                continue;
            }
            let end = i + body;
            let num_elements = *bytes.get(i + 1)?;
            if num_elements != 2 {
                continue;
            }
            let mut j = i + 2;
            let Some(a) = parse_aml_int(bytes, &mut j) else {
                continue;
            };
            let Some(b) = parse_aml_int(bytes, &mut j) else {
                continue;
            };
            if j > end || a > 7 || b > 7 {
                continue;
            }
            return Some((a, b));
        }
        let mut pkg_len = (lead & 0x0F) as usize;
        for k in 0..extra {
            let byte = *bytes.get(i + 1 + k)? as usize;
            pkg_len |= byte << (4 + 8 * k);
        }
        let body_start = i + 1 + extra;
        // PkgLength counts from the first PkgLength byte, so the package ends
        // at `i + pkg_len`.
        let end = i.checked_add(pkg_len)?;
        if pkg_len < extra + 2 || end > bytes.len() {
            continue;
        }
        let num_elements = *bytes.get(body_start)?;
        if num_elements != 2 {
            continue;
        }
        let mut j = body_start + 1;
        let Some(a) = parse_aml_int(bytes, &mut j) else {
            continue;
        };
        let Some(b) = parse_aml_int(bytes, &mut j) else {
            continue;
        };
        if j > end || a > 7 || b > 7 {
            continue;
        }
        return Some((a, b));
    }
    None
}

fn parse_aml_int(bytes: &[u8], i: &mut usize) -> Option<u8> {
    let op = *bytes.get(*i)?;
    match op {
        0x00 => {
            *i += 1;
            Some(0)
        }
        0x01 => {
            *i += 1;
            Some(1)
        }
        0x0A => {
            let v = *bytes.get(*i + 1)?;
            *i += 2;
            Some(v)
        }
        0x0B => {
            let lo = *bytes.get(*i + 1)? as u16;
            let hi = *bytes.get(*i + 2)? as u16;
            *i += 3;
            Some(((hi << 8) | lo) as u8)
        }
        0x0C => {
            let b0 = *bytes.get(*i + 1)? as u32;
            let b1 = *bytes.get(*i + 2)? as u32;
            let b2 = *bytes.get(*i + 3)? as u32;
            let b3 = *bytes.get(*i + 4)? as u32;
            *i += 5;
            Some((b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)) as u8)
        }
        0x0D => {
            let mut v = 0u64;
            for k in 0..8 {
                v |= (*bytes.get(*i + 1 + k)? as u64) << (8 * k);
            }
            *i += 9;
            Some(v as u8)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Initialisation
// ---------------------------------------------------------------------------

/// Discover and parse ACPI tables into `info`. Never fails the boot: a missing
/// or corrupt RSDP simply leaves `info.present == false` (and the legacy
/// PIC/PIT path remains available). With `IF=0` during the whole call.
pub fn init(phys: &mut dyn PageAlloc, rsdp_addr: u64, root: u64, info: &mut AcpiInfo) {
    *info = AcpiInfo::EMPTY;
    info.bsp_lapic_id = (cpu::cpuid(1, 0).1 >> 24) as u8;

    if rsdp_addr == 0 {
        kprintln!("[kernel] acpi: no RSDP published by firmware");
        return;
    }
    if map_range(phys, root, rsdp_addr, 20).is_err() {
        kprintln!("[kernel] acpi: cannot map RSDP at {:#x}", rsdp_addr);
        return;
    }
    // SAFETY: RSDP page(s) are mapped and firmware tables are stable.
    let (revision, xsdt_addr, rsdt_addr) = unsafe {
        if !sig_eq(rsdp_addr, b"RSD PTR ") {
            kprintln!("[kernel] acpi: bad RSDP signature at {:#x}", rsdp_addr);
            return;
        }
        if !checksum_ok(rsdp_addr, 20) {
            kprintln!("[kernel] acpi: bad RSDP checksum at {:#x}", rsdp_addr);
            return;
        }
        // RSDP layout: signature[8], checksum(8), OEMID[6](9..15),
        // revision(15), RSDT address(16), length(20), XSDT address(24).
        let revision = rd8(rsdp_addr, 15);
        let mut xsdt_addr = 0u64;
        if revision >= 2 {
            let len = rd32(rsdp_addr, 20) as u64;
            if (36..=4096).contains(&len) {
                if map_range(phys, root, rsdp_addr, len).is_err() {
                    kprintln!(
                        "[kernel] acpi: cannot map extended RSDP at {:#x}",
                        rsdp_addr
                    );
                    return;
                }
                if !checksum_ok(rsdp_addr, len as usize) {
                    kprintln!(
                        "[kernel] acpi: bad RSDP extended checksum at {:#x}",
                        rsdp_addr
                    );
                    return;
                }
                xsdt_addr = rd64(rsdp_addr, 24);
            } else {
                kprintln!(
                    "[kernel] acpi: RSDP v{} has invalid length {}",
                    revision,
                    len
                );
                return;
            }
        }
        let rsdt_addr = rd32(rsdp_addr, 16) as u64;
        (revision, xsdt_addr, rsdt_addr)
    };

    let (sdt_addr, use_xsdt) = if xsdt_addr != 0 {
        (xsdt_addr, true)
    } else {
        (rsdt_addr, false)
    };
    if sdt_addr == 0 {
        kprintln!("[kernel] acpi: RSDP has no RSDT/XSDT pointer");
        return;
    }
    let want_sig: &[u8] = if use_xsdt { b"XSDT" } else { b"RSDT" };
    if map_range(phys, root, sdt_addr, 36).is_err() {
        kprintln!(
            "[kernel] acpi: cannot map {} at {:#x}",
            if use_xsdt { "XSDT" } else { "RSDT" },
            sdt_addr
        );
        return;
    }
    let sdt_len = unsafe {
        if !sig_eq(sdt_addr, want_sig) {
            kprintln!("[kernel] acpi: bad RSDT/XSDT signature at {:#x}", sdt_addr);
            return;
        }
        rd32(sdt_addr, 4) as u64
    };
    if !(36..=MAX_TABLE_LEN).contains(&sdt_len) {
        kprintln!("[kernel] acpi: bad RSDT/XSDT length {}", sdt_len);
        return;
    }
    if map_range(phys, root, sdt_addr, sdt_len).is_err() {
        kprintln!(
            "[kernel] acpi: cannot map RSDT/XSDT body at {:#x}",
            sdt_addr
        );
        return;
    }
    let sdt_ok = unsafe { checksum_ok(sdt_addr, sdt_len as usize) };
    if !sdt_ok {
        kprintln!("[kernel] acpi: bad RSDT/XSDT checksum at {:#x}", sdt_addr);
        return;
    }

    let entry_size: u64 = if use_xsdt { 8 } else { 4 };
    let mut count = ((sdt_len - 36) / entry_size) as usize;
    if count > MAX_TABLES {
        count = MAX_TABLES;
    }
    info.present = true;
    info.rsdp = rsdp_addr;
    info.revision = revision;
    info.xsdt = use_xsdt;
    info.table_count = count;

    let mut dsdt_addr = 0u64;
    let mut dsdt_len = 0u64;
    let mut parsed = 0usize;
    let mut skipped = 0usize;
    for i in 0..count {
        // SAFETY: SDT body is mapped and length-checked.
        let ent_addr = unsafe {
            if use_xsdt {
                rd64(sdt_addr, 36 + i * 8)
            } else {
                rd32(sdt_addr, 36 + i * 4) as u64
            }
        };
        if ent_addr == 0 || map_range(phys, root, ent_addr, 36).is_err() {
            skipped += 1;
            continue;
        }
        // SAFETY: table header is mapped.
        let tlen = unsafe { rd32(ent_addr, 4) as u64 };
        if !(36..=MAX_TABLE_LEN).contains(&tlen) {
            kprintln!(
                "[kernel] acpi: table at {:#x} has invalid length {}, skipped",
                ent_addr,
                tlen
            );
            skipped += 1;
            continue;
        }
        if map_range(phys, root, ent_addr, tlen).is_err() {
            kprintln!(
                "[kernel] acpi: cannot map table body at {:#x} ({} bytes), skipped",
                ent_addr,
                tlen
            );
            skipped += 1;
            continue;
        }
        let checksum_ok_table = unsafe { checksum_ok(ent_addr, tlen as usize) };
        if !checksum_ok_table {
            kprintln!(
                "[kernel] acpi: table at {:#x} bad checksum, skipped",
                ent_addr
            );
            skipped += 1;
            continue;
        }
        // SAFETY: the full table is mapped and checksum-verified.
        let handled = unsafe {
            if sig_eq(ent_addr, b"APIC") {
                parse_madt(info, ent_addr, tlen);
                true
            } else if sig_eq(ent_addr, b"FACP") {
                parse_fadt(info, ent_addr, tlen, &mut dsdt_addr, &mut dsdt_len);
                true
            } else if sig_eq(ent_addr, b"MCFG") {
                parse_mcfg(info, ent_addr, tlen);
                true
            } else if sig_eq(ent_addr, b"HPET") {
                parse_hpet_table(info, ent_addr, tlen);
                true
            } else {
                false
            }
        };
        if handled {
            parsed += 1;
        }
    }
    info.tables_parsed = parsed;
    if skipped != 0 {
        kprintln!(
            "[kernel] acpi: {} table entr(y/ies) skipped, {} parsed",
            skipped,
            parsed
        );
    }

    // DSDT is pointed to by FADT, not listed in the RSDT/XSDT.
    if dsdt_addr != 0 {
        let header_ok =
            map_range(phys, root, dsdt_addr, 36).is_ok() && unsafe { sig_eq(dsdt_addr, b"DSDT") };
        if header_ok {
            // SAFETY: DSDT header is mapped.
            let len = unsafe { rd32(dsdt_addr, 4) as u64 };
            if (36..=MAX_TABLE_LEN).contains(&len) && map_range(phys, root, dsdt_addr, len).is_ok()
            {
                info.has_dsdt = true;
                parse_s5(info, dsdt_addr, len);
            }
        }
    }

    // ---- report -----------------------------------------------------------
    kprintln!(
        "[kernel] acpi: rsdp {:#x} rev {}, {} {:#x} ({} tables)",
        rsdp_addr,
        revision,
        if use_xsdt { "xsdt" } else { "rsdt" },
        sdt_addr,
        count
    );
    if info.has_madt {
        kprintln!(
            "[kernel] acpi: MADT lapic {:#x}, {} cpu(s), {} ioapic(s) @ {:#x} gsi_base {}, {} iso(s)",
            info.lapic_base,
            info.cpu_count,
            info.ioapic_count,
            info.ioapic_addr,
            info.ioapic_gsi_base,
            info.iso_count
        );
        for iso in &info.iso[..info.iso_count] {
            kprintln!(
                "[kernel] acpi: MADT ISO isa{} -> gsi{} flags {:#x}",
                iso.source,
                iso.gsi,
                iso.flags
            );
        }
    }
    if info.has_fadt {
        kprintln!(
            "[kernel] acpi: FADT pm1a_cnt {:#x} len {}, pm_tmr {:#x}, reset {:#x}={:#x}, s5 slp_typ={}",
            info.pm1a_cnt,
            info.pm1_cnt_len,
            info.pm_tmr,
            info.reset_reg.address,
            info.reset_value,
            info.s5_typa
        );
    }
    if info.has_mcfg {
        kprintln!(
            "[kernel] acpi: MCFG base {:#x} ({} segment(s))",
            info.mcfg_base,
            info.mcfg_segments
        );
    }

    // ---- map device MMIO windows (UC) ------------------------------------
    // A mapping failure is never ignored: `apic_mmio_ready` stays false and
    // `can_apic()` reports the APIC backend unavailable (explicit failure on
    // `irq_mode = apic`, automatic fallback otherwise).
    let mut apic_mmio_ok = info.has_madt && info.lapic_base != 0 && info.ioapic_addr != 0;
    if info.has_madt {
        if info.lapic_base != 0 {
            let base = info.lapic_base;
            if let Err(e) = paging::map_extra(phys, root, base, base + PAGE_SIZE, true) {
                kprintln!("[kernel] acpi: cannot map LAPIC at {:#x}: {}", base, e);
                apic_mmio_ok = false;
            }
        } else {
            kprintln!("[kernel] acpi: MADT has no LAPIC base address");
        }
        if info.ioapic_addr != 0 {
            let base = info.ioapic_addr;
            if let Err(e) = paging::map_extra(phys, root, base, base + PAGE_SIZE, true) {
                kprintln!("[kernel] acpi: cannot map IOAPIC at {:#x}: {}", base, e);
                apic_mmio_ok = false;
            }
        } else {
            kprintln!("[kernel] acpi: MADT has no IOAPIC entry");
        }
    }
    info.apic_mmio_ready = apic_mmio_ok;

    if info.has_hpet && info.hpet_base != 0 {
        let base = info.hpet_base;
        match paging::map_extra(phys, root, base, base + PAGE_SIZE, true) {
            Ok(_) => match hpet::init(base) {
                Ok(hi) => {
                    crate::report!("acpi.hpet_ready", "1");
                    crate::report!("acpi.hpet_period_ns", "{}", hi.period_ns);
                    crate::report!("acpi.hpet_timers", "{}", hi.timers);
                    kprintln!(
                    "[kernel] acpi: HPET base {:#x}, period {} ns ({} MHz), {} timers, counter enabled",
                    base,
                    hi.period_ns,
                    hi.counter_hz / 1_000_000,
                    hi.timers
                    );
                }
                Err(e) => {
                    crate::report!("acpi.hpet_ready", "0");
                    kprintln!("[kernel] acpi: HPET at {:#x} unusable: {}", base, e);
                }
            },
            Err(e) => kprintln!("[kernel] acpi: cannot map HPET at {:#x}: {}", base, e),
        }
    }

    // ---- structured status (stable contract for regression checks) --------
    crate::report!("acpi.present", "{}", u8::from(info.present));
    if info.present {
        crate::report!("acpi.rev", "{}", info.revision);
        crate::report!("acpi.sdt", "{}", if info.xsdt { "xsdt" } else { "rsdt" });
        crate::report!("acpi.tables", "{}", info.table_count);
        crate::report!("acpi.parsed", "{}", info.tables_parsed);
        crate::report!("acpi.apic_mmio_ready", "{}", u8::from(info.apic_mmio_ready));
        crate::report!("acpi.madt", "{}", u8::from(info.has_madt));
        if info.has_madt {
            crate::report!("acpi.cpus", "{}", info.cpu_count);
            crate::report!("acpi.ioapics", "{}", info.ioapic_count);
            crate::report!("acpi.lapic_base", "{:#x}", info.lapic_base);
            crate::report!("acpi.ioapic_addr", "{:#x}", info.ioapic_addr);
            crate::report!("acpi.iso_count", "{}", info.iso_count);
            let isa0 = info.iso.iter().take(info.iso_count).find(|o| o.source == 0);
            if let Some(o) = isa0 {
                crate::report!("acpi.iso_isa0_gsi", "{}", o.gsi);
                crate::report!("acpi.iso_isa0_flags", "{:#x}", o.flags);
            }
        }
        crate::report!("acpi.fadt", "{}", u8::from(info.has_fadt));
        if info.has_fadt {
            crate::report!("acpi.pm1a_cnt", "{:#x}", info.pm1a_cnt);
            crate::report!("acpi.pm1a_cnt_len", "{}", info.pm1_cnt_len);
            crate::report!("acpi.pm_tmr", "{:#x}", info.pm_tmr);
            crate::report!("acpi.reset_reg", "{:#x}", info.reset_reg.address);
            crate::report!("acpi.reset_value", "{:#x}", info.reset_value);
            crate::report!("acpi.s5_typa", "{}", info.s5_typa);
        }
        crate::report!("acpi.mcfg", "{}", u8::from(info.has_mcfg));
        if info.has_mcfg {
            crate::report!("acpi.mcfg_base", "{:#x}", info.mcfg_base);
            crate::report!("acpi.mcfg_segments", "{}", info.mcfg_segments);
        }
        crate::report!("acpi.hpet", "{}", u8::from(info.has_hpet));
        if info.has_hpet {
            crate::report!("acpi.hpet_base", "{:#x}", info.hpet_base);
        }
    }
}

/// Development-only invariants of the parsed ACPI state.
#[cfg(feature = "selftest")]
pub fn selftest(info: &AcpiInfo) -> Result<()> {
    let i = info;
    if !i.present {
        return Ok(());
    }
    if i.table_count == 0 || i.tables_parsed == 0 {
        return Err(Error::corrupt(
            "acpi selftest: RSDP present but no table parsed",
        ));
    }
    if i.tables_parsed > i.table_count {
        return Err(Error::corrupt(
            "acpi selftest: parsed more tables than listed",
        ));
    }
    if i.has_madt {
        if i.cpu_count == 0 {
            return Err(Error::missing("acpi selftest: MADT lists no enabled CPUs"));
        }
        if i.lapic_base == 0 || i.ioapic_addr == 0 {
            return Err(Error::missing(
                "acpi selftest: MADT missing LAPIC/IOAPIC address",
            ));
        }
        if !i.apic_mmio_ready {
            return Err(Error::corrupt(
                "acpi selftest: MADT present but APIC MMIO windows not ready",
            ));
        }
    }
    if i.has_mcfg && i.mcfg_segments == 0 {
        return Err(Error::missing("acpi selftest: MCFG lists no segments"));
    }
    if i.has_hpet && (!hpet::available() || hpet::period_fs() == 0) {
        return Err(Error::missing(
            "acpi selftest: HPET table present but counter not initialized",
        ));
    }
    // _S5_ parser: valid Name package decodes; decoys are rejected.
    // 08 5F 53 35 5F 12 06 02 0A 05 0A 00 -> Name(_S5_, Package(2){5, 0})
    let good = [
        0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x02, 0x0A, 0x05, 0x0A, 0x00,
    ];
    if parse_s5_bytes(&good) != Some((5, 0)) {
        return Err(Error::corrupt(
            "acpi selftest: _S5_ parser rejected a valid package",
        ));
    }
    // Not preceded by NameOp (e.g. inside a string/buffer): rejected.
    let no_op = [
        0x00, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x02, 0x0A, 0x05, 0x0A, 0x00,
    ];
    if parse_s5_bytes(&no_op).is_some() {
        return Err(Error::corrupt(
            "acpi selftest: _S5_ parser accepted a non-Name match",
        ));
    }
    // Longer name segment (_S5_X): rejected.
    let longer = [
        0x08, b'_', b'S', b'5', b'_', b'X', 0x12, 0x06, 0x02, 0x0A, 0x05, 0x0A, 0x00,
    ];
    if parse_s5_bytes(&longer).is_some() {
        return Err(Error::corrupt(
            "acpi selftest: _S5_ parser accepted a longer name",
        ));
    }
    // Package length overruns the table: rejected.
    let truncated = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x3F, 0x02, 0x0A, 0x05];
    if parse_s5_bytes(&truncated).is_some() {
        return Err(Error::corrupt(
            "acpi selftest: _S5_ parser accepted a truncated package",
        ));
    }
    // Element count != 2: rejected.
    let wrong_count = [
        0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x03, 0x0A, 0x05, 0x0A, 0x00,
    ];
    if parse_s5_bytes(&wrong_count).is_some() {
        return Err(Error::corrupt(
            "acpi selftest: _S5_ parser accepted a wrong element count",
        ));
    }
    crate::report!("acpi.selftest", "ok");
    Ok(())
}

// ---------------------------------------------------------------------------
// ACPI shutdown / reset
// ---------------------------------------------------------------------------

/// Power the machine off through the FADT PM1a control register (SLP_TYP from
/// DSDT `_S5_`, SLP_EN set). Falls back to halting when no FADT is present.
pub fn poweroff(info: &AcpiInfo) -> ! {
    let i = info;
    if i.has_fadt && i.pm1a_cnt != 0 {
        let val = ((i.s5_typa as u16) << 10) | (1 << 13);
        // SAFETY: PM1a_CNT_BLK is a 16-bit system I/O port from the FADT.
        unsafe { cpu::outw(i.pm1a_cnt as u16, val) };
    }
    cpu::halt_loop()
}

/// Reset the machine through the FADT reset register when advertised,
/// otherwise fall back to the 8042 keyboard-controller pulse reset.
pub fn reboot(info: &AcpiInfo) -> ! {
    let i = info;
    if i.reset_supported && i.reset_reg.space == 0 && i.reset_reg.address != 0 {
        // SAFETY: system I/O reset port from the FADT.
        unsafe { cpu::outb(i.reset_reg.address as u16, i.reset_value) };
    }
    // SAFETY: classic 8042 pulse-reset line.
    unsafe { cpu::outb(0x64, 0xFE) };
    cpu::halt_loop()
}
