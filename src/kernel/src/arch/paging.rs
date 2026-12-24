//! Kernel-owned 4-level page tables, higher-half direct map and memory
//! protection.
//!
//! The kernel is linked in the higher half at `PHYS_MAP_BASE + 0x0400_0000`
//! (`0xFFFF_8000_0400_0000`). `init()` replaces the entry stub's bootstrap
//! tables with a fresh address space:
//!
//! - high-half direct map: every usable RAM descriptor is mapped at
//!   `PHYS_MAP_BASE + phys` as WB, RW, NX (2 MiB pages where possible),
//!   covering the full physical range reported by the firmware (> 4 GiB too);
//! - kernel `.text`: WB, R-X; `.rodata`: WB, R--, NX; `.data`/`.bss`/stack:
//!   WB, RW-, NX; the stack guard page is left non-present;
//! - low identity mappings only where the firmware hand-off or device MMIO
//!   needs them: `BootConfig` + memory map buffer pages (WB, RW, NX) and,
//!   added later through `map_extra`, ACPI tables (WB) and LAPIC/IOAPIC/HPET
//!   MMIO windows (UC);
//! - page 0 stays non-present (null-pointer guard).
//!
//! The framebuffer is mapped later through the `vmem` MMIO window (WC).
//! `init()` also turns on `EFER.NXE`, `CR0.WP` and (when CPUID advertises it)
//! PCID, loads CR3 (flushing all TLB entries) and reports the result.
//! `selftest()` proves the W^X / NULL / guard protections with recoverable
//! #PF probes; `vmem::selftest()` covers direct-map double mapping, PAT
//! attributes, RW/NX, SMEP/SMAP and 2 MiB split/merge.

use core::mem::size_of;
use core::ptr;

use boot_abi::{BootConfig, PAGE_SIZE, PHYS_MAP_BASE};

use crate::arch::cpu;
use crate::error::{Error, Result};
#[cfg(feature = "selftest")]
use crate::kprintln;

/// Physical page source for the arch layer (page tables, ACPI table pages,
/// MMIO window mappings). Defined here and implemented by
/// `mm::mem::PhysAllocator`, so `arch` never names `mm` and the dependency
/// only runs `mm -> arch`.
pub trait PageAlloc {
    /// Allocate `pages` contiguous physical pages; returns the physical base.
    fn allocate(&mut self, pages: usize) -> Option<u64>;
    /// Allocate `pages` contiguous pages aligned to `align` bytes.
    #[cfg(feature = "selftest")]
    fn allocate_aligned(&mut self, pages: usize, align: u64) -> Option<u64>;
    /// Release `pages` pages previously returned by `allocate`; false on
    /// invalid/double free.
    #[cfg(feature = "selftest")]
    fn deallocate(&mut self, addr: u64, pages: usize) -> bool;
    /// Currently free pages (diagnostics / self-tests).
    #[cfg(feature = "selftest")]
    fn free_pages(&self) -> usize;
}

const PAGE_MASK: u64 = !(PAGE_SIZE - 1);
const HUGE_SIZE: u64 = 0x20_0000;

pub const PTE_PRESENT: u64 = 1 << 0;
pub const PTE_WRITABLE: u64 = 1 << 1;
pub const PTE_USER: u64 = 1 << 2;
pub const PTE_PWT: u64 = 1 << 3;
pub const PTE_PCD: u64 = 1 << 4;
pub const PTE_ACCESSED: u64 = 1 << 5;
pub const PTE_DIRTY: u64 = 1 << 6;
/// Bit 7 is PAT in a 4 KiB PTE and PS (page size) in a PDE/PDPTE.
pub const PTE_PAT: u64 = 1 << 7;
pub const PTE_PS: u64 = 1 << 7;
/// PAT bit in a 2 MiB / 1 GiB leaf entry (bit 12).
pub const PTE_HUGE_PAT: u64 = 1 << 12;
pub const PTE_NX: u64 = 1 << 63;
pub const PTE_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

// Leaf flag sets (PTE_PRESENT is added by the mapper).
pub const F_RO_NX: u64 = PTE_NX;
pub const F_RW_NX: u64 = PTE_WRITABLE | PTE_NX;
pub const F_TEXT: u64 = 0; // R-X
/// Uncached (PWT + PCD), RW, NX.
pub const F_UC_RW_NX: u64 = PTE_WRITABLE | PTE_NX | PTE_PWT | PTE_PCD;

pub struct PagingInfo {
    pub root: u64,
    pub cr3: u64,
    pub table_pages: usize,
    pub mapped_2m: usize,
    pub mapped_4k: usize,
    pub nx: bool,
    pub wp: bool,
}

