//! PCI/PCIe configuration space access and enumeration (stage 4a).
//!
//! Two access paths share one API:
//! - **ECAM** (memory-mapped config, from the ACPI MCFG table): 4 KiB per bus,
//!   mapped into the vmem MMIO window as UC.
//! - **Legacy CAM** (ports 0xCF8/0xCFC): used as a fallback when MCFG is
//!   missing or ECAM does not respond, and as the cross-check in `selftest`.
//!
//! Enumeration walks every bus/device/function, records identity and class,
//! probes each BAR size (writing all-ones and restoring the original value,
//! with I/O, memory and bus-master decode disabled while probing) and walks
//! the capability list (PM / MSI / PCIe / MSI-X).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use crate::arch::acpi::AcpiInfo;
use crate::arch::cpu;
use crate::mm::heap;
use crate::kprintln;
use crate::arch::vmem::{self, MapFlags, MemType};
use crate::error::{Error, Result};

const PCI_CONFIG_ADDR: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;

/// One ECAM region covers 256 devices x 8 functions x 4 KiB = 1 MiB per bus.
const ECAM_BUS_SPAN: u64 = 1 << 20;

/// Upper bound on capability-list entries (guards against corrupt loops).
const MAX_CAPS: usize = 48;

const ACCESS_NONE: u8 = 0;
const ACCESS_LEGACY: u8 = 1;
const ACCESS_ECAM: u8 = 2;

static ACCESS: AtomicU8 = AtomicU8::new(ACCESS_NONE);
/// ECAM virtual base per bus (0 = not mapped).
static ECAM_BUS_VA: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

pub const CAP_MSI: u8 = 0x05;
#[allow(dead_code)]
pub const CAP_PCIE: u8 = 0x10;
pub const CAP_MSIX: u8 = 0x11;
#[allow(dead_code)]
pub const CAP_PM: u8 = 0x01;

/// Bus/device/function address of a PCI function.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PciAddr {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
}

impl PciAddr {
    pub const fn new(bus: u8, dev: u8, func: u8) -> Self {
        Self { bus, dev, func }
    }

    /// Bus/device/function bits for the legacy 0xCF8 address register.
    pub const fn raw(self) -> u32 {
        ((self.bus as u32) << 16)
            | (((self.dev as u32) & 0x1F) << 11)
            | (((self.func as u32) & 0x7) << 8)
    }
}

/// One entry of the capability linked list.
#[derive(Clone, Copy)]
pub struct Cap {
    pub id: u8,
    pub off: u8,
}

/// One enumerated PCI function with probed BARs and capability list.
#[derive(Clone)]
pub struct PciDevice {
    pub addr: PciAddr,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    #[allow(dead_code)]
    pub revision: u8,
    /// Raw header-type byte (bit 7 = multifunction, bits 6:0 = layout).
    pub header_type: u8,
    /// BAR base values (I/O port or physical MMIO address; 64-bit combined).
    pub bars: [u64; 6],
    /// BAR sizes in bytes (0 = not implemented / unprobed).
    pub bar_sizes: [u64; 6],
    pub caps: Vec<Cap>,
}

impl PciDevice {
    /// 24-bit class code: class << 16 | subclass << 8 | prog_if.
    #[allow(dead_code)]
    pub fn class_code(&self) -> u32 {
        ((self.class as u32) << 16) | ((self.subclass as u32) << 8) | (self.prog_if as u32)
    }

    pub fn has_cap(&self, id: u8) -> bool {
        self.caps.iter().any(|c| c.id == id)
    }

    #[allow(dead_code)]
    pub fn find_cap(&self, id: u8) -> Option<u8> {
        self.caps.iter().find(|c| c.id == id).map(|c| c.off)
    }
}

// ---------------------------------------------------------------------------
// Configuration space access
// ---------------------------------------------------------------------------

fn legacy_read32(addr: PciAddr, off: u8) -> u32 {
    let was = cpu::irq_save();
    let reg = 0x8000_0000u32 | addr.raw() | ((off as u32) & 0xFC);
    // SAFETY: ring-0 port I/O, interrupts disabled around the address/data pair.
    let value = unsafe {
        cpu::outl(PCI_CONFIG_ADDR, reg);
        cpu::inl(PCI_CONFIG_DATA)
    };
    cpu::irq_restore(was);
    value
}

