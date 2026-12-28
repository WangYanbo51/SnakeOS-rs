//! Virtual memory wrapper: MMIO / virtual mapping window with PAT-backed
//! memory attributes and permissions.
//!
//! - `MemType`: WB, WT, UC-, UC and WC (PAT entry 4, programmed by `cpu`).
//! - `MapFlags`: memory type + write (RO/RW) + execute (NX/X) + user bit.
//! - `map_mmio`: allocate virtual pages in the MMIO window and map a physical
//!   device range there using fresh 4 KiB mappings.
//! - `map_at` / `unmap` / `query`: fixed-address mapping, unmapping and
//!   page-table introspection (used by the self-test and future drivers).
//!
//! The self-test proves:
//! 1. double mapping: one physical page reachable through the direct map and
//!    two vmem aliases, all observing the same bytes;
//! 2. attributes: PTE bits round-trip for WB / WT / UC- / UC / WC;
//! 3. permissions: RO write and NX execute fault, recoverable #PF caught;
//! 4. SMEP / SMAP toggles: user-page execute/write fault while enabled,
//!    succeed when disabled, and STAC bypasses SMAP;
//! 5. 2 MiB split/merge: a 2 MiB leaf splits for a 4 KiB override and merges
//!    back afterwards, reclaiming the page-table page.

use core::sync::atomic::{AtomicU64, Ordering};

use boot_abi::PAGE_SIZE;

use crate::arch::cpu;
use crate::arch::paging::{
    self, PageAlloc, PTE_NX, PTE_PAT, PTE_PCD, PTE_PWT, PTE_USER, PTE_WRITABLE,
};
#[cfg(feature = "selftest")]
use crate::arch::paging::{phys_to_virt, PTE_HUGE_PAT, PTE_PRESENT, PTE_PS};
use crate::error::{Error, Result};
#[cfg(feature = "selftest")]
use crate::kprintln;

/// Virtual window where `map_mmio` hands out addresses (PML4 slot 320).
pub const MMIO_WINDOW_BASE: u64 = 0xFFFF_A000_0000_0000;
const MMIO_WINDOW_SIZE: u64 = 64 * 1024 * 1024 * 1024; // 64 GiB
/// Fixed virtual window used by the self-test (PML4 slot 352).
#[cfg(feature = "selftest")]
pub const VM_TEST_BASE: u64 = 0xFFFF_B000_0000_0000;
#[cfg(feature = "selftest")]
const HUGE_SIZE: u64 = 0x20_0000;

static NEXT_MMIO_VA: AtomicU64 = AtomicU64::new(MMIO_WINDOW_BASE);

/// Memory attribute for a mapping, encoded in PTE PWT/PCD/PAT bits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemType {
    /// Write-back (default RAM).
    Wb,
    /// Write-through.
    #[cfg(feature = "selftest")]
    Wt,
    /// Uncacheable, write-combining on WC-capable CPUs (UC-).
    #[cfg(feature = "selftest")]
    UcMinus,
    /// Strong uncacheable (MMIO registers).
    Uc,
    /// Write-combining (PAT entry 4, framebuffers / device buffers).
    Wc,
}