/// Physical address -> high-half direct-map virtual address.
#[inline]
pub const fn phys_to_virt(phys: u64) -> u64 {
    PHYS_MAP_BASE + phys
}

/// High-half direct-map virtual address -> physical address.
#[inline]
pub const fn virt_to_phys(vaddr: u64) -> Option<u64> {
    if vaddr >= PHYS_MAP_BASE {
        Some(vaddr - PHYS_MAP_BASE)
    } else {
        None
    }
}

#[inline]
pub(super) fn canonical_ok(vaddr: u64) -> bool {
    let top = vaddr >> 47;
    top == 0 || top == 0x1FFFF
}

#[inline]
fn pml4_index(vaddr: u64) -> usize {
    ((vaddr >> 39) & 0x1FF) as usize
}
#[inline]
fn pdpt_index(vaddr: u64) -> usize {
    ((vaddr >> 30) & 0x1FF) as usize
}
#[inline]
fn pd_index(vaddr: u64) -> usize {
    ((vaddr >> 21) & 0x1FF) as usize
}
#[inline]
fn pt_index(vaddr: u64) -> usize {
    ((vaddr >> 12) & 0x1FF) as usize
}

#[inline]
fn table_ptr(entry: u64) -> *mut u64 {
    // Page-table pages are physical addresses stored in entries; software
    // accesses them through the high-half direct map.
    phys_to_virt(entry & PTE_ADDR_MASK) as *mut u64
}

#[inline]
unsafe fn read_entry(table: *mut u64, index: usize) -> u64 {
    ptr::read_volatile(table.add(index))
}

#[inline]
unsafe fn write_entry(table: *mut u64, index: usize, value: u64) {
    ptr::write_volatile(table.add(index), value);
}

unsafe fn zero_phys_page(paddr: u64) {
    let p = phys_to_virt(paddr) as *mut u8;
    let mut i = 0usize;
    while i < PAGE_SIZE as usize {
        ptr::write_volatile(p.add(i), 0);
        i += 1;
    }
}

fn is_ram_like(ty: u32) -> bool {
    matches!(
        ty,
        boot_abi::EFI_LOADER_CODE
            | boot_abi::EFI_LOADER_DATA
            | boot_abi::EFI_BOOT_SERVICES_CODE
            | boot_abi::EFI_BOOT_SERVICES_DATA
            | boot_abi::EFI_RUNTIME_SERVICES_CODE
            | boot_abi::EFI_RUNTIME_SERVICES_DATA
            | boot_abi::EFI_CONVENTIONAL_MEMORY
            | boot_abi::EFI_ACPI_RECLAIM_MEMORY
            | boot_abi::EFI_ACPI_MEMORY_NVS
            | boot_abi::EFI_PAL_CODE
    )
}

struct Mapper<'a> {
    alloc: &'a mut dyn PageAlloc,
    root: u64,
    table_pages: usize,
    mapped_2m: usize,
    mapped_4k: usize,
}

impl<'a> Mapper<'a> {
    fn new(alloc: &'a mut dyn PageAlloc) -> Result<Self> {
        let root = alloc
            .allocate(1)
            .ok_or(Error::exhausted("out of physical memory for PML4"))?;
        // SAFETY: fresh page from conventional RAM, reachable through the
        // direct map (bootstrap tables map phys 0..4 GiB high before this).
        unsafe { zero_phys_page(root) };
        Ok(Self {
            alloc,
            root,
            table_pages: 1,
            mapped_2m: 0,
            mapped_4k: 0,
        })
    }

    unsafe fn new_table(&mut self) -> Result<u64> {
        let page = self
            .alloc
            .allocate(1)
            .ok_or(Error::exhausted("out of physical memory for page tables"))?;
        zero_phys_page(page);
        self.table_pages += 1;
        Ok(page)
    }

    /// Return the page-directory table for `vaddr`, allocating PML4/PDPT/PD
    /// entries as needed. Splits nothing (we never create 1 GiB leaves).
    /// `user` sets the effective U/S bit on every level walked: x86 ANDs the
    /// U/S bit across PML4E/PDPTE/PDE/PTE, so a user leaf needs USER in all
    /// intermediate entries too (SMEP/SMAP only apply to effective user pages).
    unsafe fn ensure_pd(&mut self, vaddr: u64, user: bool) -> Result<*mut u64> {
        let pml4 = phys_to_virt(self.root) as *mut u64;
        let i4 = pml4_index(vaddr);
        let mut e4 = read_entry(pml4, i4);
        if e4 & PTE_PRESENT == 0 {
            let t = self.new_table()?;
            e4 = t | PTE_PRESENT | PTE_WRITABLE | if user { PTE_USER } else { 0 };
            write_entry(pml4, i4, e4);
        } else if user && e4 & PTE_USER == 0 {
            e4 |= PTE_USER;
            write_entry(pml4, i4, e4);
        }
        let pdpt = table_ptr(e4);
        let i3 = pdpt_index(vaddr);
        let mut e3 = read_entry(pdpt, i3);
        if e3 & PTE_PRESENT == 0 {
            let t = self.new_table()?;
            e3 = t | PTE_PRESENT | PTE_WRITABLE | if user { PTE_USER } else { 0 };
            write_entry(pdpt, i3, e3);
        } else if e3 & PTE_PS != 0 {
            return Err(Error::corrupt("unexpected 1 GiB mapping"));
        } else if user && e3 & PTE_USER == 0 {
            e3 |= PTE_USER;
            write_entry(pdpt, i3, e3);
        }
        Ok(table_ptr(e3))
    }