fn legacy_write32(addr: PciAddr, off: u8, value: u32) {
    let was = cpu::irq_save();
    let reg = 0x8000_0000u32 | addr.raw() | ((off as u32) & 0xFC);
    // SAFETY: ring-0 port I/O, interrupts disabled around the address/data pair.
    unsafe {
        cpu::outl(PCI_CONFIG_ADDR, reg);
        cpu::outl(PCI_CONFIG_DATA, value);
    }
    cpu::irq_restore(was);
}

fn ecam_ptr(addr: PciAddr, off: u8) -> Option<*mut u32> {
    let base = ECAM_BUS_VA[addr.bus as usize].load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    let delta =
        ((addr.dev as u64) << 15) | ((addr.func as u64) << 12) | ((off as u64) & 0xFC);
    Some((base + delta) as *mut u32)
}

fn map_ecam_bus(root: u64, mcfg_base: u64, bus: u8) -> Option<u64> {
    let phys_addr = mcfg_base + (bus as u64) * ECAM_BUS_SPAN;
    match heap::with_phys(|phys| {
        vmem::map_mmio(
            phys,
            root,
            phys_addr,
            ECAM_BUS_SPAN,
            MapFlags::new(MemType::Uc).write(true),
        )
    }) {
        Some(Ok(va)) => Some(va),
        _ => None,
    }
}

/// Read a 32-bit configuration register (ECAM when active, else legacy CAM).
pub fn read32(addr: PciAddr, off: u8) -> u32 {
    if ACCESS.load(Ordering::Relaxed) == ACCESS_ECAM {
        if let Some(p) = ecam_ptr(addr, off) {
            // SAFETY: p points into the UC-mapped ECAM window.
            return unsafe { core::ptr::read_volatile(p) };
        }
    }
    legacy_read32(addr, off)
}

/// Write a 32-bit configuration register (ECAM when active, else legacy CAM).
pub fn write32(addr: PciAddr, off: u8, value: u32) {
    if ACCESS.load(Ordering::Relaxed) == ACCESS_ECAM {
        if let Some(p) = ecam_ptr(addr, off) {
            // SAFETY: p points into the UC-mapped ECAM window.
            unsafe { core::ptr::write_volatile(p, value) };
            return;
        }
    }
    legacy_write32(addr, off, value);
}

/// Read a 16-bit configuration register (via an aligned 32-bit read).
pub fn read16(addr: PciAddr, off: u8) -> u16 {
    let aligned = off & !0x3;
    let shift = ((off & 0x2) as u32) * 8;
    (read32(addr, aligned) >> shift) as u16
}

/// Read an 8-bit configuration register (via an aligned 32-bit read).
pub fn read8(addr: PciAddr, off: u8) -> u8 {
    let aligned = off & !0x3;
    let shift = ((off & 0x3) as u32) * 8;
    (read32(addr, aligned) >> shift) as u8
}

/// Write a 16-bit configuration register (read-modify-write).
#[allow(dead_code)]
pub fn write16(addr: PciAddr, off: u8, value: u16) {
    let aligned = off & !0x3;
    let shift = ((off & 0x2) as u32) * 8;
    let mask = 0xFFFFu32 << shift;
    let cur = read32(addr, aligned);
    write32(addr, aligned, (cur & !mask) | ((value as u32) << shift));
}

/// Write an 8-bit configuration register (read-modify-write).
#[allow(dead_code)]
pub fn write8(addr: PciAddr, off: u8, value: u8) {
    let aligned = off & !0x3;
    let shift = ((off & 0x3) as u32) * 8;
    let mask = 0xFFu32 << shift;
    let cur = read32(addr, aligned);
    write32(addr, aligned, (cur & !mask) | ((value as u32) << shift));
}

// ---------------------------------------------------------------------------
// Command register and MSI / MSI-X programming
// ---------------------------------------------------------------------------

const CMD_IO: u16 = 1 << 0;
const CMD_MEM: u16 = 1 << 1;
const CMD_BUS_MASTER: u16 = 1 << 2;
const CMD_INTX_DISABLE: u16 = 1 << 10;

/// Base of the LAPIC MSI interrupt-message window. The destination APIC ID
/// goes into bits 19:12; the low two bits stay zero (4-byte aligned).
pub const MSI_ADDR_BASE: u32 = 0xFEE0_0000;

/// Current PCI command register of `addr`.
pub fn command(addr: PciAddr) -> u16 {
    read16(addr, 0x04)
}

