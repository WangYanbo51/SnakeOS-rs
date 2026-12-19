//! Kernel-owned 4-level page tables and memory protection.
//!
//! Builds a fresh address space (identity mapped for now, since the loader
//! ABI is physical/identity and the kernel is linked at `0x0400_0000`) instead
//! of depending on whatever page tables OVMF / the BIOS stage2 left behind:
//!
//! - all usable RAM: WB, RW, NX (2 MiB pages where possible)
//! - kernel `.text`: WB, R-X
//! - kernel `.rodata`: WB, R--, NX
//! - kernel `.data`/`.bss`/stack: WB, RW-, NX, with the guard page below the
//!   stack left non-present
//! - page 0: non-present (null-pointer guard)
//! - framebuffer: UC, RW-, NX
//!
//! `init()` also turns on `EFER.NXE` and `CR0.WP`, loads CR3 (flushing all TLB
//! entries) and reports the result. `selftest()` then proves the permissions
//! are actually enforced using recoverable #PF probes.

use core::mem::size_of;
use core::ptr;

use boot_abi::{BootConfig, PAGE_SIZE};

use crate::cpu;
use crate::mem::PhysAllocator;
use crate::kprintln;

const CANON_LIMIT: u64 = 0x0000_8000_0000_0000;
const PAGE_MASK: u64 = !(PAGE_SIZE - 1);
const HUGE_SIZE: u64 = 0x20_0000;

const PTE_PRESENT: u64 = 1 << 0;
const PTE_WRITABLE: u64 = 1 << 1;
const PTE_USER: u64 = 1 << 2;
const PTE_PWT: u64 = 1 << 3;
const PTE_PCD: u64 = 1 << 4;
const PTE_ACCESSED: u64 = 1 << 5;
const PTE_DIRTY: u64 = 1 << 6;
const PTE_PS: u64 = 1 << 7;
const PTE_NX: u64 = 1 << 63;
const PTE_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

// Leaf flag sets (PTE_PRESENT is added by the mapper).
const F_RO_NX: u64 = PTE_NX;
const F_RW_NX: u64 = PTE_WRITABLE | PTE_NX;
const F_TEXT: u64 = 0; // R-X
const F_FRAMEBUFFER: u64 = PTE_WRITABLE | PTE_NX | PTE_PWT | PTE_PCD; // UC, RW, NX

pub struct PagingInfo {
    pub root: u64,
    pub cr3: u64,
    pub table_pages: usize,
    pub mapped_2m: usize,
    pub mapped_4k: usize,
    pub nx: bool,
    pub wp: bool,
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
    (entry & PTE_ADDR_MASK) as *mut u64
}

#[inline]
unsafe fn read_entry(table: *mut u64, index: usize) -> u64 {
    ptr::read_volatile(table.add(index))
}

#[inline]
unsafe fn write_entry(table: *mut u64, index: usize, value: u64) {
    ptr::write_volatile(table.add(index), value);
}

unsafe fn zero_page(paddr: u64) {
    let p = paddr as *mut u8;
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
    alloc: &'a mut PhysAllocator,
    root: u64,
    table_pages: usize,
    mapped_2m: usize,
    mapped_4k: usize,
}

impl<'a> Mapper<'a> {
    fn new(alloc: &'a mut PhysAllocator) -> Result<Self, &'static str> {
        let root = alloc.allocate(1).ok_or("out of physical memory for PML4")?;
        // SAFETY: fresh page from conventional RAM, not yet referenced.
        unsafe { zero_page(root) };
        Ok(Self {
            alloc,
            root,
            table_pages: 1,
            mapped_2m: 0,
            mapped_4k: 0,
        })
    }

    unsafe fn new_table(&mut self) -> Result<u64, &'static str> {
        let page = self
            .alloc
            .allocate(1)
            .ok_or("out of physical memory for page tables")?;
        zero_page(page);
        self.table_pages += 1;
        Ok(page)
    }