    /// Return a pointer to the 4 KiB PTE covering `vaddr`, allocating/splitting
    /// intermediate tables as needed.
    unsafe fn prepare_4k(&mut self, vaddr: u64, user: bool) -> Result<*mut u64> {
        let pd = self.ensure_pd(vaddr, user)?;
        let i2 = pd_index(vaddr);
        let mut e2 = read_entry(pd, i2);
        if e2 & PTE_PRESENT != 0 && e2 & PTE_PS != 0 {
            // Split the 2 MiB leaf into 512 x 4 KiB leaves, preserving its
            // physical base and permission/memory-type bits.
            let mut flags = PTE_PRESENT
                | (e2
                    & (PTE_WRITABLE
                        | PTE_USER
                        | PTE_PWT
                        | PTE_PCD
                        | PTE_ACCESSED
                        | PTE_DIRTY
                        | PTE_NX));
            if e2 & PTE_HUGE_PAT != 0 {
                flags |= PTE_PAT;
            }
            let base = e2 & PTE_ADDR_MASK & !(HUGE_SIZE - 1);
            let pt = self.new_table()?;
            let pt_virt = phys_to_virt(pt) as *mut u64;
            let mut i = 0usize;
            while i < 512 {
                let leaf = (base + (i as u64) * PAGE_SIZE) | flags;
                write_entry(pt_virt, i, leaf);
                i += 1;
            }
            let mut pde = pt | PTE_PRESENT | PTE_WRITABLE | (e2 & PTE_USER);
            if user {
                pde |= PTE_USER;
            }
            write_entry(pd, i2, pde);
            e2 = pde;
            self.mapped_2m = self.mapped_2m.saturating_sub(1);
            self.mapped_4k += 512;
        } else if e2 & PTE_PRESENT == 0 {
            let pt = self.new_table()?;
            let pde = pt | PTE_PRESENT | PTE_WRITABLE | if user { PTE_USER } else { 0 };
            write_entry(pd, i2, pde);
            e2 = pde;
        } else if user && e2 & PTE_USER == 0 {
            e2 |= PTE_USER;
            write_entry(pd, i2, e2);
        }
        let pt = table_ptr(e2);
        Ok(pt.add(pt_index(vaddr)))
    }

    unsafe fn map_4k(&mut self, vaddr: u64, paddr: u64, flags: u64) -> Result<()> {
        let user = flags & PTE_USER != 0;
        let pte = self.prepare_4k(vaddr, user)?;
        let leaf = (paddr & PAGE_MASK) | PTE_PRESENT | flags;
        ptr::write_volatile(pte, leaf);
        cpu::invlpg(vaddr);
        self.mapped_4k += 1;
        Ok(())
    }

    /// Try to install a 2 MiB leaf. Returns `false` when a lower-level page
    /// table already exists for this slot (caller falls back to 4 KiB pages).
    unsafe fn map_2m(&mut self, vaddr: u64, paddr: u64, flags: u64) -> Result<bool> {
        let user = flags & PTE_USER != 0;
        let pd = self.ensure_pd(vaddr, user)?;
        let i2 = pd_index(vaddr);
        let e2 = read_entry(pd, i2);
        if e2 & PTE_PRESENT != 0 && e2 & PTE_PS == 0 {
            return Ok(false);
        }
        let leaf = (paddr & PTE_ADDR_MASK & !(HUGE_SIZE - 1)) | flags | PTE_PRESENT | PTE_PS;
        write_entry(pd, i2, leaf);
        cpu::invlpg(vaddr);
        self.mapped_2m += 1;
        Ok(true)
    }