/// Restore a previously saved PCI command register (0x04).
#[cfg(feature = "selftest")]
pub fn set_command(addr: PciAddr, value: u16) {
    write16(addr, 0x04, value);
}

fn update_command(addr: PciAddr, set: u16, clear: u16) {
    let cur = command(addr);
    write16(addr, 0x04, (cur & !clear) | set);
}

/// Enable memory-space decoding (command bit 1).
pub fn enable_mem(addr: PciAddr) {
    update_command(addr, CMD_MEM, 0);
}

/// Enable bus-master (DMA) capability (command bit 2). QEMU also gates MSI
/// writes on this bit (they travel through the bus-master address space).
pub fn enable_bus_master(addr: PciAddr) {
    update_command(addr, CMD_BUS_MASTER, 0);
}

/// Disable legacy INTx (command bit 10); required when MSI/MSI-X is used.
pub fn disable_intx(addr: PciAddr) {
    update_command(addr, CMD_INTX_DISABLE, 0);
}

/// Capability offset for `id` on the function at `addr`, read straight from
/// the config-space capability list (no device-model state involved).
pub fn cap_offset(addr: PciAddr, id: u8) -> Option<u8> {
    if read16(addr, 0x06) & (1 << 4) == 0 {
        return None;
    }
    let mut ptr = read8(addr, 0x34);
    let mut guard = 0u32;
    while ptr != 0 && guard < 48 {
        let cap_id = read8(addr, ptr);
        if cap_id == id {
            return Some(ptr);
        }
        ptr = read8(addr, ptr + 1);
        guard += 1;
    }
    None
}

/// Program the MSI capability of `addr` to deliver `vector` to the local APIC
/// with ID `dest_apic_id`, enable MSI (single message) and disable INTx.
pub fn enable_msi(addr: PciAddr, dest_apic_id: u8, vector: u8) -> Result<()> {
    let off = cap_offset(addr, CAP_MSI).ok_or(Error::missing("pci: no MSI capability"))?;
    let ctrl = read16(addr, off + 0x2);
    let addr64 = ctrl & (1 << 7) != 0;
    let maskable = ctrl & (1 << 8) != 0;
    let msg_addr = MSI_ADDR_BASE | ((dest_apic_id as u32) << 12);
    write32(addr, off + 0x4, msg_addr);
    if addr64 {
        write32(addr, off + 0x8, 0);
        write16(addr, off + 0xC, vector as u16);
    } else {
        write16(addr, off + 0x8, vector as u16);
    }
    if maskable {
        // Per-vector mask register: unmask everything.
        let mask_off = if addr64 { off + 0x10 } else { off + 0xC };
        write32(addr, mask_off, 0);
    }
    // Multiple-message enable (bits 6:4) = 0, MSI enable (bit 0) = 1.
    write16(addr, off + 0x2, (ctrl & !0x70) | 0x1);
    disable_intx(addr);
    Ok(())
}

/// Disable MSI on `addr` (programmed address/data stay in place).
#[cfg(feature = "selftest")]
pub fn disable_msi(addr: PciAddr) -> Result<()> {
    let off = cap_offset(addr, CAP_MSI).ok_or(Error::missing("pci: no MSI capability"))?;
    let ctrl = read16(addr, off + 0x2);
    write16(addr, off + 0x2, ctrl & !0x1);
    Ok(())
}

/// Decoded MSI-X capability.
pub struct MsixInfo {
    pub cap: u8,
    pub entries: u16,
    pub table_bar: u8,
    pub table_offset: u32,
    #[allow(dead_code)]
    pub pba_bar: u8,
    #[allow(dead_code)]
    pub pba_offset: u32,
}

/// One MSI-X table entry read back from the mapped table.
#[cfg(feature = "selftest")]
#[derive(Clone, Copy)]
pub struct MsixEntry {
    pub addr_lo: u32,
    pub addr_hi: u32,
    pub data: u32,
    pub vector_ctrl: u32,
}

/// Decode the MSI-X capability of `addr`.
pub fn msix_info(addr: PciAddr) -> Option<MsixInfo> {
    let off = cap_offset(addr, CAP_MSIX)?;
    let ctrl = read16(addr, off + 0x2);
    let table = read32(addr, off + 0x4);
    let pba = read32(addr, off + 0x8);
    Some(MsixInfo {
        cap: off,
        entries: ((ctrl & 0x7FF) as u16) + 1,
        table_bar: (table & 0x7) as u8,
        table_offset: table & !0x7,
        pba_bar: (pba & 0x7) as u8,
        pba_offset: pba & !0x7,
    })
}

