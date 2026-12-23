//! Kernel heap: a first-fit free-list allocator that backs `alloc` types
//! (`Vec`, `String`, `Box`, ...).
//!
//! - Backing memory comes from the physical bitmap allocator in `mem.rs`:
//!   the heap grows on demand in contiguous page runs (64 KiB by default, or
//!   more when a single request needs it).
//! - Blocks carry a 16-byte header (total size + free-list next pointer).
//!   Free blocks live in an address-sorted singly linked list and coalesce
//!   with both neighbours, so repeated alloc/free cycles do not fragment the
//!   heap indefinitely.
//! - Alignment: blocks are 16-byte aligned; requests with a larger alignment
//!   split off a leading free block so the returned pointer meets the layout
//!   while deallocation still finds the header at `ptr - HEADER_SIZE`.
//! - Single-core kernel: interrupts never allocate (rule kept since stage 1),
//!   so the allocator needs no lock; the `UnsafeCell` only exists because
//!   `GlobalAlloc` takes `&self`.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use boot_abi::PAGE_SIZE;

use crate::arch::cpu;
#[cfg(feature = "selftest")]
use crate::kprintln;
use crate::mm::mem::PhysAllocator;
use crate::arch::paging::phys_to_virt;
#[cfg(feature = "selftest")]
use crate::error::{Error, Result};

const ALIGN: usize = 16;

#[repr(C)]
struct Block {
    /// Total block size in bytes, including this header.
    size: usize,
    /// Next free block; only meaningful while the block is free.
    next: *mut Block,
}

const HEADER_SIZE: usize = core::mem::size_of::<Block>();
const _: () = assert!(HEADER_SIZE == 16);
/// Smallest block we ever put on the free list. A block of exactly this size
/// has no payload but is still structurally valid and coalesces later.
const MIN_BLOCK: usize = HEADER_SIZE;
/// Pages allocated per grow when the heap cannot satisfy a request.
const DEFAULT_GROW_PAGES: usize = 16;

struct Heap {
    free_head: *mut Block,
    total_bytes: usize,
    used_bytes: usize,
    alloc_count: usize,
    segments: usize,
}

impl Heap {
    const fn new() -> Self {
        Self {
            free_head: ptr::null_mut(),
            total_bytes: 0,
            used_bytes: 0,
            alloc_count: 0,
            segments: 0,
        }
    }
}

/// The physical page allocator, kept separate from the heap free list so
/// `with_phys` never aliases the heap state `GlobalAlloc` mutates. The `busy`
/// flag turns a re-entrant `with_phys` (a closure that allocates from the
/// heap, which would try to grow through the physical allocator) into `None`
/// instead of a second `&mut PhysAllocator`.
struct PhysCell {
    inner: UnsafeCell<Option<PhysAllocator>>,
    busy: AtomicBool,
}

// SAFETY: single-core kernel; every access goes through the `irq_save`
// critical section and the `busy` flag below.
unsafe impl Sync for PhysCell {}

static PHYS: PhysCell = PhysCell {
    inner: UnsafeCell::new(None),
    busy: AtomicBool::new(false),
};

pub struct KernelHeap {
    inner: UnsafeCell<Heap>,
}

// SAFETY: single-core kernel; interrupt handlers never allocate, so all heap
// access is sequential on the boot CPU.
unsafe impl Sync for KernelHeap {}

impl KernelHeap {
    pub const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(Heap::new()),
        }
    }
}

#[global_allocator]
static HEAP: KernelHeap = KernelHeap::new();

#[inline]
fn align_up(v: usize, align: usize) -> usize {
    (v + align - 1) & !(align - 1)
}