    /// Map `len` bytes starting at virtual `vaddr` to physical `paddr`
    /// (`vaddr` and `paddr` must have the same page offset). Uses 2 MiB leaves
    /// when `use_huge` is set and both sides are 2 MiB aligned; otherwise
    /// splits/creates 4 KiB leaves.
    fn map_range(
        &mut self,
        vaddr: u64,
        paddr: u64,
        len: u64,
        flags: u64,
        use_huge: bool,
    ) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        if (vaddr & (PAGE_SIZE - 1)) != (paddr & (PAGE_SIZE - 1)) {
            return Err(Error::invalid(
                "map_range: vaddr/paddr page offset mismatch",
            ));
        }
        let vend_un = vaddr
            .checked_add(len)
            .ok_or(Error::invalid("mapping end overflow"))?;
        let _pend_un = paddr
            .checked_add(len)
            .ok_or(Error::invalid("mapping end overflow"))?;
        if !canonical_ok(vaddr) || !canonical_ok(vend_un - 1) {
            return Err(Error::invalid("mapping range is not canonical"));
        }
        let start_v = vaddr & PAGE_MASK;
        let start_p = paddr & PAGE_MASK;
        let end_v = vend_un
            .checked_add(PAGE_SIZE - 1)
            .ok_or(Error::invalid("mapping end overflow"))?
            & PAGE_MASK;
        let total = end_v - start_v;
        let mut off = 0u64;
        // SAFETY: page-table pointers belong to this address space.
        unsafe {
            while off < total {
                let v = start_v + off;
                let p = start_p + off;
                if use_huge
                    && (v & (HUGE_SIZE - 1)) == 0
                    && (p & (HUGE_SIZE - 1)) == 0
                    && off + HUGE_SIZE <= total
                    && self.map_2m(v, p, flags)?
                {
                    off += HUGE_SIZE;
                    continue;
                }
                self.map_4k(v, p, flags)?;
                off += PAGE_SIZE;
            }
        }
        Ok(())
    }

    /// Walk existing tables to the PD entry for `vaddr` (no allocation).
    unsafe fn existing_pd(&self, vaddr: u64) -> Option<*mut u64> {
        let pml4 = phys_to_virt(self.root) as *mut u64;
        let e4 = read_entry(pml4, pml4_index(vaddr));
        if e4 & PTE_PRESENT == 0 {
            return None;
        }
        let pdpt = table_ptr(e4);
        let e3 = read_entry(pdpt, pdpt_index(vaddr));
        if e3 & PTE_PRESENT == 0 || e3 & PTE_PS != 0 {
            return None;
        }
        Some(table_ptr(e3))
    }

    unsafe fn unmap_page(&mut self, vaddr: u64) -> Result<bool> {
        let v = vaddr & PAGE_MASK;
        let pd = match self.existing_pd(v) {
            Some(pd) => pd,
            None => return Ok(false),
        };
        let i2 = pd_index(v);
        let e2 = read_entry(pd, i2);
        if e2 & PTE_PRESENT == 0 {
            return Ok(false);
        }
        let pte = if e2 & PTE_PS != 0 {
            self.prepare_4k(v, e2 & PTE_USER != 0)?
        } else {
            table_ptr(e2).add(pt_index(v))
        };
        let old = ptr::read_volatile(pte);
        if old & PTE_PRESENT == 0 {
            return Ok(false);
        }
        ptr::write_volatile(pte, 0);
        cpu::invlpg(v);
        self.mapped_4k = self.mapped_4k.saturating_sub(1);
        Ok(true)
    }

    unsafe fn unmap_range_impl(&mut self, vaddr: u64, len: u64) -> Result<usize> {
        if len == 0 {
            return Ok(0);
        }
        let start = vaddr & PAGE_MASK;
        let end = vaddr
            .checked_add(len)
            .ok_or(Error::invalid("unmap range overflow"))?
            .checked_add(PAGE_SIZE - 1)
            .ok_or(Error::invalid("unmap range overflow"))?
            & PAGE_MASK;
        let mut v = start;
        let mut count = 0usize;
        while v < end {
            // Whole 2 MiB aligned range: drop a huge leaf directly.
            if (v & (HUGE_SIZE - 1)) == 0 && v.checked_add(HUGE_SIZE).is_some_and(|e| e <= end) {
                if let Some(pd) = self.existing_pd(v) {
                    let i2 = pd_index(v);
                    let e2 = read_entry(pd, i2);
                    if e2 & PTE_PRESENT != 0 && e2 & PTE_PS != 0 {
                        write_entry(pd, i2, 0);
                        for i in 0..512u64 {
                            cpu::invlpg(v + i * PAGE_SIZE);
                        }
                        self.mapped_2m = self.mapped_2m.saturating_sub(1);
                        count += 512;
                        v += HUGE_SIZE;
                        continue;
                    }
                }
            }
            if self.unmap_page(v)? {
                count += 1;
            }
            v += PAGE_SIZE;
        }
        Ok(count)
    }

    /// Try to merge 512 identical contiguous 4 KiB mappings back into one
    /// 2 MiB leaf and return the (now empty) page-table page to `alloc`.
    #[cfg(feature = "selftest")]
    unsafe fn try_merge_2m(&mut self, vaddr: u64) -> bool {
        if (vaddr & (HUGE_SIZE - 1)) != 0 {
            return false;
        }
        let pd = match self.existing_pd(vaddr) {
            Some(pd) => pd,
            None => return false,
        };
        let i2 = pd_index(vaddr);
        let e2 = read_entry(pd, i2);
        if e2 & PTE_PRESENT == 0 || e2 & PTE_PS != 0 {
            return false;
        }
        let pt = table_ptr(e2);
        let first = read_entry(pt, 0);
        if first & PTE_PRESENT == 0 {
            return false;
        }
        let base = first & PTE_ADDR_MASK;
        if (base & (HUGE_SIZE - 1)) != 0 {
            return false;
        }
        // Compare only the flag bits (physical address is checked separately
        // below and differs per 4 KiB leaf).
        let flag_mask = !(PTE_ADDR_MASK | PTE_ACCESSED | PTE_DIRTY);
        let common = first & flag_mask;
        let mut i = 0usize;
        while i < 512 {
            let e = read_entry(pt, i);
            if e & PTE_PRESENT == 0 {
                return false;
            }
            if e & PTE_ADDR_MASK != base + (i as u64) * PAGE_SIZE {
                return false;
            }
            if (e & flag_mask) != common {
                return false;
            }
            i += 1;
        }
        // Translate the 4 KiB PAT bit (bit 7) to the huge-leaf PAT bit (12).
        let mut hflags = (common & !PTE_PAT) | PTE_PS;
        if common & PTE_PAT != 0 {
            hflags |= PTE_HUGE_PAT;
        }
        write_entry(pd, i2, base | hflags);
        for i in 0..512u64 {
            cpu::invlpg(vaddr + i * PAGE_SIZE);
        }
        let pt_phys = e2 & PTE_ADDR_MASK;
        // The page table was allocated when the 2 MiB entry was split, so
        // the deallocation cannot fail; the bool result is not actionable.
        let _ = self.alloc.deallocate(pt_phys, 1);
        self.table_pages = self.table_pages.saturating_sub(1);
        self.mapped_2m += 1;
        self.mapped_4k = self.mapped_4k.saturating_sub(512);
        true
    }
}