impl MemType {
    pub fn name(self) -> &'static str {
        match self {
            Self::Wb => "WB",
            #[cfg(feature = "selftest")]
            Self::Wt => "WT",
            #[cfg(feature = "selftest")]
            Self::UcMinus => "UC-",
            Self::Uc => "UC",
            Self::Wc => "WC",
        }
    }

    /// PTE bits (PWT/PCD/PAT) selecting this attribute.
    pub fn pte_bits(self) -> Result<u64> {
        Ok(match self {
            Self::Wb => 0,
            #[cfg(feature = "selftest")]
            Self::Wt => PTE_PWT,
            #[cfg(feature = "selftest")]
            Self::UcMinus => PTE_PCD,
            Self::Uc => PTE_PWT | PTE_PCD,
            Self::Wc => {
                if !cpu::pat_wc_enabled() {
                    return Err(Error::unsupported(
                        "WC mapping requires PAT entry 4 (unsupported or disabled)",
                    ));
                }
                PTE_PAT
            }
        })
    }

    /// Decode a 4 KiB PTE flag word back into a `MemType`.
    #[cfg(feature = "selftest")]
    pub fn from_pte(flags: u64) -> Option<Self> {
        if flags & PTE_PRESENT == 0 {
            return None;
        }
        let pwt = flags & PTE_PWT != 0;
        let pcd = flags & PTE_PCD != 0;
        let pat = flags & PTE_PAT != 0;
        Some(match (pat, pcd, pwt) {
            (false, false, false) => Self::Wb,
            (false, false, true) => Self::Wt,
            (false, true, false) => Self::UcMinus,
            (false, true, true) => Self::Uc,
            (true, false, false) => Self::Wc,
            _ => return None,
        })
    }
}

/// Attributes for a vmem mapping.
#[derive(Clone, Copy)]
pub struct MapFlags {
    pub mem: MemType,
    pub write: bool,
    pub exec: bool,
    // User leaves may only be requested inside arch (UserRoot or CPU probes).
    pub(super) user: bool,
}

impl MapFlags {
    pub const fn new(mem: MemType) -> Self {
        Self {
            mem,
            write: false,
            exec: false,
            user: false,
        }
    }
    pub const fn write(mut self, on: bool) -> Self {
        self.write = on;
        self
    }
    #[cfg(feature = "selftest")]
    pub const fn exec(mut self, on: bool) -> Self {
        self.exec = on;
        self
    }
    #[cfg(feature = "selftest")]
    const fn user(mut self, on: bool) -> Self {
        self.user = on;
        self
    }
    /// Leaf flag bits without PTE_PRESENT (added by the paging layer).
    pub fn pte_flags(self) -> Result<u64> {
        let mut f = self.mem.pte_bits()?;
        if self.write {
            f |= PTE_WRITABLE;
        }
        if !self.exec {
            f |= PTE_NX;
        }
        if self.user {
            f |= PTE_USER;
        }
        Ok(f)
    }
}

/// Snapshot of a mapping returned by `query`.
#[cfg(feature = "selftest")]
#[derive(Clone, Copy)]
pub struct Mapping {
    pub paddr: u64,
    pub mem: Option<MemType>,
    pub write: bool,
    pub exec: bool,
    pub user: bool,
    pub huge: bool,
}

fn alloc_va(pages: usize) -> Option<u64> {
    let bytes = (pages as u64).checked_mul(PAGE_SIZE)?;
    let limit = MMIO_WINDOW_BASE.checked_add(MMIO_WINDOW_SIZE)?;
    loop {
        let cur = NEXT_MMIO_VA.load(Ordering::Relaxed);
        if cur < MMIO_WINDOW_BASE || cur.checked_add(bytes)? > limit {
            return None;
        }
        let next = cur + bytes;
        if NEXT_MMIO_VA
            .compare_exchange(cur, next, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            return Some(cur);
        }
    }
}