/// Insert `block` (of `size` bytes) into the address-sorted free list and
/// coalesce it with an adjacent predecessor and/or successor.
///
/// SAFETY: `block` must point at `size` writable bytes inside a heap segment
/// and must not currently be on the free list.
unsafe fn insert_free(heap: &mut Heap, block: *mut Block, size: usize) {
    (*block).size = size;
    (*block).next = ptr::null_mut();

    let addr = block as usize;
    let end = addr + size;

    let mut prev: *mut Block = ptr::null_mut();
    let mut cur = heap.free_head;
    while !cur.is_null() && (cur as usize) < addr {
        prev = cur;
        cur = (*cur).next;
    }

    // Merge with the following block when physically adjacent.
    if !cur.is_null() && end == cur as usize {
        (*block).size = size + (*cur).size;
        (*block).next = (*cur).next;
    } else {
        (*block).next = cur;
    }

    if prev.is_null() {
        heap.free_head = block;
    } else if prev as usize + (*prev).size == addr {
        // Merge into the preceding block as well.
        (*prev).size += (*block).size;
        (*prev).next = (*block).next;
    } else {
        (*prev).next = block;
    }
}

/// Try to satisfy `layout` from the existing free list. Returns null when no
/// block fits (caller then grows the heap).
///
/// SAFETY: heap invariants must hold; caller has exclusive access to `heap`.
unsafe fn try_alloc(heap: &mut Heap, layout: Layout) -> *mut u8 {
    let align = layout.align().max(ALIGN);
    let payload = align_up(layout.size().max(1), ALIGN);

    let mut prev_link: *mut *mut Block = &mut heap.free_head;
    let mut block = heap.free_head;
    while !block.is_null() {
        let start = block as usize;
        let end = start + (*block).size;
        let user = align_up(start + HEADER_SIZE, align);
        let Some(alloc_end) = user.checked_add(payload) else {
            prev_link = &mut (*block).next;
            block = (*block).next;
            continue;
        };
        if alloc_end > end {
            prev_link = &mut (*block).next;
            block = (*block).next;
            continue;
        }

        // Unlink the whole block from the free list; we re-insert the pieces.
        let next_free = (*block).next;
        *prev_link = next_free;

        // Leading alignment padding becomes its own free block.
        let front_end = user - HEADER_SIZE;
        if front_end > start {
            let front_size = front_end - start;
            if front_size >= MIN_BLOCK {
                insert_free(heap, block, front_size);
            }
        }

        // Header sits immediately before the user pointer so `dealloc` can
        // find it regardless of the requested alignment.
        let header = (user - HEADER_SIZE) as *mut Block;
        // Size of the whole free block; the trailing remainder is carved off
        // and returned to the free list below.
        let mut block_size = end - (user - HEADER_SIZE);
        (*header).next = ptr::null_mut();

        // Trailing remainder goes back to the free list.
        let rest = end - alloc_end;
        if rest >= MIN_BLOCK {
            block_size -= rest;
            insert_free(heap, alloc_end as *mut Block, rest);
        }
        (*header).size = block_size;

        heap.used_bytes += block_size;
        heap.alloc_count += 1;
        return user as *mut u8;
    }
    ptr::null_mut()
}

/// Grow the heap by a contiguous page run and make it a free block.
/// Returns false when the physical allocator is out of memory.
///
/// SAFETY: caller has exclusive access to `heap`.
unsafe fn grow(heap: &mut Heap, layout: Layout) -> bool {
    let payload = align_up(layout.size().max(1), ALIGN);
    let align = layout.align().max(ALIGN);
    // Worst case the block needs header + payload + up to (align-1) padding.
    let need_bytes = payload
        .saturating_add(HEADER_SIZE)
        .saturating_add(align);
    let need_pages = ((need_bytes + PAGE_SIZE as usize - 1) / PAGE_SIZE as usize).max(1);
    let mut pages = DEFAULT_GROW_PAGES.max(need_pages);

    loop {
        let addr = with_phys(|p| p.allocate_zeroed(pages)).flatten();
        if let Some(addr) = addr {
            let size = pages * PAGE_SIZE as usize;
            heap.total_bytes += size;
            heap.segments += 1;
            // Heap blocks live in the high-half direct map, not at the low
            // physical alias (which the final page tables do not map).
            let virt = phys_to_virt(addr) as *mut Block;
            insert_free(heap, virt, size);
            return true;
        }
        if pages <= need_pages {
            return false;
        }
        pages = (pages / 2).max(need_pages);
    }
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // Preemption is active since stage 3b: interrupts are disabled across
        // the free-list/bitmap mutation so another thread cannot observe (or
        // modify) the heap half-way through an allocation.
        let was = cpu::irq_save();
        // SAFETY: see the Sync impl above; IF=0 gives exclusive access.
        let heap = &mut *self.inner.get();
        let p = try_alloc(heap, layout);
        let out = if !p.is_null() {
            p
        } else if !grow(heap, layout) {
            ptr::null_mut()
        } else {
            try_alloc(heap, layout)
        };
        cpu::irq_restore(was);
        out
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let was = cpu::irq_save();
        let heap = &mut *self.inner.get();
        let header = (ptr as usize - HEADER_SIZE) as *mut Block;
        let size = (*header).size;
        heap.used_bytes = heap.used_bytes.saturating_sub(size);
        heap.alloc_count = heap.alloc_count.saturating_sub(1);
        insert_free(heap, header, size);
        cpu::irq_restore(was);
    }
}