#[allow(non_upper_case_globals)]
extern "C" {
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __data_start: u8;
    static __bss_end: u8;
    static __stack_guard_start: u8;
    static __stack_guard_end: u8;
}

unsafe fn symbol_addr(symbol: *const u8) -> u64 {
    symbol as u64
}

/// Build the kernel address space, enable NX/WP (and PCID when supported),
/// switch CR3, and return facts for logging.
pub fn init(phys: &mut dyn PageAlloc, cfg: &BootConfig, boot_cfg_addr: u64) -> Result<PagingInfo> {
    let mut m = Mapper::new(phys)?;

    // 1. High-half direct map of every usable RAM descriptor, including RAM
    //    above 4 GiB. 2 MiB leaves wherever alignment allows.
    let iter = unsafe { cfg.memory_map.descriptors() };
    for d in iter {
        if !is_ram_like(d.ty) {
            continue;
        }
        let len = match d.page_count.checked_mul(PAGE_SIZE) {
            Some(v) => v,
            None => continue,
        };
        let start = d.phys_start;
        let end = match start.checked_add(len) {
            Some(v) => v,
            None => continue,
        };
        if end <= start || start >= 0x0000_8000_0000_0000 {
            continue;
        }
        let end = end.min(0x0000_8000_0000_0000);
        let vstart = match PHYS_MAP_BASE.checked_add(start) {
            Some(v) => v,
            None => continue,
        };
        if !canonical_ok(vstart) || !canonical_ok(vstart + (end - start) - 1) {
            continue;
        }
        m.map_range(vstart, start, end - start, F_RW_NX, true)?;
    }

    // 2. Low identity mappings for the firmware hand-off pages: BootConfig
    //    (kmain receives the low pointer) and the memory map buffer (its
    //    descriptor pointer is a low physical address). Small and RW NX.
    let cfg_end = boot_cfg_addr
        .checked_add(size_of::<BootConfig>() as u64)
        .ok_or(Error::invalid("boot config address overflow"))?;
    m.map_range(
        boot_cfg_addr,
        boot_cfg_addr,
        cfg_end - boot_cfg_addr,
        F_RW_NX,
        false,
    )?;
    if cfg.memory_map.ptr != 0 && cfg.memory_map.len != 0 {
        let mm_end = cfg
            .memory_map
            .ptr
            .checked_add(cfg.memory_map.len)
            .ok_or(Error::invalid("memory map buffer address overflow"))?;
        m.map_range(
            cfg.memory_map.ptr,
            cfg.memory_map.ptr,
            mm_end - cfg.memory_map.ptr,
            F_RW_NX,
            false,
        )?;
    }

    // 3. Kernel image sections in the higher half with exact permissions.
    let (
        text_start,
        text_end,
        rodata_start,
        rodata_end,
        data_start,
        bss_end,
        guard_start,
        guard_end,
    ) = unsafe {
        (
            symbol_addr(ptr::addr_of!(__text_start)),
            symbol_addr(ptr::addr_of!(__text_end)),
            symbol_addr(ptr::addr_of!(__rodata_start)),
            symbol_addr(ptr::addr_of!(__rodata_end)),
            symbol_addr(ptr::addr_of!(__data_start)),
            symbol_addr(ptr::addr_of!(__bss_end)),
            symbol_addr(ptr::addr_of!(__stack_guard_start)),
            symbol_addr(ptr::addr_of!(__stack_guard_end)),
        )
    };
    let text_phys =
        virt_to_phys(text_start).ok_or(Error::invalid("kernel text not in high half"))?;
    let rodata_phys =
        virt_to_phys(rodata_start).ok_or(Error::invalid("kernel rodata not in high half"))?;
    let data_phys =
        virt_to_phys(data_start).ok_or(Error::invalid("kernel data not in high half"))?;
    m.map_range(text_start, text_phys, text_end - text_start, F_TEXT, false)?;
    m.map_range(
        rodata_start,
        rodata_phys,
        rodata_end - rodata_start,
        F_RO_NX,
        false,
    )?;
    m.map_range(
        data_start,
        data_phys,
        bss_end - data_start,
        PTE_WRITABLE | PTE_NX,
        false,
    )?;

    // 4. Guard holes: stack guard page(s) in the high half and the NULL page.
    let mut guard = guard_start & PAGE_MASK;
    let guard_limit = guard_end & PAGE_MASK;
    // SAFETY: `m` owns the fresh page tables; unmap only edits leaf entries.
    unsafe {
        while guard < guard_limit {
            m.unmap_page(guard)?;
            guard += PAGE_SIZE;
        }
        m.unmap_page(0)?;
    }

    let root = m.root;
    let table_pages = m.table_pages;
    let mapped_2m = m.mapped_2m;
    let mapped_4k = m.mapped_4k;

    cpu::enable_nx_and_wp();
    cpu::switch_cr3(root);
    let cr3 = cpu::read_cr3();
    if cr3 != root {
        return Err(Error::hardware("CR3 did not load the new PML4"));
    }
    // PCID (if CPUID advertises it) is enabled only after our own CR3 is
    // loaded: the single kernel address space uses PCID 0.
    // PCID is an optimisation: failure keeps the single PCID-0 setup.
    let _ = cpu::enable_pcid();

    Ok(PagingInfo {
        root,
        cr3,
        table_pages,
        mapped_2m,
        mapped_4k,
        nx: cpu::nx_enabled(),
        wp: cpu::wp_enabled(),
    })
}