/// Install fresh mappings only. The caller serializes page-table changes.
/// On error all new leaves are removed. Empty intermediate tables may remain
/// in the address space for reuse. Existing mappings are never replaced.
/// Map `len` bytes at a fixed page-aligned virtual address `va` to page-aligned
/// physical `paddr` with `flags`.
pub fn map_at(
    phys: &mut dyn PageAlloc,
    root: u64,
    va: u64,
    paddr: u64,
    len: u64,
    flags: MapFlags,
) -> Result<()> {
    if len == 0
        || (va & (PAGE_SIZE - 1)) != 0
        || (paddr & (PAGE_SIZE - 1)) != 0
        || (len & (PAGE_SIZE - 1)) != 0
    {
        return Err(Error::invalid("map_at: bad address/length"));
    }
    let last = va
        .checked_add(len - 1)
        .ok_or(Error::invalid("map_at: virtual overflow"))?;
    if !paging::canonical_ok(va)
        || va >> 47 != last >> 47
        || paddr
            .checked_add(len - 1)
            .is_none_or(|end| end > (paging::PTE_ADDR_MASK | (PAGE_SIZE - 1)))
    {
        return Err(Error::invalid("map_at: invalid virtual or physical range"));
    }
    let pte_flags = flags.pte_flags()?;
    for i in 0..len / PAGE_SIZE {
        let v = va + i * PAGE_SIZE;
        let result = if paging::query(root, v).is_some() {
            Err(Error::conflict("map_at: address already mapped"))
        } else {
            paging::map_4k(phys, root, v, paddr + i * PAGE_SIZE, pte_flags)
        };
        if let Err(error) = result {
            for j in 0..i {
                // Fresh 4 KiB leaves cannot need a split. Never return backing
                // pages to the allocator if this invariant has been broken.
                assert!(
                    matches!(paging::unmap_page(phys, root, va + j * PAGE_SIZE), Ok(true)),
                    "map_at: failed to remove a newly installed leaf"
                );
            }
            return Err(error);
        }
    }
    Ok(())
}

/// Map a physical MMIO/device range into the high-half MMIO window, returning
/// the virtual address corresponding to `paddr` (handles non-page-aligned
/// `paddr` by returning the matching offset inside the mapped pages).
pub fn map_mmio(
    phys: &mut dyn PageAlloc,
    root: u64,
    paddr: u64,
    len: u64,
    flags: MapFlags,
) -> Result<u64> {
    if len == 0 {
        return Err(Error::invalid("map_mmio: zero length"));
    }
    let offset = paddr & (PAGE_SIZE - 1);
    let start_phys = paddr - offset;
    let total = offset
        .checked_add(len)
        .ok_or(Error::invalid("map_mmio: length overflow"))?;
    let pages = total.div_ceil(PAGE_SIZE) as usize;
    let va = alloc_va(pages).ok_or(Error::exhausted("map_mmio: virtual MMIO window exhausted"))?;
    let bytes = pages as u64 * PAGE_SIZE;
    if let Err(e) = map_at(phys, root, va, start_phys, bytes, flags) {
        // Only rewind if no later reservation has been made.
        let _ = NEXT_MMIO_VA.compare_exchange(va + bytes, va, Ordering::AcqRel, Ordering::Relaxed);
        return Err(e);
    }
    Ok(va + offset)
}

/// Unmap a range previously mapped with `map_mmio` / `map_at`.
pub fn unmap(phys: &mut dyn PageAlloc, root: u64, va: u64, len: u64) -> Result<usize> {
    if len == 0 {
        return Ok(0);
    }
    let start = va & !(PAGE_SIZE - 1);
    let offset = va - start;
    let total = offset
        .checked_add(len)
        .ok_or(Error::invalid("unmap: length overflow"))?;
    let pages = total.div_ceil(PAGE_SIZE);
    let bytes = pages
        .checked_mul(PAGE_SIZE)
        .ok_or(Error::invalid("unmap: rounded length overflow"))?;
    let end = start
        .checked_add(bytes - 1)
        .ok_or(Error::invalid("unmap: virtual overflow"))?;
    if !paging::canonical_ok(start) || start >> 47 != end >> 47 {
        return Err(Error::invalid("unmap: noncanonical range"));
    }
    paging::unmap_range(phys, root, start, bytes)
}

/// Query the leaf mapping covering `va`.
#[cfg(feature = "selftest")]
pub fn query(root: u64, va: u64) -> Option<Mapping> {
    let info = paging::query(root, va)?;
    let flags = info.flags;
    let mem = if info.huge {
        // Huge leaf: bit 7 is PS and PAT lives in bit 12. Translate to the
        // 4 KiB layout before decoding the memory type.
        let mut f = flags & !(PTE_PS | PTE_HUGE_PAT);
        if flags & PTE_HUGE_PAT != 0 {
            f |= PTE_PAT;
        }
        MemType::from_pte(f)
    } else {
        MemType::from_pte(flags)
    };
    Some(Mapping {
        paddr: info.paddr,
        mem,
        write: flags & PTE_WRITABLE != 0,
        exec: flags & PTE_NX == 0,
        user: flags & PTE_USER != 0,
        huge: info.huge,
    })
}