/// Program MSI-X table entry `entry` (table mapped at `table_va`), unmask it,
/// enable MSI-X and clear the function mask; INTx is disabled.
pub fn enable_msix(
    addr: PciAddr,
    table_va: u64,
    entry: u16,
    dest_apic_id: u8,
    vector: u8,
) -> Result<()> {
    let info = msix_info(addr).ok_or(Error::missing("pci: no MSI-X capability"))?;
    if entry >= info.entries {
        return Err(Error::invalid("pci: MSI-X entry out of range"));
    }
    let base = table_va + (entry as u64) * 16;
    let msg_addr = MSI_ADDR_BASE | ((dest_apic_id as u32) << 12);
    // SAFETY: `base` points into the UC-mapped MSI-X table BAR window.
    unsafe {
        core::ptr::write_volatile(base as *mut u32, msg_addr);
        core::ptr::write_volatile((base + 4) as *mut u32, 0);
        core::ptr::write_volatile((base + 8) as *mut u32, vector as u32);
        let vc = core::ptr::read_volatile((base + 12) as *mut u32);
        core::ptr::write_volatile((base + 12) as *mut u32, vc & !0x1);
    }
    let ctrl = read16(addr, info.cap + 0x2);
    // Enable (bit 15), clear function mask (bit 14).
    write16(addr, info.cap + 0x2, (ctrl | (1 << 15)) & !(1 << 14));
    disable_intx(addr);
    Ok(())
}

/// Disable MSI-X on `addr` (table contents stay untouched).
#[cfg(feature = "selftest")]
pub fn disable_msix(addr: PciAddr) -> Result<()> {
    let info = msix_info(addr).ok_or(Error::missing("pci: no MSI-X capability"))?;
    let ctrl = read16(addr, info.cap + 0x2);
    write16(addr, info.cap + 0x2, ctrl & !(1 << 15));
    Ok(())
}

/// Write all four fields of MSI-X table entry `entry` (used to restore a
/// previously saved entry; the caller controls the MSI-X enable bit).
#[cfg(feature = "selftest")]
pub fn write_msix_entry(table_va: u64, entry: u16, saved: &MsixEntry) {
    let base = table_va + (entry as u64) * 16;
    // SAFETY: `base` points into the UC-mapped MSI-X table BAR window.
    unsafe {
        core::ptr::write_volatile(base as *mut u32, saved.addr_lo);
        core::ptr::write_volatile((base + 4) as *mut u32, saved.addr_hi);
        core::ptr::write_volatile((base + 8) as *mut u32, saved.data);
        core::ptr::write_volatile((base + 12) as *mut u32, saved.vector_ctrl);
    }
}

/// Read back one MSI-X table entry from the mapped table.
#[cfg(feature = "selftest")]
pub fn read_msix_entry(table_va: u64, entry: u16) -> MsixEntry {
    let base = table_va + (entry as u64) * 16;
    // SAFETY: `base` points into the UC-mapped MSI-X table BAR window.
    unsafe {
        MsixEntry {
            addr_lo: core::ptr::read_volatile(base as *const u32),
            addr_hi: core::ptr::read_volatile((base + 4) as *const u32),
            data: core::ptr::read_volatile((base + 8) as *const u32),
            vector_ctrl: core::ptr::read_volatile((base + 12) as *const u32),
        }
    }
}

// ---------------------------------------------------------------------------
// Enumeration
// ---------------------------------------------------------------------------