// ---------------------------------------------------------------------------
// Low-level mapping API (used by `vmem` and `map_extra`)
// ---------------------------------------------------------------------------

/// Map `len` bytes of device/firmware physical memory at the same low
/// identity virtual address as 4 KiB pages. Used after `init` for:
/// - ACPI tables that live outside the RAM descriptors (`mmio_uc == false`:
///   WB, RW, NX);
/// - device MMIO windows (LAPIC 0xFEE0_0000, IOAPIC 0xFEC0_0000, HPET
///   0xFED0_0000: `mmio_uc == true`: UC, RW, NX).
///
/// Missing intermediate tables are allocated from `phys`; an existing 2 MiB
/// leaf is split when a smaller range inside it must be remapped. Affected
/// pages are invalidated in the TLB afterwards. Returns the number of 4 KiB
/// leaves written.
pub fn map_extra(
    phys: &mut dyn PageAlloc,
    root: u64,
    start: u64,
    end: u64,
    mmio_uc: bool,
) -> Result<usize> {
    if end <= start {
        return Ok(0);
    }
    let mut m = Mapper {
        alloc: phys,
        root,
        table_pages: 0,
        mapped_2m: 0,
        mapped_4k: 0,
    };
    let flags = if mmio_uc { F_UC_RW_NX } else { F_RW_NX };
    m.map_range(start, start, end - start, flags, false)?;
    Ok(m.mapped_4k)
}