    /// Return the page-directory table for `vaddr`, allocating PML4/PDPT/PD
    /// entries as needed. Splits nothing (we never create 1 GiB leaves).
    unsafe fn ensure_pd(&mut self, vaddr: u64) -> Result<*mut u64, &'static str> {
        let pml4 = self.root as *mut u64;
        let i4 = pml4_index(vaddr);
        let mut e4 = read_entry(pml4, i4);
        if e4 & PTE_PRESENT == 0 {
            let t = self.new_table()?;
            e4 = t | PTE_PRESENT | PTE_WRITABLE;
            write_entry(pml4, i4, e4);
        }
        let pdpt = table_ptr(e4);
        let i3 = pdpt_index(vaddr);
        let mut e3 = read_entry(pdpt, i3);
        if e3 & PTE_PRESENT == 0 {
            let t = self.new_table()?;
            e3 = t | PTE_PRESENT | PTE_WRITABLE;
            write_entry(pdpt, i3, e3);
        } else if e3 & PTE_PS != 0 {
            return Err("unexpected 1 GiB mapping");
        }
        Ok(table_ptr(e3))
    }

    /// Return a pointer to the 4 KiB PTE covering `vaddr`, allocating/splitting
    /// intermediate tables as needed.
    unsafe fn prepare_4k(&mut self, vaddr: u64) -> Result<*mut u64, &'static str> {
        let pd = self.ensure_pd(vaddr)?;
        let i2 = pd_index(vaddr);
        let mut e2 = read_entry(pd, i2);
        if e2 & PTE_PRESENT != 0 && e2 & PTE_PS != 0 {
            let flags = e2
                & (PTE_PRESENT
                    | PTE_WRITABLE
                    | PTE_USER
                    | PTE_PWT
                    | PTE_PCD
                    | PTE_ACCESSED
                    | PTE_DIRTY
                    | PTE_NX);
            let base = e2 & PTE_ADDR_MASK;
            let pt = self.new_table()?;
            let mut i = 0usize;
            while i < 512 {
                let leaf = (base + (i as u64) * PAGE_SIZE) | flags;
                write_entry(pt as *mut u64, i, leaf);
                i += 1;
            }
            e2 = pt | PTE_PRESENT | PTE_WRITABLE | (e2 & PTE_USER);
            write_entry(pd, i2, e2);
        } else if e2 & PTE_PRESENT == 0 {
            let pt = self.new_table()?;
            e2 = pt | PTE_PRESENT | PTE_WRITABLE;
            write_entry(pd, i2, e2);
        }
        let pt = table_ptr(e2);
        Ok(pt.add(pt_index(vaddr)))
    }

    unsafe fn map_4k_identity(&mut self, vaddr: u64, flags: u64) -> Result<(), &'static str> {
        let pte = self.prepare_4k(vaddr)?;
        let leaf = (vaddr & PTE_ADDR_MASK) | PTE_PRESENT | flags;
        ptr::write_volatile(pte, leaf);
        self.mapped_4k += 1;
        Ok(())
    }

    /// Try to install a 2 MiB leaf. Returns `false` when a lower-level page
    /// table already exists for this slot (caller falls back to 4 KiB pages).
    unsafe fn map_2m_identity(&mut self, vaddr: u64, flags: u64) -> Result<bool, &'static str> {
        let pd = self.ensure_pd(vaddr)?;
        let i2 = pd_index(vaddr);
        let e2 = read_entry(pd, i2);
        if e2 & PTE_PRESENT != 0 && e2 & PTE_PS == 0 {
            return Ok(false);
        }
        let leaf = (vaddr & PTE_ADDR_MASK & !(HUGE_SIZE - 1)) | flags | PTE_PRESENT | PTE_PS;
        write_entry(pd, i2, leaf);
        self.mapped_2m += 1;
        Ok(true)
    }

    fn map_identity(
        &mut self,
        start: u64,
        end: u64,
        flags: u64,
        use_huge: bool,
    ) -> Result<(), &'static str> {
        if end <= start {
            return Ok(());
        }
        let end_aligned = end
            .checked_add(PAGE_SIZE - 1)
            .ok_or("mapping end overflow")?
            & PAGE_MASK;
        if end_aligned > CANON_LIMIT {
            return Err("mapping above lower canonical half");
        }
        let mut addr = start & PAGE_MASK;
        // SAFETY: page-table pointers belong to this fresh address space.
        unsafe {
            while addr < end_aligned {
                if use_huge
                    && (addr & (HUGE_SIZE - 1)) == 0
                    && addr.checked_add(HUGE_SIZE).map_or(false, |e| e <= end_aligned)
                    && self.map_2m_identity(addr, flags)?
                {
                    addr += HUGE_SIZE;
                    continue;
                }
                self.map_4k_identity(addr, flags)?;
                addr += PAGE_SIZE;
            }
        }
        Ok(())
    }

    fn unmap_identity_page(&mut self, vaddr: u64) -> Result<(), &'static str> {
        let addr = vaddr & PAGE_MASK;
        // SAFETY: page tables are ours; splitting large pages is fine.
        unsafe {
            let pte = self.prepare_4k(addr)?;
            let old = ptr::read_volatile(pte);
            if old & PTE_PRESENT != 0 {
                ptr::write_volatile(pte, 0);
                cpu::invlpg(addr);
            }
        }
        Ok(())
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

