//! Bare-metal memory support:
//! - freestanding `memcpy`/`memset`/`memmove`/`memcmp` (rustc may emit calls
//!   to these even in `no_std` code),
//! - a bump-page allocator over `EfiConventionalMemory` regions taken from the
//!   UEFI memory map handed over by the loader.
//!
//! Why this exists: the kernel no longer statically reserves a 16 MiB back
//! buffer inside its own `.bss` (that inflated the image by 16 MiB and had to
//! be zeroed by the loader on every boot). Instead the back buffer is
//! allocated lazily, in pages, from memory the firmware actually reported as
//! free. Everything the loader/kernel occupies is marked `LoaderCode` /
//! `LoaderData` in the map and is therefore never handed out here.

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
// Physical page allocator
// ---------------------------------------------------------------------------

const MAX_REGIONS: usize = 32;

#[derive(Clone, Copy)]
struct Region {
    start: u64,
    end: u64,
}

pub struct PhysAllocator {
    regions: [Region; MAX_REGIONS],
    count: usize,
    cur: usize,
    next: u64,
}

/// Result of walking the memory map once, for diagnostics.
pub struct MapSummary {
    pub descriptors: usize,
    pub conventional_bytes: u64,
    pub loader_bytes: u64,
}

impl PhysAllocator {
    /// Build the allocator from the UEFI memory map. Only
    /// `EfiConventionalMemory` becomes usable; `LoaderCode`/`LoaderData`
    /// (loader image, kernel image, boot config, memory map buffer) stay
    /// reserved, exactly as the loader requested them.
    pub fn init(mm: &MemoryMapInfo) -> (Self, MapSummary) {
        let mut regions = [Region { start: 0, end: 0 }; MAX_REGIONS];
        let mut count = 0usize;
        let mut conventional_bytes = 0u64;
        let mut loader_bytes = 0u64;
        let mut descriptors = 0usize;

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
                    let start = ((d.phys_start + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)).max(PAGE_SIZE);
                    let end = d.end() & !(PAGE_SIZE - 1);
                    if end <= start {
                        continue;
                    }
                    conventional_bytes += end - start;
                    if count < MAX_REGIONS {
                        regions[count] = Region { start, end };
                        count += 1;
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
            while j > 0 && regions[j - 1].start > regions[j].start {
                regions.swap(j - 1, j);
                j -= 1;
            }
        }

        let next = regions.first().map_or(0, |r| r.start);
        let summary = MapSummary {
            descriptors,
            conventional_bytes,
            loader_bytes,
        };
        let alloc = Self {
            regions,
            count,
            cur: 0,
            next,
        };
        (alloc, summary)
    }

    /// Allocate `pages` contiguous, zeroed pages. They are *not* zeroed here;
    /// callers that need zeroed memory must clear it (the framebuffer back
    /// buffer is fully overwritten every frame).
    pub fn allocate(&mut self, pages: usize) -> Option<u64> {
        let bytes = (pages as u64).checked_mul(PAGE_SIZE)?;
        while self.cur < self.count {
            let region = self.regions[self.cur];
            if self.next < region.start {
                self.next = region.start;
            }
            if let Some(end) = self.next.checked_add(bytes) {
                if end <= region.end {
                    let addr = self.next;
                    self.next = end;
                    return Some(addr);
                }
            }
            self.cur += 1;
            if self.cur < self.count {
                self.next = self.regions[self.cur].start;
            }
        }
        None
    }
}