// ---------------------------------------------------------------------------
// Self-test
// ---------------------------------------------------------------------------

#[cfg(feature = "selftest")]
pub fn selftest(phys: &mut dyn PageAlloc, root: u64) -> Result<()> {
    // ---- 1. Double mapping ------------------------------------------------
    let p = phys
        .allocate(1)
        .ok_or(Error::exhausted("vmem selftest: page alloc failed"))?;
    let va1 = VM_TEST_BASE;
    let va2 = VM_TEST_BASE + PAGE_SIZE;
    let rw_wb = MapFlags::new(MemType::Wb).write(true);
    map_at(phys, root, va2, p, PAGE_SIZE, rw_wb)?;
    // A conflict on the second page must undo the first and preserve va2.
    if map_at(phys, root, va1, p, PAGE_SIZE * 2, rw_wb).is_ok()
        || query(root, va1).is_some()
        || query(root, va2).map(|m| m.paddr) != Some(p)
        || map_at(phys, root, va1, u64::MAX - PAGE_SIZE + 1, PAGE_SIZE, rw_wb).is_ok()
        || map_at(phys, root, (1 << 47) - PAGE_SIZE, p, PAGE_SIZE * 2, rw_wb).is_ok()
    {
        return Err(Error::corrupt(
            "vmem selftest: conflict rollback or invalid range",
        ));
    }
    map_at(phys, root, va1, p, PAGE_SIZE, rw_wb)?;
    // SAFETY: all three addresses map the same freshly allocated page.
    unsafe {
        core::ptr::write_volatile(phys_to_virt(p) as *mut u64, 0x1122_3344_5566_7788);
        if core::ptr::read_volatile(va1 as *const u64) != 0x1122_3344_5566_7788
            || core::ptr::read_volatile(va2 as *const u64) != 0x1122_3344_5566_7788
        {
            return Err(Error::corrupt(
                "vmem selftest: direct-map write not visible via aliases",
            ));
        }
        core::ptr::write_volatile(va1 as *mut u64, 0x99AA_BBCC_DDEE_FF00);
        if core::ptr::read_volatile(va2 as *const u64) != 0x99AA_BBCC_DDEE_FF00
            || core::ptr::read_volatile(phys_to_virt(p) as *const u64) != 0x99AA_BBCC_DDEE_FF00
        {
            return Err(Error::corrupt(
                "vmem selftest: alias write not visible via direct map/alias",
            ));
        }
    }
    let q1 = query(root, va1).ok_or(Error::missing("vmem selftest: query(va1) missing"))?;
    let q2 = query(root, va2).ok_or(Error::missing("vmem selftest: query(va2) missing"))?;
    if q1.paddr != p
        || q2.paddr != p
        || q1.mem != Some(MemType::Wb)
        || q2.mem != Some(MemType::Wb)
        || !q1.write
        || q1.exec
        || q1.huge
        || q1.user
        || q2.user
    {
        return Err(Error::corrupt(
            "vmem selftest: alias mapping metadata mismatch",
        ));
    }
    unmap(phys, root, va1, PAGE_SIZE)?;
    unmap(phys, root, va2, PAGE_SIZE)?;
    if query(root, va1).is_some() || query(root, va2).is_some() {
        return Err(Error::corrupt("vmem selftest: unmap left mapping present"));
    }
    if !phys.deallocate(p, 1) {
        return Err(Error::corrupt("vmem selftest: double-map page free failed"));
    }
    kprintln!(
        "[kernel] vmem: double mapping ok (phys {:#x} via direct map + 2 vmem aliases)",
        p
    );

    // ---- 2. Memory attributes --------------------------------------------
    let types = [
        MemType::Wb,
        MemType::Wt,
        MemType::UcMinus,
        MemType::Uc,
        MemType::Wc,
    ];
    let mut tested = 0usize;
    let mut wc_ok = false;
    for (i, ty) in types.iter().enumerate() {
        if ty.pte_bits().is_err() {
            // Only WC can be unavailable (PAT missing); skip it gracefully.
            if *ty == MemType::Wc {
                kprintln!(Warn; "[kernel] vmem: WC attribute skipped (PAT entry 4 unavailable)");
                continue;
            }
            return Err(Error::unsupported("vmem selftest: attribute unavailable"));
        }
        let pp = phys
            .allocate(1)
            .ok_or(Error::exhausted("vmem selftest: attr page alloc failed"))?;
        let va = VM_TEST_BASE + 0x10000 + (i as u64) * PAGE_SIZE;
        let fl = MapFlags::new(*ty).write(true);
        map_at(phys, root, va, pp, PAGE_SIZE, fl)?;
        let q = query(root, va).ok_or(Error::missing("vmem selftest: attr query missing"))?;
        if q.mem != Some(*ty) || !q.write || q.exec || q.paddr != pp {
            return Err(Error::corrupt("vmem selftest: attribute metadata mismatch"));
        }
        // SAFETY: fresh page mapped RW at `va`.
        unsafe {
            let marker = 0xAB00_0000u64 | (i as u64);
            core::ptr::write_volatile(va as *mut u64, marker);
            if core::ptr::read_volatile(va as *const u64) != marker {
                return Err(Error::corrupt("vmem selftest: attribute readback mismatch"));
            }
        }
        unmap(phys, root, va, PAGE_SIZE)?;
        if !phys.deallocate(pp, 1) {
            return Err(Error::corrupt("vmem selftest: attr page free failed"));
        }
        tested += 1;
        if *ty == MemType::Wc {
            wc_ok = true;
        }
    }
    crate::report!("vmem.attrs", "ok");
    kprintln!(
        "[kernel] vmem: attributes ok ({} types verified: WB/WT/UC-/UC/{}; PAT WC={})",
        tested,
        if wc_ok { "WC" } else { "WC skipped" },
        u8::from(wc_ok)
    );

    // ---- 3. RO / NX enforcement ------------------------------------------
    let pp = phys
        .allocate(1)
        .ok_or(Error::exhausted("vmem selftest: perm page alloc failed"))?;
    let va_ro = VM_TEST_BASE + 0x20000;
    map_at(
        phys,
        root,
        va_ro,
        pp,
        PAGE_SIZE,
        MapFlags::new(MemType::Wb).write(false).exec(false),
    )?;
    let o = cpu::probe_write_byte(va_ro);
    if !(o.caught && o.cr2 == va_ro && (o.error_code & 0x1F) == 0x3) {
        return Err(Error::corrupt(
            "vmem selftest: read-only mapping did not fault on write",
        ));
    }
    let o = cpu::probe_exec(va_ro);
    if !(o.caught && o.cr2 == va_ro && (o.error_code & 0x1F) == 0x11) {
        return Err(Error::corrupt(
            "vmem selftest: NX mapping did not fault on execute",
        ));
    }
    unmap(phys, root, va_ro, PAGE_SIZE)?;
    if !phys.deallocate(pp, 1) {
        return Err(Error::corrupt("vmem selftest: perm page free failed"));
    }
    kprintln!("[kernel] vmem: permissions ok (RO write fault err=0x3, NX exec fault err=0x11)");
    crate::report!("vmem.perms", "ok");

    // ---- 4. SMEP / SMAP toggles ------------------------------------------
    let pp = phys
        .allocate(1)
        .ok_or(Error::exhausted("vmem selftest: user page alloc failed"))?;
    let va_user = VM_TEST_BASE + 0x30000;
    // Fill the page with `ret` (0xC3) so executing it succeeds when SMEP is off.
    // SAFETY: fresh page reachable through the direct map.
    unsafe {
        core::ptr::write_bytes(phys_to_virt(pp) as *mut u8, 0xC3, PAGE_SIZE as usize);
    }
    map_at(
        phys,
        root,
        va_user,
        pp,
        PAGE_SIZE,
        MapFlags::new(MemType::Wb).write(true).exec(true).user(true),
    )?;
    // The effective U/S bit must be user on every level (x86 ANDs it across
    // PML4E/PDPTE/PDE/PTE) or SMEP/SMAP would never fire.
    let q_user =
        query(root, va_user).ok_or(Error::missing("vmem selftest: user mapping missing"))?;
    if !q_user.user || !q_user.exec || !q_user.write || q_user.mem != Some(MemType::Wb) {
        return Err(Error::corrupt(
            "vmem selftest: user page mapping metadata mismatch",
        ));
    }
    let smep_was = cpu::smep_enabled();
    let smap_was = cpu::smap_enabled();
    if cpu::smep_supported() {
        if !cpu::set_smep(true) {
            return Err(Error::unsupported("vmem selftest: cannot enable SMEP"));
        }
        let o = cpu::probe_exec(va_user);
        if !(o.caught && o.cr2 == va_user && (o.error_code & 0x1F) == 0x11) {
            return Err(Error::corrupt(
                "vmem selftest: SMEP did not fault on user-page execute",
            ));
        }
        if !cpu::set_smep(false) {
            return Err(Error::unsupported("vmem selftest: cannot disable SMEP"));
        }
        let o = cpu::probe_exec(va_user);
        if o.caught {
            return Err(Error::corrupt("vmem selftest: SMEP-off still faulted"));
        }
        // Best-effort restore of the pre-test SMEP state.
        let _ = cpu::set_smep(smep_was);
    }
    if cpu::smap_supported() {
        cpu::clac();
        if !cpu::set_smap(true) {
            return Err(Error::unsupported("vmem selftest: cannot enable SMAP"));
        }
        let o = cpu::probe_write_byte(va_user);
        if !(o.caught && o.cr2 == va_user && (o.error_code & 0x1F) == 0x3) {
            return Err(Error::corrupt(
                "vmem selftest: SMAP did not fault on user-page write",
            ));
        }
        cpu::stac();
        let o = cpu::probe_write_byte(va_user);
        cpu::clac();
        if o.caught {
            return Err(Error::corrupt("vmem selftest: STAC did not bypass SMAP"));
        }
        if !cpu::set_smap(false) {
            return Err(Error::unsupported("vmem selftest: cannot disable SMAP"));
        }
        let o = cpu::probe_write_byte(va_user);
        if o.caught {
            return Err(Error::corrupt("vmem selftest: SMAP-off still faulted"));
        }
        // Best-effort restore of the pre-test SMAP state.
        let _ = cpu::set_smap(smap_was);
    }
    unmap(phys, root, va_user, PAGE_SIZE)?;
    if !phys.deallocate(pp, 1) {
        return Err(Error::corrupt("vmem selftest: user page free failed"));
    }
    kprintln!(
        "[kernel] cpu: SMEP/SMAP probes ok (SMEP supported={} exec fault err=0x11, SMAP supported={} write fault err=0x3, STAC bypass, toggles verified)",
        u8::from(cpu::smep_supported()),
        u8::from(cpu::smap_supported())
    );

    // ---- 5. 2 MiB split / merge ------------------------------------------
    let va_huge = VM_TEST_BASE + 0x20_0000;
    let p2m = phys
        .allocate_aligned(512, HUGE_SIZE)
        .ok_or(Error::exhausted(
            "vmem selftest: aligned 2 MiB allocation failed",
        ))?;
    let huge_flags = MapFlags::new(MemType::Wb).write(true).pte_flags()?;
    if !paging::map_2m(phys, root, va_huge, p2m, huge_flags)? {
        return Err(Error::corrupt("vmem selftest: 2 MiB slot already occupied"));
    }
    let q =
        query(root, va_huge + 0x1234).ok_or(Error::missing("vmem selftest: huge query missing"))?;
    if !q.huge || q.paddr != p2m + 0x1234 {
        return Err(Error::corrupt(
            "vmem selftest: huge mapping metadata mismatch",
        ));
    }
    // Put markers into the physical pages through the direct map so we can
    // prove the split preserves the 4 KiB translations.
    // SAFETY: 512 freshly allocated pages.
    unsafe {
        core::ptr::write_volatile(phys_to_virt(p2m) as *mut u64, 0x51A7_0000_0000_0001);
        core::ptr::write_volatile(
            phys_to_virt(p2m + 0x2000) as *mut u64,
            0x51A7_0000_0000_0002,
        );
    }
    let sub_phys = phys
        .allocate(1)
        .ok_or(Error::exhausted("vmem selftest: sub page alloc failed"))?;
    let sub_va = va_huge + 0x1000;
    paging::map_4k(
        phys,
        root,
        sub_va,
        sub_phys,
        MapFlags::new(MemType::Uc)
            .write(false)
            .exec(false)
            .pte_flags()?,
    )?;
    let q0 =
        query(root, va_huge).ok_or(Error::missing("vmem selftest: split base query missing"))?;
    if q0.huge || q0.paddr != p2m || q0.mem != Some(MemType::Wb) || !q0.write {
        return Err(Error::corrupt("vmem selftest: split base mapping mismatch"));
    }
    let q1 = query(root, sub_va).ok_or(Error::missing("vmem selftest: split sub query missing"))?;
    if q1.huge || q1.paddr != sub_phys || q1.mem != Some(MemType::Uc) || q1.write {
        return Err(Error::corrupt("vmem selftest: split sub mapping mismatch"));
    }
    // SAFETY: marker written above; mapping must still resolve to same page.
    unsafe {
        if core::ptr::read_volatile((va_huge + 0x2000) as *const u64) != 0x51A7_0000_0000_0002 {
            return Err(Error::corrupt("vmem selftest: split lost data"));
        }
    }
    // Restore the sub-page to the original WB RW NX mapping, then merge.
    paging::map_4k(
        phys,
        root,
        sub_va,
        p2m + 0x1000,
        MapFlags::new(MemType::Wb).write(true).pte_flags()?,
    )?;
    if !phys.deallocate(sub_phys, 1) {
        return Err(Error::corrupt("vmem selftest: sub page free failed"));
    }
    let before_free = phys.free_pages();
    if !paging::merge_2m(phys, root, va_huge) {
        return Err(Error::corrupt("vmem selftest: merge_2m failed"));
    }
    let after_free = phys.free_pages();
    if after_free != before_free + 1 {
        return Err(Error::corrupt(
            "vmem selftest: merge did not reclaim page-table page",
        ));
    }
    let qh = query(root, va_huge + 0x1000)
        .ok_or(Error::missing("vmem selftest: merged query missing"))?;
    if !qh.huge || qh.paddr != p2m + 0x1000 {
        return Err(Error::corrupt(
            "vmem selftest: merged huge mapping mismatch",
        ));
    }
    let unmapped = paging::unmap_range(phys, root, va_huge, HUGE_SIZE)?;
    if unmapped != 512 {
        return Err(Error::corrupt("vmem selftest: huge unmap count mismatch"));
    }
    if query(root, va_huge).is_some() {
        return Err(Error::corrupt("vmem selftest: huge unmap left mapping"));
    }
    if !phys.deallocate(p2m, 512) {
        return Err(Error::corrupt("vmem selftest: 2 MiB free failed"));
    }
    kprintln!("[kernel] paging: 2MiB split/merge ok (huge -> 4KiB override -> huge, table page reclaimed)");
    crate::report!("paging.splitmerge", "ok");

    kprintln!(
        "[kernel] vmem: self-test ok (double mapping, attributes, RO/NX, SMEP/SMAP, split/merge)"
    );
    crate::report!("vmem.selftest", "ok");
    Ok(())
}