/// Build the kernel address space, enable NX/WP, switch CR3, and return facts
/// for logging.
pub fn init(
    phys: &mut PhysAllocator,
    cfg: &BootConfig,
    boot_cfg_addr: u64,
) -> Result<PagingInfo, &'static str> {
    let mut m = Mapper::new(phys)?;

    // 1. Map every usable RAM descriptor as ordinary supervisor data.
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
        if start >= CANON_LIMIT || end <= start {
            continue;
        }
        let end = end.min(CANON_LIMIT);
        m.map_identity(start, end, F_RW_NX, true)?;
    }

    // 2. Keep the hand-off structures themselves mapped even when the firmware
    //    placed them outside the descriptors above (BIOS low memory).
    let cfg_end = boot_cfg_addr
        .checked_add(size_of::<BootConfig>() as u64)
        .ok_or("boot config address overflow")?;
    m.map_identity(boot_cfg_addr, cfg_end, F_RW_NX, false)?;
    if cfg.memory_map.ptr != 0 && cfg.memory_map.len != 0 {
        let mm_end = cfg
            .memory_map
            .ptr
            .checked_add(cfg.memory_map.len)
            .ok_or("memory map buffer address overflow")?;
        m.map_identity(cfg.memory_map.ptr, mm_end, F_RW_NX, false)?;
    }

    // 3. Kernel image sections with their exact permissions.
    let (text_start, text_end, rodata_start, rodata_end, data_start, bss_end, guard_start, guard_end) =
        unsafe {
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
    m.map_identity(text_start, text_end, F_TEXT, false)?;
    m.map_identity(rodata_start, rodata_end, F_RO_NX, false)?;
    m.map_identity(
        data_start,
        bss_end,
        PTE_WRITABLE | PTE_NX,
        false,
    )?;

    // 4. Guard holes: unmapped stack guard page(s) and the NULL page.
    let mut guard = guard_start & PAGE_MASK;
    let guard_limit = guard_end & PAGE_MASK;
    while guard < guard_limit {
        m.unmap_identity_page(guard)?;
        guard += PAGE_SIZE;
    }
    m.unmap_identity_page(0)?;

    // 5. Framebuffer MMIO: uncached first (write-combining via PAT can come
    //    later once correctness is proven).
    let fb = cfg.video.framebuffer;
    let fb_size = cfg.video.framebuffer_size;
    if fb != 0 && fb_size != 0 {
        let fb_end = fb
            .checked_add(fb_size)
            .ok_or("framebuffer address overflow")?;
        if fb_end > CANON_LIMIT {
            return Err("framebuffer above lower canonical half");
        }
        m.map_identity(fb, fb_end, F_FRAMEBUFFER, false)?;
    }

    let root = m.root;
    let table_pages = m.table_pages;
    let mapped_2m = m.mapped_2m;
    let mapped_4k = m.mapped_4k;

    cpu::enable_nx_and_wp();
    cpu::switch_cr3(root);
    let cr3 = cpu::read_cr3();
    if cr3 != root {
        return Err("CR3 did not load the new PML4");
    }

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
// Extra mappings after `init` (ACPI tables and device MMIO)
// ---------------------------------------------------------------------------

/// Map an additional identity-mapped range into the live address space as
/// 4 KiB pages. Used after `init` for:
/// - ACPI tables that live outside the RAM descriptors the kernel mapped
///   initially (firmware ROM, reserved regions): ordinary WB, RW, NX;
/// - device MMIO windows (LAPIC 0xFEE0_0000, IOAPIC 0xFEC0_0000, HPET
///   0xFED0_0000): UC, RW, NX.
///
/// Missing intermediate tables are allocated from `phys`; an existing 2 MiB
/// leaf is split when a smaller range inside it must be remapped. Affected
/// pages are invalidated in the TLB afterwards. Returns the number of 4 KiB
/// leaves written.
pub fn map_extra(
    phys: &mut PhysAllocator,
    root: u64,
    start: u64,
    end: u64,
    mmio_uc: bool,
) -> Result<usize, &'static str> {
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
    let flags = if mmio_uc { F_FRAMEBUFFER } else { F_RW_NX };
    // SAFETY: `root` is our live PML4; `phys` hands out free conventional pages.
    m.map_identity(start, end, flags, false)?;
    let mapped = m.mapped_4k;
    let end_aligned = end
        .checked_add(PAGE_SIZE - 1)
        .ok_or("mapping end overflow")?
        & PAGE_MASK;
    let mut addr = start & PAGE_MASK;
    while addr < end_aligned {
        cpu::invlpg(addr);
        addr += PAGE_SIZE;
    }
    Ok(mapped)
}

// ---------------------------------------------------------------------------
// Protection self-test
// ---------------------------------------------------------------------------

#[repr(align(64))]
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
pub fn selftest() -> Result<(), &'static str> {
    const TOTAL: usize = 5;
    let mut passed = 0usize;

    let text_start_addr = unsafe { symbol_addr(ptr::addr_of!(__text_start)) };
    let rodata_addr = ptr::addr_of!(RODATA_PROBE) as u64;
    let data_exec_addr = ptr::addr_of!(EXEC_PROBE) as u64;
    let guard_addr = unsafe { symbol_addr(ptr::addr_of!(__stack_guard_start)) };

    // 1. Writing kernel .text: present, write, protection violation (#PF err 0x3).
    let o = cpu::probe_write_byte(text_start_addr);
    let ok = o.caught
        && o.cr2 == text_start_addr
        && (o.error_code & 0x1F) == 0x3;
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
        Ok(())
    } else {
        kprintln!(
            "[kernel] paging: protection self-test FAILED ({}/{} faults caught)",
            passed,
            TOTAL
        );
        Err("protection self-test failed")
    }
}