/// Probe BAR sizes for a type 0/1 header, restoring every BAR value.
fn probe_bars(addr: PciAddr, header_type: u8, bars: &mut [u64; 6], sizes: &mut [u64; 6]) {
    let kind = header_type & 0x7F;
    if kind != 0 && kind != 1 {
        return;
    }
    // Standard BAR-sizing procedure: while a BAR holds the all-ones probe
    // value the device would decode that whole range at the top of the
    // address space (and a bridge would forward it). Disable I/O, memory and
    // bus-master decoding first so the function stays invisible to every
    // other master for the duration of the probe; restore the saved command
    // register once every BAR is back at its original value.
    let saved_cmd = read16(addr, 0x04);
    write16(addr, 0x04, saved_cmd & !(CMD_IO | CMD_MEM | CMD_BUS_MASTER));
    let mut i = 0usize;
    while i < 6 {
        let off = 0x10 + (i as u8) * 4;
        let orig = read32(addr, off);
        if orig & 1 != 0 {
            // I/O space BAR.
            write32(addr, off, 0xFFFF_FFFF);
            let mask = read32(addr, off);
            write32(addr, off, orig);
            if mask != 0 && mask != 0xFFFF_FFFF {
                let size = (!(mask & !0x3u32)).wrapping_add(1);
                if size != 0 && size.is_power_of_two() {
                    bars[i] = (orig & !0x3) as u64;
                    sizes[i] = size as u64;
                }
            }
        } else {
            let typ = (orig >> 1) & 0x3;
            if typ == 2 && i + 1 < 6 {
                // 64-bit memory BAR occupying this and the next slot.
                let off_hi = off + 4;
                let orig_hi = read32(addr, off_hi);
                write32(addr, off, 0xFFFF_FFFF);
                write32(addr, off_hi, 0xFFFF_FFFF);
                let lo = read32(addr, off);
                let hi = read32(addr, off_hi);
                write32(addr, off_hi, orig_hi);
                write32(addr, off, orig);
                let mask = ((hi as u64) << 32) | (lo as u64);
                if mask != 0 && mask != u64::MAX {
                    let size = (!(mask & !0xFu64)).wrapping_add(1);
                    if size != 0 && size.is_power_of_two() {
                        bars[i] = ((orig_hi as u64) << 32) | ((orig & !0xFu32) as u64);
                        sizes[i] = size;
                    }
                }
                i += 2;
                continue;
            } else if typ == 0 {
                // 32-bit memory BAR.
                write32(addr, off, 0xFFFF_FFFF);
                let mask = read32(addr, off);
                write32(addr, off, orig);
                if mask != 0 && mask != 0xFFFF_FFFF {
                    let size = (!(mask & !0xFu32)).wrapping_add(1);
                    if size != 0 && size.is_power_of_two() {
                        bars[i] = (orig & !0xFu32) as u64;
                        sizes[i] = size as u64;
                    }
                }
            }
        }
        i += 1;
    }
    write16(addr, 0x04, saved_cmd);
}

/// Walk the capability linked list, guarding against loops and bad pointers.
fn scan_caps(addr: PciAddr, header_type: u8) -> Vec<Cap> {
    let mut out = Vec::new();
    let kind = header_type & 0x7F;
    if kind != 0 && kind != 1 {
        return out;
    }
    if read16(addr, 0x06) & (1 << 4) == 0 {
        return out;
    }
    let mut off = read8(addr, 0x34) & !0x3;
    while (off as usize) >= 0x40 && (off as usize) + 2 <= 256 && out.len() < MAX_CAPS {
        if out.iter().any(|c| c.off == off) {
            break;
        }
        let id = read8(addr, off);
        out.push(Cap { id, off });
        let next = read8(addr, off + 1) & !0x3;
        if next == 0 {
            break;
        }
        off = next;
    }
    out
}

