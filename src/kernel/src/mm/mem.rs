//! Bare-metal memory support:
//! - freestanding `memcpy`/`memset`/`memmove`/`memcmp` (rustc may emit calls
//!   to these even in `no_std` code),
//! - a multi-region bitmap physical page allocator over the
//!   `EfiConventionalMemory` ranges handed over by the loader.
//!
//! Why this exists: the kernel no longer statically reserves a 16 MiB back
//! buffer inside its own `.bss` (that inflated the image by 16 MiB and had to
//! be zeroed by the loader on every boot). Instead pages are handed out lazily
//! from memory the firmware actually reported as free. Everything the
//! loader/kernel occupies is marked `LoaderCode` / `LoaderData` in the map and
//! is therefore never handed out here.
//!
//! Allocator design (stage 2):
//! - every usable region gets a bitmap stored inside conventional RAM itself
//!   (allocated with a tiny internal bump cursor before any public
//!   allocation, then marked used in the bitmap);
//! - `allocate(pages)` finds the first free run of `pages` contiguous pages;
//! - `allocate_below` / `allocate_above` constrain the result to a physical
//!   address window (used by the self-test to prove both low and high RAM
//!   work);
//! - `deallocate` validates alignment/ownership and rejects double frees.

use boot_abi::{MemoryMapInfo, EFI_CONVENTIONAL_MEMORY, PAGE_SIZE};

// ---------------------------------------------------------------------------
// Compiler intrinsics
// ---------------------------------------------------------------------------
//
// The loops use volatile accesses on purpose: without them LLVM is allowed to
// recognise the loop and replace it with a call to `memcpy`, i.e. ourselves.
// Interrupts are disabled and nothing else runs concurrently, so byte-wise
// volatile copies are correct (just not fast - they are only a fallback;
// hot paths use 32-bit slice fills / `rep movsl`).