/// Hand the physical allocator over to the heap. Must be called after the
/// last direct `PhysAllocator` user (paging, ACPI, back buffer) and after the
/// kernel's own page tables are active.
pub fn init(phys: PhysAllocator) {
    let was = cpu::irq_save();
    // SAFETY: boot-time single-threaded initialisation; IF=0.
    let slot = unsafe { &mut *PHYS.inner.get() };
    *slot = Some(phys);
    cpu::irq_restore(was);
}

/// Run `f` with exclusive access to the physical allocator, with interrupts
/// disabled. Returns `None` if the heap was never initialised or when called
/// re-entrantly (e.g. the closure allocated from the heap).
///
/// The closure must not allocate from the heap (it may only use the physical
/// allocator and page tables); used by the thread layer to map/unmap stacks.
pub fn with_phys<R>(f: impl FnOnce(&mut PhysAllocator) -> R) -> Option<R> {
    let was = cpu::irq_save();
    if PHYS.busy.swap(true, Ordering::Acquire) {
        // Re-entrant use: refuse rather than alias the allocator.
        cpu::irq_restore(was);
        return None;
    }
    // SAFETY: the `busy` flag gives exclusive access on this single-core
    // kernel; `PhysCell` is a distinct object from the heap free list.
    let slot = unsafe { &mut *PHYS.inner.get() };
    let out = slot.as_mut().map(f);
    PHYS.busy.store(false, Ordering::Release);
    cpu::irq_restore(was);
    out
}

/// Snapshot for logging and the status screen.
#[derive(Clone, Copy)]
pub struct HeapStats {
    pub total_bytes: usize,
    pub used_bytes: usize,
    #[cfg(feature = "selftest")]
    pub free_bytes: usize,
    pub alloc_count: usize,
    pub segments: usize,
}

pub fn stats() -> HeapStats {
    let was = cpu::irq_save();
    // SAFETY: IF=0; snapshot is consistent with respect to other threads.
    let heap = unsafe { &*HEAP.inner.get() };
    let out = HeapStats {
        total_bytes: heap.total_bytes,
        used_bytes: heap.used_bytes,
        #[cfg(feature = "selftest")]
        free_bytes: heap.total_bytes.saturating_sub(heap.used_bytes),
        alloc_count: heap.alloc_count,
        segments: heap.segments,
    };
    cpu::irq_restore(was);
    out
}