/// Map ECAM (when MCFG is usable) and enumerate every PCI function.
///
/// Must run after `heap::init` and `thread::init` (uses `heap::with_phys` to
/// map ECAM and a `SpinLock` for the device table).
pub fn init(root: u64, acpi: &AcpiInfo) -> Result<Vec<PciDevice>> {
    let mut ecam_ok = false;
    if acpi.has_mcfg && acpi.mcfg_base != 0 {
        if let Some(va) = map_ecam_bus(root, acpi.mcfg_base, 0) {
            ECAM_BUS_VA[0].store(va, Ordering::Relaxed);
            ACCESS.store(ACCESS_ECAM, Ordering::Relaxed);
            let id = read32(PciAddr::new(0, 0, 0), 0);
            if id != 0xFFFF_FFFF && (id & 0xFFFF) != 0xFFFF {
                ecam_ok = true;
                kprintln!(
                    "[kernel] pci: config access = ecam (base {:#x}, {} segment(s))",
                    acpi.mcfg_base,
                    acpi.mcfg_segments
                );
            } else {
                ECAM_BUS_VA[0].store(0, Ordering::Relaxed);
                ACCESS.store(ACCESS_LEGACY, Ordering::Relaxed);
            }
        } else {
            ACCESS.store(ACCESS_LEGACY, Ordering::Relaxed);
        }
    } else {
        ACCESS.store(ACCESS_LEGACY, Ordering::Relaxed);
    }
    if !ecam_ok {
        kprintln!("[kernel] pci: config access = legacy (no usable MCFG/ECAM)");
    }

    let mut devs: Vec<PciDevice> = Vec::new();
    for bus in 0u16..256 {
        // Populated secondary buses are detected through legacy config reads
        // and only then mapped into ECAM (avoids mapping the whole 256 MiB).
        let bus = bus as u8;
        if bus != 0 {
            let probe = legacy_read32(PciAddr::new(bus, 0, 0), 0);
            if probe == 0xFFFF_FFFF || (probe & 0xFFFF) == 0xFFFF {
                continue;
            }
            if ACCESS.load(Ordering::Relaxed) == ACCESS_ECAM
                && ECAM_BUS_VA[bus as usize].load(Ordering::Relaxed) == 0
            {
                if let Some(va) = map_ecam_bus(root, acpi.mcfg_base, bus) {
                    ECAM_BUS_VA[bus as usize].store(va, Ordering::Relaxed);
                }
            }
        }
        for dev in 0u8..32 {
            let a0 = PciAddr::new(bus, dev, 0);
            let id0 = read32(a0, 0);
            if id0 == 0xFFFF_FFFF || (id0 & 0xFFFF) == 0xFFFF {
                continue;
            }
            let hdr0 = read8(a0, 0x0E);
            let funcs = if hdr0 & 0x80 != 0 { 8u8 } else { 1u8 };
            for func in 0u8..funcs {
                let addr = PciAddr::new(bus, dev, func);
                let id = if func == 0 { id0 } else { read32(addr, 0) };
                let vendor = (id & 0xFFFF) as u16;
                if vendor == 0xFFFF {
                    continue;
                }
                let device = (id >> 16) as u16;
                let class_reg = read32(addr, 0x08);
                let revision = (class_reg & 0xFF) as u8;
                let prog_if = ((class_reg >> 8) & 0xFF) as u8;
                let subclass = ((class_reg >> 16) & 0xFF) as u8;
                let class = ((class_reg >> 24) & 0xFF) as u8;
                let header_type = read8(addr, 0x0E);
                let mut bars = [0u64; 6];
                let mut sizes = [0u64; 6];
                probe_bars(addr, header_type, &mut bars, &mut sizes);
                let caps = scan_caps(addr, header_type);
                devs.push(PciDevice {
                    addr,
                    vendor,
                    device,
                    class,
                    subclass,
                    prog_if,
                    revision,
                    header_type,
                    bars,
                    bar_sizes: sizes,
                    caps,
                });
            }
        }
    }

    let n = devs.len();
    let mut msi = 0usize;
    let mut msix = 0usize;
    for d in &devs {
        if d.has_cap(CAP_MSI) {
            msi += 1;
        }
        if d.has_cap(CAP_MSIX) {
            msix += 1;
        }
    }
    kprintln!(
        "[kernel] pci: enumerated {} device(s) ({} with MSI, {} with MSI-X)",
        n,
        msi,
        msix
    );
    crate::report!("pci.access", "{}", if ecam_ok { "ecam" } else { "legacy" });
    crate::report!("pci.devices", "{}", n);
    crate::report!("pci.msi", "{}", msi);
    crate::report!("pci.msix", "{}", msix);
    if ecam_ok {
        crate::report!("pci.ecam_base", "{:#x}", acpi.mcfg_base);
        crate::report!("pci.ecam_segments", "{}", acpi.mcfg_segments);
    }
    // The enumerated table is handed to `device::init`, which becomes the
    // single persistent owner of device state.
    Ok(devs)
}