#[no_mangle]
pub unsafe extern "C" fn memcpy(
    dest: *mut core::ffi::c_void,
    src: *const core::ffi::c_void,
    n: usize,
) -> *mut core::ffi::c_void {
    let d = dest.cast::<u8>();
    let s = src.cast::<u8>();
    let mut i = 0;
    while i < n {
        core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memmove(
    dest: *mut core::ffi::c_void,
    src: *const core::ffi::c_void,
    n: usize,
) -> *mut core::ffi::c_void {
    let d_ptr = dest.cast::<u8>();
    let s_ptr = src.cast::<u8>();
    let d = dest as usize;
    let s = src as usize;
    if d == s || n == 0 {
        return dest;
    }
    if d < s || d >= s + n {
        let mut i = 0;
        while i < n {
            core::ptr::write_volatile(d_ptr.add(i), core::ptr::read_volatile(s_ptr.add(i)));
            i += 1;
        }
    } else {
        let mut i = n;
        while i > 0 {
            i -= 1;
            core::ptr::write_volatile(d_ptr.add(i), core::ptr::read_volatile(s_ptr.add(i)));
        }
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memset(
    dest: *mut core::ffi::c_void,
    c: i32,
    n: usize,
) -> *mut core::ffi::c_void {
    let p = dest.cast::<u8>();
    let byte = c as u8;
    let mut i = 0;
    while i < n {
        core::ptr::write_volatile(p.add(i), byte);
        i += 1;
    }
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(
    a: *const core::ffi::c_void,
    b: *const core::ffi::c_void,
    n: usize,
) -> i32 {
    let a = a.cast::<u8>();
    let b = b.cast::<u8>();
    let mut i = 0;
    while i < n {
        let x = core::ptr::read_volatile(a.add(i));
        let y = core::ptr::read_volatile(b.add(i));
        if x != y {
            return i32::from(x) - i32::from(y);
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(
    a: *const core::ffi::c_void,
    b: *const core::ffi::c_void,
    n: usize,
) -> i32 {
    memcmp(a, b, n)
}

// ---------------------------------------------------------------------------
// Physical page allocator (multi-region bitmap)
// ---------------------------------------------------------------------------

use crate::arch::paging::phys_to_virt;
#[cfg(feature = "selftest")]
use crate::error::{Error, Result};
#[cfg(feature = "selftest")]
use crate::kprintln;

const MAX_REGIONS: usize = 64;
/// First physical address considered "high memory" (above the 4 GiB hole).
pub const HIGH_MEM_BASE: u64 = 0x1_0000_0000;
const PAGE_MASK: u64 = !(PAGE_SIZE - 1);

#[derive(Clone, Copy)]
struct Region {
    start: u64,
    end: u64,
    /// Bitmap storage: one bit per page, 1 = used. Lives inside conventional
    /// RAM itself and is marked used after init.
    bitmap: *mut u64,
    words: usize,
    total_pages: usize,
    free_pages: usize,
    /// Rotating hint for single-page allocations (word index).
    next_word: usize,
}

impl Region {
    const EMPTY: Region = Region {
        start: 0,
        end: 0,
        bitmap: core::ptr::null_mut(),
        words: 0,
        total_pages: 0,
        free_pages: 0,
        next_word: 0,
    };
}

#[inline]
fn is_used(region: &Region, idx: usize) -> bool {
    // SAFETY: `idx` is always < total_pages and the bitmap has `words` words.
    unsafe { (*region.bitmap.add(idx >> 6) >> (idx & 63)) & 1 != 0 }
}

/// Mark `pages` bits starting at `first` as used/free. Does not adjust
/// `free_pages`; callers keep the accounting.
fn mark_bits(region: &mut Region, first: usize, pages: usize, used: bool) {
    let end = first + pages;
    let mut i = first;
    while i < end {
        let wi = i >> 6;
        let bit = i & 63;
        let take = (64 - bit).min(end - i);
        let mask = if take == 64 {
            !0u64
        } else {
            ((1u64 << take) - 1) << bit
        };
        // SAFETY: `wi < words` because `i < total_pages <= words * 64`.
        unsafe {
            let w = region.bitmap.add(wi);
            if used {
                *w |= mask;
            } else {
                *w &= !mask;
            }
        }
        i += take;
    }
}

/// Find a free run of `pages` pages whose start index lies in `[lo, hi)`.
/// For a single page this scans word-at-a-time with `trailing_zeros`; for
/// larger runs it walks page-at-a-time (large requests are rare).
fn scan_range(region: &Region, lo: usize, hi: usize, pages: usize) -> Option<usize> {
    let hi = hi.min(region.total_pages);
    if pages == 0 || lo >= hi || pages > hi - lo {
        return None;
    }
    if pages == 1 {
        let mut i = lo;
        while i < hi {
            let wi = i >> 6;
            let word = unsafe { *region.bitmap.add(wi) };
            let bit_lo = i & 63;
            let bit_hi = (hi - wi * 64).min(64);
            let mask_lo = if bit_lo == 0 { !0u64 } else { !0u64 << bit_lo };
            let mask_hi = if bit_hi == 64 {
                !0u64
            } else {
                (1u64 << bit_hi) - 1
            };
            let free = !word & mask_lo & mask_hi;
            if free != 0 {
                return Some(wi * 64 + free.trailing_zeros() as usize);
            }
            i = (wi + 1) * 64;
        }
        None
    } else {
        let mut run = 0usize;
        let mut i = lo;
        while i < hi {
            if is_used(region, i) {
                run = 0;
            } else {
                run += 1;
                if run == pages {
                    return Some(i + 1 - pages);
                }
            }
            i += 1;
        }
        None
    }
}

/// Single-page search starting at the rotating hint so repeated alloc/free
/// cycles reuse pages in the same bitmap word instead of rescanning.
fn scan_single_rotating(region: &Region) -> Option<usize> {
    let words = region.words;
    if words == 0 {
        return None;
    }
    let start = region.next_word % words;
    for k in 0..words {
        let wi = (start + k) % words;
        let word = unsafe { *region.bitmap.add(wi) };
        let mut free = !word;
        if wi == words - 1 {
            let rem = region.total_pages & 63;
            if rem != 0 {
                free &= (1u64 << rem) - 1;
            }
        }
        if free != 0 {
            let idx = wi * 64 + free.trailing_zeros() as usize;
            if idx < region.total_pages {
                return Some(idx);
            }
        }
    }
    None
}

/// Longest run of consecutive free pages in `region` (boot-time diagnostic:
/// shows whether a large contiguous allocation such as a 4K back buffer can
/// succeed).
fn largest_free_run(region: &Region) -> usize {
    let mut best = 0usize;
    let mut run = 0usize;
    let mut i = 0usize;
    while i < region.total_pages {
        if is_used(region, i) {
            run = 0;
        } else {
            run += 1;
            if run > best {
                best = run;
            }
        }
        i += 1;
    }
    best
}

pub struct PhysAllocator {
    regions: [Region; MAX_REGIONS],
    count: usize,
    total_pages: usize,
    free_pages: usize,
    low_pages: usize,
    high_pages: usize,
    max_phys_end: u64,
}

// SAFETY: Region bitmaps reside in reserved direct-mapped pages. Moving the
// allocator transfers exclusive bitmap access without moving the pages.
unsafe impl Send for PhysAllocator {}

/// Result of walking the memory map once, for diagnostics.
pub struct MapSummary {
    pub descriptors: usize,
    /// Bytes of conventional memory that actually became allocator regions.
    pub conventional_bytes: u64,
    pub loader_bytes: u64,
    /// Conventional ranges dropped because the region table was full or their
    /// bitmap metadata could not be placed (never silently ignored).
    pub dropped_regions: usize,
    pub dropped_bytes: u64,
    /// Largest contiguous free run at boot (before any kernel allocation).
    pub largest_free_bytes: u64,
}

/// Snapshot of allocator state for logging / the status screen.
#[derive(Clone, Copy)]
pub struct PhysStats {
    pub regions: usize,
    pub total_pages: usize,
    pub free_pages: usize,
    #[cfg(feature = "selftest")]
    pub used_pages: usize,
    pub low_pages: usize,
    pub high_pages: usize,
    pub max_phys_end: u64,
}

impl crate::arch::paging::PageAlloc for PhysAllocator {
    fn allocate(&mut self, pages: usize) -> Option<u64> {
        PhysAllocator::allocate(self, pages)
    }

    #[cfg(feature = "selftest")]
    fn allocate_aligned(&mut self, pages: usize, align: u64) -> Option<u64> {
        PhysAllocator::allocate_aligned(self, pages, align)
    }

    #[cfg(feature = "selftest")]
    fn deallocate(&mut self, addr: u64, pages: usize) -> bool {
        PhysAllocator::deallocate(self, addr, pages)
    }

    #[cfg(feature = "selftest")]
    fn free_pages(&self) -> usize {
        self.stats().free_pages
    }
}

impl PhysAllocator {
    /// Build the allocator from the UEFI memory map. Only
    /// `EfiConventionalMemory` becomes usable; `LoaderCode`/`LoaderData`
    /// (loader image, kernel image, boot config, memory map buffer) stay
    /// reserved, exactly as the loader requested them.
    pub fn init(mm: &MemoryMapInfo) -> (Self, MapSummary) {
        let mut ranges = [(0u64, 0u64); MAX_REGIONS];
        let mut count = 0usize;
        let mut loader_bytes = 0u64;
        let mut descriptors = 0usize;
        let mut dropped_regions = 0usize;
        let mut dropped_bytes = 0u64;

        // SAFETY: `mm` comes from the loader and points at the live map
        // buffer, which is LoaderData memory that stays mapped.
        let iter = unsafe { mm.descriptors() };
        for d in iter {
            descriptors += 1;
            match d.ty {
                EFI_CONVENTIONAL_MEMORY => {
                    // Never hand out physical page 0: it is left unmapped as a
                    // null-pointer guard and is not a nice place for page
                    // tables / back buffers anyway.
                    let start = ((d.phys_start + PAGE_SIZE - 1) & PAGE_MASK).max(PAGE_SIZE);
                    let end = d.end() & PAGE_MASK;
                    if end <= start {
                        continue;
                    }
                    // Merge with any overlapping/adjacent range already
                    // recorded, so mergeable descriptors never consume two
                    // slots and the table only fills with truly disjoint runs.
                    let mut new_start = start;
                    let mut new_end = end;
                    let mut i = 0;
                    while i < count {
                        let (s, e) = ranges[i];
                        if new_start <= e && s <= new_end {
                            new_start = new_start.min(s);
                            new_end = new_end.max(e);
                            count -= 1;
                            ranges[i] = ranges[count];
                            continue;
                        }
                        i += 1;
                    }
                    if count < MAX_REGIONS {
                        ranges[count] = (new_start, new_end);
                        count += 1;
                    } else {
                        dropped_regions += 1;
                        dropped_bytes += new_end - new_start;
                    }
                }
                boot_abi::EFI_LOADER_CODE | boot_abi::EFI_LOADER_DATA => {
                    loader_bytes += d.byte_len();
                }
                _ => {}
            }
        }

        // Insertion sort by start address; the firmware usually hands them out
        // sorted, but the spec does not promise it.
        for i in 1..count {
            let mut j = i;
            while j > 0 && ranges[j - 1].0 > ranges[j].0 {
                ranges.swap(j - 1, j);
                j -= 1;
            }
        }

        // Merge adjacent/overlapping ranges into Region entries (ranges were
        // already merged on insert; this also covers equal starts).
        let mut regions = [Region::EMPTY; MAX_REGIONS];
        let mut merged = 0usize;
        for &(s, e) in &ranges[..count] {
            if merged > 0 && s <= regions[merged - 1].end {
                if e > regions[merged - 1].end {
                    regions[merged - 1].end = e;
                }
            } else {
                regions[merged].start = s;
                regions[merged].end = e;
                merged += 1;
            }
        }

        let conventional_bytes: u64 = (0..merged).map(|i| regions[i].end - regions[i].start).sum();

        let mut summary = MapSummary {
            descriptors,
            conventional_bytes,
            loader_bytes,
            dropped_regions,
            dropped_bytes,
            largest_free_bytes: 0,
        };
        if merged == 0 {
            return (
                Self {
                    regions,
                    count: 0,
                    total_pages: 0,
                    free_pages: 0,
                    low_pages: 0,
                    high_pages: 0,
                    max_phys_end: 0,
                },
                summary,
            );
        }

        // Place one bitmap per region using a tiny internal bump cursor over
        // the merged conventional ranges (before any public allocation). A
        // region whose metadata cannot be placed is dropped and accounted for
        // instead of failing the whole allocator.
        let mut meta_addrs = [0u64; MAX_REGIONS];
        let mut meta_pages = [0usize; MAX_REGIONS];
        let mut meta_region = 0usize;
        let mut meta_next = regions[0].start;
        let mut kept = 0usize;

        for i in 0..merged {
            let start = regions[i].start;
            let end = regions[i].end;
            let total_pages = ((end - start) / PAGE_SIZE) as usize;
            let words = total_pages.div_ceil(64);
            let bytes = words * 8;
            let pages = bytes.div_ceil(PAGE_SIZE as usize);
            let need = pages as u64 * PAGE_SIZE;

            let mut placed = None;
            let mut scan_region = meta_region;
            let mut scan_next = meta_next;
            while scan_region < merged {
                let rs = regions[scan_region].start;
                let re = regions[scan_region].end;
                let cur = scan_next.max(rs);
                if let Some(e) = cur.checked_add(need) {
                    if e <= re {
                        placed = Some((cur, e));
                        break;
                    }
                }
                scan_region += 1;
                if scan_region < merged {
                    scan_next = regions[scan_region].start;
                }
            }

            let Some((addr, meta_end)) = placed else {
                dropped_regions += 1;
                dropped_bytes += end - start;
                continue;
            };
            meta_region = scan_region;
            meta_next = meta_end;
            let r = &mut regions[kept];
            r.start = start;
            r.end = end;
            r.bitmap = phys_to_virt(addr) as *mut u64;
            r.words = words;
            r.total_pages = total_pages;
            r.free_pages = total_pages;
            meta_addrs[kept] = addr;
            meta_pages[kept] = pages;
            kept += 1;
        }
        let merged = kept;
        summary.dropped_regions = dropped_regions;
        summary.dropped_bytes = dropped_bytes;
        summary.conventional_bytes = (0..merged).map(|i| regions[i].end - regions[i].start).sum();
        if merged == 0 {
            return (
                Self {
                    regions: [Region::EMPTY; MAX_REGIONS],
                    count: 0,
                    total_pages: 0,
                    free_pages: 0,
                    low_pages: 0,
                    high_pages: 0,
                    max_phys_end: 0,
                },
                summary,
            );
        }

        // Zero every bitmap and mark tail bits (past total_pages) as used so
        // scans can never return them.
        for r in &mut regions[..merged] {
            for w in 0..r.words {
                // SAFETY: bitmap storage is live conventional RAM.
                unsafe {
                    *r.bitmap.add(w) = 0;
                }
            }
            let rem = r.total_pages & 63;
            if rem != 0 {
                unsafe {
                    *r.bitmap.add(r.words - 1) = !((1u64 << rem) - 1);
                }
            }
        }

        // Mark the bitmap storage pages themselves as used in whichever
        // region owns them.
        for i in 0..merged {
            let addr = meta_addrs[i];
            let pages = meta_pages[i];
            for r in &mut regions[..merged] {
                if addr >= r.start && addr < r.end {
                    let first = ((addr - r.start) / PAGE_SIZE) as usize;
                    mark_bits(r, first, pages, true);
                    r.free_pages -= pages;
                    break;
                }
            }
        }

        let mut total_pages = 0usize;
        let mut free_pages = 0usize;
        let mut low_pages = 0usize;
        let mut high_pages = 0usize;
        let mut max_phys_end = 0u64;
        let mut largest_free = 0usize;
        for r in &regions[..merged] {
            total_pages += r.total_pages;
            free_pages += r.free_pages;
            if r.end > max_phys_end {
                max_phys_end = r.end;
            }
            let low_end = r.end.min(HIGH_MEM_BASE);
            if low_end > r.start {
                low_pages += ((low_end - r.start) / PAGE_SIZE) as usize;
            }
            if r.end > HIGH_MEM_BASE {
                let hs = r.start.max(HIGH_MEM_BASE);
                high_pages += ((r.end - hs) / PAGE_SIZE) as usize;
            }
            let run = largest_free_run(r);
            if run > largest_free {
                largest_free = run;
            }
        }
        summary.largest_free_bytes = largest_free as u64 * PAGE_SIZE;

        let alloc = Self {
            regions,
            count: merged,
            total_pages,
            free_pages,
            low_pages,
            high_pages,
            max_phys_end,
        };
        (alloc, summary)
    }

    /// Allocate `pages` contiguous pages (not zeroed: the caller must not
    /// assume any initial contents; use [`allocate_zeroed`](Self::allocate_zeroed)
    /// when deterministic zeroed memory is required). Prefers low regions and
    /// uses a rotating hint for single-page requests.
    pub fn allocate(&mut self, pages: usize) -> Option<u64> {
        if pages == 0 {
            return None;
        }
        for ri in 0..self.count {
            let region = &mut self.regions[ri];
            if pages > region.free_pages {
                continue;
            }
            let idx = if pages == 1 {
                scan_single_rotating(region)
            } else {
                scan_range(region, 0, region.total_pages, pages)
            };
            if let Some(idx) = idx {
                mark_bits(region, idx, pages, true);
                region.free_pages -= pages;
                region.next_word = (idx + pages) >> 6;
                let addr = region.start + (idx as u64) * PAGE_SIZE;
                self.free_pages -= pages;
                return Some(addr);
            }
        }
        None
    }

    /// Allocate `pages` contiguous pages and zero them. Used where the
    /// contents must be deterministic without a separate caller-side clear
    /// (heap segments, framebuffer back buffer).
    pub fn allocate_zeroed(&mut self, pages: usize) -> Option<u64> {
        let addr = self.allocate(pages)?;
        // SAFETY: freshly allocated pages are mapped through the direct map
        // and owned by the caller until returned.
        unsafe {
            core::ptr::write_bytes(phys_to_virt(addr) as *mut u8, 0, pages * PAGE_SIZE as usize);
        }
        Some(addr)
    }

    /// Allocate `pages` contiguous pages whose end stays below `max_end`.
    pub fn allocate_below(&mut self, pages: usize, max_end: u64) -> Option<u64> {
        if pages == 0 {
            return None;
        }
        for ri in 0..self.count {
            let region = &mut self.regions[ri];
            if pages > region.free_pages || region.start >= max_end {
                continue;
            }
            let limit = max_end.min(region.end);
            if limit <= region.start {
                continue;
            }
            let hi = ((limit - region.start) / PAGE_SIZE) as usize;
            if let Some(idx) = scan_range(region, 0, hi, pages) {
                mark_bits(region, idx, pages, true);
                region.free_pages -= pages;
                region.next_word = (idx + pages) >> 6;
                let addr = region.start + (idx as u64) * PAGE_SIZE;
                self.free_pages -= pages;
                return Some(addr);
            }
        }
        None
    }

    /// Allocate `pages` contiguous pages whose start is at or above
    /// `min_start`.
    #[cfg(feature = "selftest")]
    pub fn allocate_above(&mut self, pages: usize, min_start: u64) -> Option<u64> {
        if pages == 0 {
            return None;
        }
        for ri in 0..self.count {
            let region = &mut self.regions[ri];
            if pages > region.free_pages || region.end <= min_start {
                continue;
            }
            let lo = if min_start <= region.start {
                0
            } else {
                (min_start - region.start).div_ceil(PAGE_SIZE) as usize
            };
            if lo >= region.total_pages {
                continue;
            }
            if let Some(idx) = scan_range(region, lo, region.total_pages, pages) {
                mark_bits(region, idx, pages, true);
                region.free_pages -= pages;
                region.next_word = (idx + pages) >> 6;
                let addr = region.start + (idx as u64) * PAGE_SIZE;
                self.free_pages -= pages;
                return Some(addr);
            }
        }
        None
    }

    /// Allocate `pages` contiguous pages whose start address is aligned to
    /// `align` bytes (power of two, >= PAGE_SIZE).
    #[cfg(feature = "selftest")]
    pub fn allocate_aligned(&mut self, pages: usize, align: u64) -> Option<u64> {
        self.allocate_aligned_below(pages, align, u64::MAX)
    }

    /// Like `allocate_aligned`, restricted to pages ending at or below
    /// `max_end` (used for DMA buffers that must stay below 4 GiB).
    #[cfg(feature = "selftest")]
    pub fn allocate_aligned_below(
        &mut self,
        pages: usize,
        align: u64,
        max_end: u64,
    ) -> Option<u64> {
        if pages == 0 || align < PAGE_SIZE || !align.is_power_of_two() {
            return None;
        }
        let align_pages = (align / PAGE_SIZE) as usize;
        for ri in 0..self.count {
            let region = &mut self.regions[ri];
            if pages > region.free_pages || region.start >= max_end {
                continue;
            }
            let limit = max_end.min(region.end);
            if limit <= region.start {
                continue;
            }
            let hi = ((limit - region.start) / PAGE_SIZE) as usize;
            let mut i = 0usize;
            while i + pages <= hi {
                let addr = region.start + (i as u64) * PAGE_SIZE;
                let rem = addr % align;
                if rem != 0 {
                    let skip = ((align - rem) / PAGE_SIZE) as usize;
                    i += skip.max(1);
                    continue;
                }
                if !is_used(region, i) && scan_range(region, i, hi, pages) == Some(i) {
                    mark_bits(region, i, pages, true);
                    region.free_pages -= pages;
                    region.next_word = (i + pages) >> 6;
                    let out = region.start + (i as u64) * PAGE_SIZE;
                    self.free_pages -= pages;
                    return Some(out);
                }
                i += align_pages.max(1);
            }
        }
        None
    }

    /// Free `pages` contiguous pages starting at `addr`. Returns `false` for
    /// misaligned addresses, unknown ranges, or pages that were not allocated
    /// (double free / free of metadata or unmanaged memory).
    pub fn deallocate(&mut self, addr: u64, pages: usize) -> bool {
        if pages == 0 || (addr & !PAGE_MASK) != 0 {
            return false;
        }
        let bytes = match (pages as u64).checked_mul(PAGE_SIZE) {
            Some(b) => b,
            None => return false,
        };
        let end = match addr.checked_add(bytes) {
            Some(e) => e,
            None => return false,
        };
        for ri in 0..self.count {
            let region = &mut self.regions[ri];
            if addr < region.start || end > region.end {
                continue;
            }
            let first = ((addr - region.start) / PAGE_SIZE) as usize;
            if first + pages > region.total_pages {
                return false;
            }
            // Refuse if any page is already free (double free / bogus range).
            for p in first..first + pages {
                if !is_used(region, p) {
                    return false;
                }
            }
            mark_bits(region, first, pages, false);
            region.free_pages += pages;
            let word = first >> 6;
            if word < region.next_word {
                region.next_word = word;
            }
            self.free_pages += pages;
            return true;
        }
        false
    }

    pub fn stats(&self) -> PhysStats {
        PhysStats {
            regions: self.count,
            total_pages: self.total_pages,
            free_pages: self.free_pages,
            #[cfg(feature = "selftest")]
            used_pages: self.total_pages.saturating_sub(self.free_pages),
            low_pages: self.low_pages,
            high_pages: self.high_pages,
            max_phys_end: self.max_phys_end,
        }
    }
}

// ---------------------------------------------------------------------------
// DMA constrained regions (contiguous pages below 4 GiB)
// ---------------------------------------------------------------------------

/// A contiguous physical buffer that a device can reach via 32-bit DMA:
/// allocated strictly below 4 GiB, with both its physical address (for the
/// device) and its high-half direct-map virtual address (for the CPU).
pub struct DmaRegion {
    phys: u64,
    pages: usize,
}

impl DmaRegion {
    /// Allocate `pages` contiguous pages below 4 GiB. Returns `None` when no
    /// such run exists.
    pub fn alloc(alloc: &mut PhysAllocator, pages: usize) -> Option<Self> {
        if pages == 0 {
            return None;
        }
        let phys = alloc.allocate_below(pages, HIGH_MEM_BASE)?;
        Some(Self { phys, pages })
    }

    /// Allocate `pages` contiguous pages below 4 GiB with the given start
    /// alignment (power of two, >= PAGE_SIZE).
    #[cfg(feature = "selftest")]
    pub fn alloc_aligned(alloc: &mut PhysAllocator, pages: usize, align: u64) -> Option<Self> {
        if pages == 0 {
            return None;
        }
        let phys = alloc.allocate_aligned_below(pages, align, HIGH_MEM_BASE)?;
        Some(Self { phys, pages })
    }

    /// Physical base address (page aligned, below 4 GiB).
    pub fn phys(&self) -> u64 {
        self.phys
    }

    #[cfg(feature = "selftest")]
    pub fn pages(&self) -> usize {
        self.pages
    }

    pub fn bytes(&self) -> usize {
        self.pages * PAGE_SIZE as usize
    }

    /// High-half direct-map virtual address of the buffer.
    pub fn virt(&self) -> *mut u8 {
        phys_to_virt(self.phys) as *mut u8
    }

    /// Zero the whole buffer.
    pub fn zero(&self) {
        // SAFETY: the region is owned by us and mapped through the direct map.
        unsafe {
            core::ptr::write_bytes(self.virt(), 0, self.bytes());
        }
    }

    /// Release the pages back to the physical allocator.
    pub fn free(self, alloc: &mut PhysAllocator) -> bool {
        alloc.deallocate(self.phys, self.pages)
    }
}

// ---------------------------------------------------------------------------
// Allocator self-test
// ---------------------------------------------------------------------------

/// Exercise the bitmap allocator: single page, contiguous multi-page,
/// constrained low/high allocations, double-free rejection and accounting.
/// Runs with paging already active (so pages above 4 GiB are accessible).
#[cfg(feature = "selftest")]
pub fn selftest(alloc: &mut PhysAllocator) -> Result<()> {
    let before = alloc.stats();
    if before.regions == 0 {
        return Err(Error::corrupt("mem selftest: no usable memory regions"));
    }

    // 1. Single page: alignment, page-zero guard, read/write, free, and
    //    double-free rejection.
    let p1 = alloc.allocate(1).ok_or(Error::exhausted(
        "mem selftest: single page allocation failed",
    ))?;
    if (p1 & !PAGE_MASK) != 0 {
        return Err(Error::corrupt("mem selftest: single page not aligned"));
    }
    if p1 < PAGE_SIZE {
        return Err(Error::corrupt("mem selftest: page zero handed out"));
    }
    // SAFETY: `p1` is a freshly allocated conventional RAM page, accessed
    // through the high-half direct map.
    unsafe {
        let ptr = phys_to_virt(p1) as *mut u8;
        core::ptr::write_volatile(ptr, 0xA5);
        core::ptr::write_volatile(ptr.add(PAGE_SIZE as usize - 1), 0x5A);
        if core::ptr::read_volatile(ptr) != 0xA5
            || core::ptr::read_volatile(ptr.add(PAGE_SIZE as usize - 1)) != 0x5A
        {
            return Err(Error::corrupt(
                "mem selftest: single page readback mismatch",
            ));
        }
    }
    if !alloc.deallocate(p1, 1) {
        return Err(Error::corrupt("mem selftest: free of single page failed"));
    }
    if alloc.deallocate(p1, 1) {
        return Err(Error::corrupt("mem selftest: double free was accepted"));
    }

    // 2. Four contiguous pages: verify contiguity via per-page patterns and
    //    release them as one run.
    let p4 = alloc
        .allocate(4)
        .ok_or(Error::exhausted("mem selftest: 4-page allocation failed"))?;
    let p4v = phys_to_virt(p4) as *mut u64;
    for i in 0..4usize {
        // SAFETY: `p4` covers 4 pages; write one marker per page.
        unsafe {
            core::ptr::write_volatile(p4v.add(i * 512), 0x51A7_0000_0000_0000 | i as u64);
        }
    }
    for i in 0..4usize {
        let v = unsafe { core::ptr::read_volatile(p4v.add(i * 512)) };
        if v != 0x51A7_0000_0000_0000 | i as u64 {
            return Err(Error::corrupt(
                "mem selftest: contiguous 4-page readback mismatch",
            ));
        }
    }
    if !alloc.deallocate(p4, 4) {
        return Err(Error::corrupt("mem selftest: free of 4-page run failed"));
    }

    // 3. Constrained allocation below 4 GiB.
    let pb = alloc
        .allocate_below(2, HIGH_MEM_BASE)
        .ok_or(Error::exhausted("mem selftest: below-4G allocation failed"))?;
    if pb + 2 * PAGE_SIZE > HIGH_MEM_BASE {
        return Err(Error::corrupt(
            "mem selftest: below-4G allocation crossed 4 GiB",
        ));
    }
    // SAFETY: fresh pages below 4 GiB, accessed through the direct map.
    unsafe {
        let pbv = phys_to_virt(pb) as *mut u64;
        core::ptr::write_volatile(pbv, 0xB010_0000_0000_0001);
        if core::ptr::read_volatile(pbv) != 0xB010_0000_0000_0001 {
            return Err(Error::corrupt("mem selftest: below-4G readback mismatch"));
        }
    }
    if !alloc.deallocate(pb, 2) {
        return Err(Error::corrupt("mem selftest: free of below-4G run failed"));
    }

    // 4. Constrained allocation above 4 GiB (only when the machine has RAM
    //    there, e.g. -m 5G).
    if before.high_pages > 0 {
        let pa = alloc
            .allocate_above(1, HIGH_MEM_BASE)
            .ok_or(Error::exhausted("mem selftest: above-4G allocation failed"))?;
        if pa < HIGH_MEM_BASE {
            return Err(Error::corrupt(
                "mem selftest: above-4G allocation returned low page",
            ));
        }
        // SAFETY: fresh page above 4 GiB, reachable through the high-half
        // direct map (PHYS_MAP_BASE + pa).
        unsafe {
            let pav = phys_to_virt(pa) as *mut u64;
            core::ptr::write_volatile(pav, 0xDEAD_BEEF_CAFE_F00D);
            if core::ptr::read_volatile(pav) != 0xDEAD_BEEF_CAFE_F00D {
                return Err(Error::corrupt("mem selftest: above-4G readback mismatch"));
            }
        }
        kprintln!(
            "[kernel] mem: high memory ok (page at {:#x} above 4 GiB)",
            pa
        );
        crate::report!("mem.high", "1");
        if !alloc.deallocate(pa, 1) {
            return Err(Error::corrupt("mem selftest: free of above-4G page failed"));
        }
    } else {
        kprintln!("[kernel] mem: high memory test skipped (no RAM above 4 GiB in map)");
        crate::report!("mem.high", "0");
    }

    // 5. DMA constrained region: contiguous pages below 4 GiB + direct-map
    //    alias for CPU access.
    if DmaRegion::alloc(alloc, 0).is_some() {
        return Err(Error::corrupt(
            "mem selftest: zero-page DMA allocation accepted",
        ));
    }
    let dma = DmaRegion::alloc(alloc, 3)
        .ok_or(Error::exhausted("mem selftest: DMA allocation failed"))?;
    let dma_phys = dma.phys();
    let dma_virt = dma.virt() as u64;
    let dma_bytes = dma.bytes();
    if (dma_phys & !PAGE_MASK) != 0 || dma_phys + dma_bytes as u64 > HIGH_MEM_BASE {
        return Err(Error::corrupt(
            "mem selftest: DMA region not aligned/below 4 GiB",
        ));
    }
    if dma.pages() != 3 || dma_bytes != 3 * PAGE_SIZE as usize {
        return Err(Error::corrupt("mem selftest: DMA region size mismatch"));
    }
    dma.zero();
    // SAFETY: 3 freshly allocated contiguous pages, just zeroed.
    unsafe {
        let v = dma_virt as *const u8;
        if core::ptr::read_volatile(v as *const u64) != 0
            || core::ptr::read_volatile(v.add(dma_bytes - 8) as *const u64) != 0
        {
            return Err(Error::corrupt(
                "mem selftest: DMA zero() did not clear the buffer",
            ));
        }
    }
    // SAFETY: 3 freshly allocated contiguous pages.
    unsafe {
        let v = dma_virt as *mut u8;
        core::ptr::write_volatile(v as *mut u64, 0xD4A0_0000_0000_0001);
        core::ptr::write_volatile(v.add(dma_bytes - 8) as *mut u64, 0xD4A0_0000_0000_0002);
        if core::ptr::read_volatile(v as *const u64) != 0xD4A0_0000_0000_0001
            || core::ptr::read_volatile(v.add(dma_bytes - 8) as *const u64) != 0xD4A0_0000_0000_0002
        {
            return Err(Error::corrupt("mem selftest: DMA region readback mismatch"));
        }
    }
    if !dma.free(alloc) {
        return Err(Error::corrupt("mem selftest: DMA region free failed"));
    }
    // Aligned DMA run (64 KiB alignment) also stays below 4 GiB.
    let dma2 = DmaRegion::alloc_aligned(alloc, 2, 0x1_0000).ok_or(Error::exhausted(
        "mem selftest: aligned DMA allocation failed",
    ))?;
    let dma2_phys = dma2.phys();
    if (dma2_phys & 0xFFFF) != 0 || dma2_phys + dma2.bytes() as u64 > HIGH_MEM_BASE {
        return Err(Error::corrupt(
            "mem selftest: aligned DMA region not aligned/below 4 GiB",
        ));
    }
    if !dma2.free(alloc) {
        return Err(Error::corrupt(
            "mem selftest: aligned DMA region free failed",
        ));
    }
    kprintln!(
        "[kernel] mem: dma region ok (3 contiguous pages at phys {:#x}, virt {:#x}; aligned 2p at {:#x}; below 4 GiB)",
        dma_phys,
        dma_virt,
        dma2_phys
    );

    // 6. Bogus frees must be rejected, and accounting must balance exactly.
    if alloc.deallocate(p1 + 1, 1) {
        return Err(Error::corrupt("mem selftest: misaligned free was accepted"));
    }
    if alloc.deallocate(0, 1) {
        return Err(Error::corrupt("mem selftest: null free was accepted"));
    }
    let after = alloc.stats();
    if after.free_pages != before.free_pages || after.used_pages != before.used_pages {
        return Err(Error::corrupt(
            "mem selftest: page accounting mismatch after frees",
        ));
    }

    kprintln!(
        "[kernel] mem: allocator self-test ok (single, contiguous 4p, below-4G, above-4G, DMA, double-free, accounting)"
    );
    crate::report!("mem.selftest", "ok");
    crate::report!("mem.dma", "ok");
    Ok(())
}