/// Exercise the heap through the real `alloc` crate types: `Box`, `Vec`
/// growth (realloc path), `String` formatting, over-aligned allocation, and
/// a leak check that used bytes return to the baseline.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    use alloc::boxed::Box;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write as _;

    let base = stats();

    // 1. Box read/write.
    let b = Box::new(0x1234_5678_9ABC_DEF0u64);
    if *b != 0x1234_5678_9ABC_DEF0u64 {
        return Err(Error::corrupt("heap selftest: Box readback mismatch"));
    }
    drop(b);

    // 2. Vec growth (triggers realloc several times) with content check.
    let mut v: Vec<u64> = Vec::new();
    for i in 0..2048u64 {
        v.push(i * 3 + 1);
    }
    if v.len() != 2048 {
        return Err(Error::corrupt("heap selftest: Vec length mismatch"));
    }
    let mut sum = 0u64;
    for (i, x) in v.iter().enumerate() {
        if *x != (i as u64) * 3 + 1 {
            return Err(Error::corrupt("heap selftest: Vec content mismatch"));
        }
        sum = sum.wrapping_add(*x);
    }
    let expected: u64 = (0..2048u64).map(|i| i * 3 + 1).sum();
    if sum != expected {
        return Err(Error::corrupt("heap selftest: Vec checksum mismatch"));
    }
    drop(v);

    // 3. String formatting.
    let mut s = String::new();
    s.push_str("SnakeOS-rs heap: ");
    for i in 0..64u32 {
        let _ = write!(s, "{:02x}", i);
    }
    if s.len() != "SnakeOS-rs heap: ".len() + 128 || !s.starts_with("SnakeOS-rs heap: 00") {
        return Err(Error::corrupt("heap selftest: String content mismatch"));
    }
    drop(s);

    // 4. Over-aligned allocation (alignment > 16).
    let layout = Layout::from_size_align(96, 64).map_err(|_| Error::corrupt("heap selftest: bad layout"))?;
    // SAFETY: standard allocator call with a valid non-zero layout.
    let p = unsafe { alloc::alloc::alloc(layout) };
    if p.is_null() {
        return Err(Error::exhausted("heap selftest: over-aligned allocation failed"));
    }
    if (p as usize) % 64 != 0 {
        unsafe { alloc::alloc::dealloc(p, layout) };
        return Err(Error::corrupt("heap selftest: over-aligned pointer misaligned"));
    }
    // SAFETY: `p` covers 96 writable bytes.
    unsafe {
        for i in 0..96usize {
            *p.add(i) = (i as u8) ^ 0x5A;
        }
        for i in 0..96usize {
            if *p.add(i) != (i as u8) ^ 0x5A {
                alloc::alloc::dealloc(p, layout);
                return Err(Error::corrupt("heap selftest: over-aligned readback mismatch"));
            }
        }
        alloc::alloc::dealloc(p, layout);
    }

    // 5. Leak check: every temporary has been dropped.
    let after = stats();
    if after.used_bytes != base.used_bytes || after.alloc_count != base.alloc_count {
        return Err(Error::corrupt("heap selftest: leak detected (used bytes not restored)"));
    }

    // 6. Reuse / no-growth regression: repeated alloc/free cycles with the
    //    sizes the kernel uses at runtime (thread TCB, Vec churn) must reuse
    //    the existing segments instead of leaking or growing the heap.
    for i in 0..256u64 {
        let b = Box::new([i as u8; 608]);
        if b[0] != i as u8 || b[607] != i as u8 {
            return Err(Error::corrupt("heap selftest: churn Box readback mismatch"));
        }
        drop(b);
        let mut v: Vec<u64> = Vec::with_capacity(64);
        for j in 0..64u64 {
            v.push(i.wrapping_mul(64).wrapping_add(j));
        }
        if v[0] != i.wrapping_mul(64) || v[63] != i.wrapping_mul(64) + 63 {
            return Err(Error::corrupt("heap selftest: churn Vec content mismatch"));
        }
        drop(v);
    }
    let churned = stats();
    if churned.total_bytes != after.total_bytes
        || churned.segments != after.segments
        || churned.used_bytes != after.used_bytes
        || churned.alloc_count != after.alloc_count
    {
        return Err(Error::corrupt("heap selftest: churn leaked or grew the heap"));
    }

    kprintln!(
        "[kernel] heap: self-test ok (Box, Vec 2048 growth, String fmt, 64-byte align, 256x churn reuse, leak-free); {} KiB reserved in {} segment(s), {} live byte(s), {} KiB free",
        churned.total_bytes >> 10,
        churned.segments,
        churned.used_bytes,
        churned.free_bytes >> 10
    );
    crate::report!("heap.selftest", "ok");
    crate::report!("heap.reserved_kib", "{}", churned.total_bytes >> 10);
    crate::report!("heap.live_bytes", "{}", churned.used_bytes);
    Ok(())
}