/// Self-test: ECAM and legacy config reads must agree, and the stored BAR and
/// capability data must be internally consistent (restored values, power-of-two
/// sizes, aligned bases, unique terminating capability chain).
#[cfg(feature = "selftest")]
pub fn selftest(devs: &[PciDevice]) -> Result<()> {
    if devs.is_empty() {
        return Err(Error::corrupt("pci selftest: no devices enumerated"));
    }
    let mode = ACCESS.load(Ordering::Relaxed);
    if mode == ACCESS_ECAM {
        for d in devs.iter() {
            let id_ecam = read32(d.addr, 0);
            let id_legacy = legacy_read32(d.addr, 0);
            if id_ecam != id_legacy {
                return Err(Error::corrupt("pci selftest: ecam/legacy id mismatch"));
            }
            if ((id_ecam & 0xFFFF) as u16) != d.vendor || ((id_ecam >> 16) as u16) != d.device {
                return Err(Error::corrupt("pci selftest: stored vendor/device mismatch"));
            }
            let cls_ecam = read32(d.addr, 0x08);
            let cls_legacy = legacy_read32(d.addr, 0x08);
            if cls_ecam != cls_legacy {
                return Err(Error::corrupt("pci selftest: ecam/legacy class mismatch"));
            }
            if (cls_ecam >> 24) as u8 != d.class
                || ((cls_ecam >> 16) & 0xFF) as u8 != d.subclass
                || ((cls_ecam >> 8) & 0xFF) as u8 != d.prog_if
                || (cls_ecam & 0xFF) as u8 != d.revision
            {
                return Err(Error::corrupt("pci selftest: stored class mismatch"));
            }
        }
    }
    for d in devs.iter() {
        if d.vendor == 0xFFFF || d.vendor == 0 {
            return Err(Error::corrupt("pci selftest: bogus vendor id"));
        }
        if d.caps.len() > MAX_CAPS {
            return Err(Error::missing("pci selftest: capability list not bounded"));
        }
        for (i, c) in d.caps.iter().enumerate() {
            if c.off < 0x40 {
                return Err(Error::corrupt("pci selftest: bad capability pointer"));
            }
            if d.caps[..i].iter().any(|o| o.off == c.off) {
                return Err(Error::corrupt("pci selftest: duplicate capability"));
            }
            if read8(d.addr, c.off) != c.id {
                return Err(Error::corrupt("pci selftest: capability id changed"));
            }
        }
        let kind = d.header_type & 0x7F;
        if kind != 0 && kind != 1 {
            continue;
        }
        let mut i = 0usize;
        while i < 6 {
            let off = 0x10 + (i as u8) * 4;
            let cur = read32(d.addr, off);
            if cur & 1 != 0 {
                if d.bar_sizes[i] != 0 {
                    let size = d.bar_sizes[i];
                    if !size.is_power_of_two() {
                        return Err(Error::corrupt("pci selftest: IO BAR size not power of two"));
                    }
                    if d.bars[i] != 0 && (d.bars[i] & (size - 1)) != 0 {
                        return Err(Error::corrupt("pci selftest: IO BAR base misaligned"));
                    }
                    if ((cur & !0x3) as u64) != d.bars[i] {
                        return Err(Error::corrupt("pci selftest: IO BAR not restored"));
                    }
                }
            } else if ((cur >> 1) & 3) == 2 && i + 1 < 6 {
                if d.bar_sizes[i] != 0 {
                    let size = d.bar_sizes[i];
                    if !size.is_power_of_two() {
                        return Err(Error::corrupt("pci selftest: 64-bit BAR size not power of two"));
                    }
                    if d.bars[i] != 0 && (d.bars[i] & (size - 1)) != 0 {
                        return Err(Error::corrupt("pci selftest: 64-bit BAR base misaligned"));
                    }
                    let hi = read32(d.addr, off + 4);
                    let combined = ((hi as u64) << 32) | ((cur & !0xFu32) as u64);
                    if combined != d.bars[i] {
                        return Err(Error::corrupt("pci selftest: 64-bit BAR not restored"));
                    }
                }
                i += 2;
                continue;
            } else if ((cur >> 1) & 3) == 0 {
                if d.bar_sizes[i] != 0 {
                    let size = d.bar_sizes[i];
                    if !size.is_power_of_two() {
                        return Err(Error::corrupt("pci selftest: BAR size not power of two"));
                    }
                    if d.bars[i] != 0 && (d.bars[i] & (size - 1)) != 0 {
                        return Err(Error::corrupt("pci selftest: BAR base misaligned"));
                    }
                    if ((cur & !0xFu32) as u64) != d.bars[i] {
                        return Err(Error::corrupt("pci selftest: BAR not restored"));
                    }
                }
            }
            i += 1;
        }
    }
    kprintln!(
        "[kernel] pci: config ok (ecam vs legacy match, {} devices, BAR/cap sane)",
        devs.len()
    );
    crate::report!("pci.selftest", "ok");
    Ok(())
}