/// Map one 4 KiB page at `vaddr` -> `paddr` with `flags` (without PRESENT).
pub fn map_4k(
    phys: &mut dyn PageAlloc,
    root: u64,
    vaddr: u64,
    paddr: u64,
    flags: u64,
) -> Result<()> {
    if (vaddr & (PAGE_SIZE - 1)) != 0 || (paddr & (PAGE_SIZE - 1)) != 0 {
        return Err(Error::invalid("map_4k: unaligned address"));
    }
    if !canonical_ok(vaddr) {
        return Err(Error::invalid("map_4k: non-canonical virtual address"));
    }
    let mut m = Mapper {
        alloc: phys,
        root,
        table_pages: 0,
        mapped_2m: 0,
        mapped_4k: 0,
    };
    // SAFETY: root is the live kernel PML4 and phys hands out free pages.
    unsafe { m.map_4k(vaddr, paddr, flags) }
}

/// Map a 2 MiB huge page at `vaddr` -> `paddr` (both 2 MiB aligned) with
/// `flags` (without PRESENT/PS). Returns `Ok(false)` when a 4 KiB table
/// already exists in that slot.
#[cfg(feature = "selftest")]
pub fn map_2m(
    phys: &mut dyn PageAlloc,
    root: u64,
    vaddr: u64,
    paddr: u64,
    flags: u64,
) -> Result<bool> {
    if (vaddr & (HUGE_SIZE - 1)) != 0 || (paddr & (HUGE_SIZE - 1)) != 0 {
        return Err(Error::invalid("map_2m: unaligned address"));
    }
    if !canonical_ok(vaddr) {
        return Err(Error::invalid("map_2m: non-canonical virtual address"));
    }
    let mut m = Mapper {
        alloc: phys,
        root,
        table_pages: 0,
        mapped_2m: 0,
        mapped_4k: 0,
    };
    // SAFETY: see map_4k.
    unsafe { m.map_2m(vaddr, paddr, flags) }
}

/// Unmap one 4 KiB page (splitting a huge leaf if needed). Returns whether a
/// present mapping was removed.
pub fn unmap_page(phys: &mut dyn PageAlloc, root: u64, vaddr: u64) -> Result<bool> {
    let mut m = Mapper {
        alloc: phys,
        root,
        table_pages: 0,
        mapped_2m: 0,
        mapped_4k: 0,
    };
    // SAFETY: see map_4k.
    unsafe { m.unmap_page(vaddr) }
}

/// Unmap `len` bytes starting at `vaddr`. Whole 2 MiB aligned huge leaves are
/// dropped in one step; otherwise pages are cleared individually.
pub fn unmap_range(phys: &mut dyn PageAlloc, root: u64, vaddr: u64, len: u64) -> Result<usize> {
    let mut m = Mapper {
        alloc: phys,
        root,
        table_pages: 0,
        mapped_2m: 0,
        mapped_4k: 0,
    };
    // SAFETY: see map_4k.
    unsafe { m.unmap_range_impl(vaddr, len) }
}

/// Merge 512 contiguous identical 4 KiB mappings at a 2 MiB aligned `vaddr`
/// back into one 2 MiB leaf and return the page-table page to `phys`.
#[cfg(feature = "selftest")]
pub fn merge_2m(phys: &mut dyn PageAlloc, root: u64, vaddr: u64) -> bool {
    let mut m = Mapper {
        alloc: phys,
        root,
        table_pages: 0,
        mapped_2m: 0,
        mapped_4k: 0,
    };
    // SAFETY: see map_4k.
    unsafe { m.try_merge_2m(vaddr) }
}

/// Decoded leaf information for a virtual address (read-only page-table walk).
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "selftest"), allow(dead_code))] // production checks presence only
pub struct MappingInfo {
    pub paddr: u64,
    /// Leaf flags without the physical address bits (includes PRESENT, RW,
    /// USER, PWT, PCD, PAT/PS, NX, ...).
    pub flags: u64,
    pub huge: bool,
}

/// Walk the live page tables without allocating. Returns the leaf mapping
/// covering `vaddr`, or `None` when non-present.
pub fn query(root: u64, vaddr: u64) -> Option<MappingInfo> {
    // SAFETY: page-table pages are reachable through the direct map.
    unsafe {
        let pml4 = phys_to_virt(root) as *mut u64;
        let e4 = read_entry(pml4, pml4_index(vaddr));
        if e4 & PTE_PRESENT == 0 {
            return None;
        }
        let pdpt = table_ptr(e4);
        let e3 = read_entry(pdpt, pdpt_index(vaddr));
        if e3 & PTE_PRESENT == 0 {
            return None;
        }
        if e3 & PTE_PS != 0 {
            let base = e3 & PTE_ADDR_MASK & !(0x4000_0000u64 - 1);
            let off = vaddr & (0x4000_0000u64 - 1);
            return Some(MappingInfo {
                paddr: base + off,
                flags: e3 & !PTE_ADDR_MASK,
                huge: true,
            });
        }
        let pd = table_ptr(e3);
        let e2 = read_entry(pd, pd_index(vaddr));
        if e2 & PTE_PRESENT == 0 {
            return None;
        }
        if e2 & PTE_PS != 0 {
            let base = e2 & PTE_ADDR_MASK & !(HUGE_SIZE - 1);
            let off = vaddr & (HUGE_SIZE - 1);
            return Some(MappingInfo {
                paddr: base + off,
                flags: e2 & !PTE_ADDR_MASK,
                huge: true,
            });
        }
        let pt = table_ptr(e2);
        let e1 = read_entry(pt, pt_index(vaddr));
        if e1 & PTE_PRESENT == 0 {
            return None;
        }
        Some(MappingInfo {
            paddr: (e1 & PTE_ADDR_MASK) + (vaddr & (PAGE_SIZE - 1)),
            flags: e1 & !PTE_ADDR_MASK,
            huge: false,
        })
    }
}

// ---------------------------------------------------------------------------
// Protection self-test
// ---------------------------------------------------------------------------

#[repr(align(64))]
// Holds executable-looking bytes for the NX probe; only its address matters.
#[allow(dead_code)]
struct ProbeBytes([u8; 64]);

/// Executable-looking bytes ("ret") placed in `.data`; must be NX in the page
/// tables, so calling it faults with I/D=1.
#[used]
#[link_section = ".data"]
static EXEC_PROBE: ProbeBytes = ProbeBytes([0xC3; 64]);

/// Read-only data target for the write-protection probe.
#[used]
#[link_section = ".rodata"]
static RODATA_PROBE: [u8; 16] = *b"SNKOS_RODATA_16!";

#[cfg(feature = "selftest")]
fn report(name: &str, outcome: cpu::ProbeOutcome, ok: bool, passed: &mut usize) {
    if ok {
        *passed += 1;
    }
    kprintln!(
        "[kernel] paging: probe {:<16} {} (err={:#x} cr2={:#x})",
        name,
        if ok { "ok" } else { "FAILED" },
        outcome.error_code,
        outcome.cr2
    );
}

/// Prove that W^X, NULL, and stack-guard protections actually fault. Each
/// probe catches its #PF and resumes, so a failed check is reported without
/// killing the machine.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    const TOTAL: usize = 5;
    let mut passed = 0usize;

    let text_start_addr = unsafe { symbol_addr(ptr::addr_of!(__text_start)) };
    let rodata_addr = ptr::addr_of!(RODATA_PROBE) as u64;
    let data_exec_addr = ptr::addr_of!(EXEC_PROBE) as u64;
    let guard_addr = unsafe { symbol_addr(ptr::addr_of!(__stack_guard_start)) };

    // 1. Writing kernel .text: present, write, protection violation (#PF err 0x3).
    let o = cpu::probe_write_byte(text_start_addr);
    let ok = o.caught && o.cr2 == text_start_addr && (o.error_code & 0x1F) == 0x3;
    report(".text write", o, ok, &mut passed);

    // 2. Writing .rodata: present, write, protection violation.
    let o = cpu::probe_write_byte(rodata_addr);
    let ok = o.caught && o.cr2 == rodata_addr && (o.error_code & 0x1F) == 0x3;
    report(".rodata write", o, ok, &mut passed);

    // 3. Executing from .data: present, instruction fetch, NX violation (I/D=1).
    let o = cpu::probe_exec(data_exec_addr);
    let ok = o.caught && o.cr2 == data_exec_addr && (o.error_code & 0x1F) == 0x11;
    report(".data execute", o, ok, &mut passed);

    // 4. Writing to the NULL page: non-present (P=0), write.
    let o = cpu::probe_write_byte(0);
    let ok = o.caught && o.cr2 == 0 && (o.error_code & 0x1F) == 0x2;
    report("NULL write", o, ok, &mut passed);

    // 5. Writing to the stack guard page: non-present, write.
    let o = cpu::probe_write_byte(guard_addr);
    let ok = o.caught && o.cr2 == guard_addr && (o.error_code & 0x1F) == 0x2;
    report("stack guard write", o, ok, &mut passed);

    if passed == TOTAL {
        kprintln!(
            "[kernel] paging: protection self-test ok ({}/{} faults caught)",
            passed,
            TOTAL
        );
        crate::report!("paging.selftest", "ok");
        crate::report!("paging.faults", "{}/{}", passed, TOTAL);
        Ok(())
    } else {
        kprintln!(
            "[kernel] paging: protection self-test FAILED ({}/{} faults caught)",
            passed,
            TOTAL
        );
        Err(Error::corrupt("protection self-test failed"))
    }
}
