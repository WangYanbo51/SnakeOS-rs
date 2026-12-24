//! DMA buffer API and scatter-gather lists (stage 4d).
//!
//! Wraps `mem::DmaRegion` (contiguous physical pages below 4 GiB) in a
//! `DmaBuffer` that exposes both the physical address (programmed into device
//! DMA registers) and the high-half direct-map virtual address (CPU access).
//! x86 DMA is cache-coherent, so no explicit cache maintenance is required;
//! callers only keep the buffer alive while a transfer is in flight.
//!
//! `ScatterList` splits a buffer into `DmaSeg` runs for devices that consume
//! scatter-gather descriptor lists. `DmaDirection` names the transfer
//! direction in driver APIs and logs.
//!
//! Self-test: 1/4/16-page buffers (page aligned, below 4 GiB, zero/readback,
//! allocator accounting back to baseline), alignment and byte-sized requests,
//! scatter-list stitching, then a real DMA round-trip through QEMU `edu`'s DMA
//! engine when that device is present.

#[cfg(feature = "selftest")]
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use boot_abi::PAGE_SIZE;

use crate::error::{Error, Result};
#[cfg(feature = "selftest")]
use crate::kprintln;
use crate::mm::heap;
use crate::mm::mem::DmaRegion;

/// Highest physical address a 32-bit DMA device can reach (exclusive).
#[cfg(feature = "selftest")]
const DMA32_LIMIT: u64 = 0x1_0000_0000;

/// Number of `DmaBuffer`s currently alive (status screen).
static LIVE_BUFFERS: AtomicUsize = AtomicUsize::new(0);

/// Live DMA buffers (allocated with `alloc`/`alloc_aligned`/`alloc_bytes` and
/// not yet freed).
pub fn live_buffers() -> usize {
    LIVE_BUFFERS.load(Ordering::Relaxed)
}

/// A contiguous, page-aligned physical buffer below 4 GiB, owned by a driver
/// and usable for device DMA.
pub struct DmaBuffer {
    region: DmaRegion,
}

impl DmaBuffer {
    /// Allocate `pages` contiguous pages below 4 GiB.
    pub fn alloc(pages: usize) -> Result<Self> {
        let region = heap::with_phys(|phys| DmaRegion::alloc(phys, pages))
            .ok_or(Error::missing("dma: physical allocator unavailable"))?
            .ok_or(Error::exhausted("dma: no contiguous pages below 4 GiB"))?;
        LIVE_BUFFERS.fetch_add(1, Ordering::Relaxed);
        Ok(Self { region })
    }

    /// Allocate `pages` contiguous pages below 4 GiB, aligned to `align`
    /// bytes (power of two, at least one page).
    #[cfg(feature = "selftest")]
    pub fn alloc_aligned(pages: usize, align: u64) -> Result<Self> {
        let region = heap::with_phys(|phys| DmaRegion::alloc_aligned(phys, pages, align))
            .ok_or(Error::missing("dma: physical allocator unavailable"))?
            .ok_or(Error::exhausted(
                "dma: no aligned contiguous pages below 4 GiB",
            ))?;
        LIVE_BUFFERS.fetch_add(1, Ordering::Relaxed);
        Ok(Self { region })
    }

    /// Allocate enough contiguous pages to hold `len` bytes (rounded up to
    /// whole pages). Rejects zero-length requests.
    pub fn alloc_bytes(len: usize) -> Result<Self> {
        if len == 0 {
            return Err(Error::invalid("dma: zero-length buffer"));
        }
        let pages = len.div_ceil(PAGE_SIZE as usize);
        Self::alloc(pages)
    }

    /// Physical base address (page aligned, below 4 GiB).
    pub fn phys(&self) -> u64 {
        self.region.phys()
    }

    /// High-half direct-map virtual address as a raw integer.
    #[cfg(feature = "selftest")]
    pub fn virt(&self) -> u64 {
        self.region.virt() as u64
    }

    /// High-half direct-map pointer for CPU-side reads/writes.
    pub fn virt_ptr(&self) -> *mut u8 {
        self.region.virt()
    }

    /// Copy after device completion, while the CPU owns the buffer.
    pub fn copy_to(&self, dst: &mut [u8]) {
        assert!(dst.len() <= self.len());
        let src = self.virt_ptr();
        for (i, b) in dst.iter_mut().enumerate() {
            // SAFETY: the checked prefix is inside this direct-mapped buffer.
            *b = unsafe { core::ptr::read_volatile(src.add(i)) };
        }
    }

    /// Stage a write before handing the buffer to the device.
    pub fn copy_from(&mut self, src: &[u8]) {
        assert!(src.len() <= self.len());
        let dst = self.virt_ptr();
        for (i, &b) in src.iter().enumerate() {
            // SAFETY: the checked prefix is inside this direct-mapped buffer.
            unsafe { core::ptr::write_volatile(dst.add(i), b) };
        }
    }

    /// Usable size in bytes (whole pages).
    pub fn len(&self) -> usize {
        self.region.bytes()
    }

    /// Number of pages backing the buffer.
    #[cfg(feature = "selftest")]
    pub fn pages(&self) -> usize {
        self.region.pages()
    }

    /// Zero the whole buffer.
    pub fn zero(&self) {
        self.region.zero();
    }

    /// Release the pages back to the physical allocator.
    pub fn free(self) -> Result<()> {
        let region = self.region;
        match heap::with_phys(move |phys| region.free(phys)) {
            Some(true) => {
                LIVE_BUFFERS.fetch_sub(1, Ordering::Relaxed);
                Ok(())
            }
            Some(false) => Err(Error::corrupt("dma: free rejected by allocator")),
            None => Err(Error::missing("dma: physical allocator unavailable")),
        }
    }
}

/// Direction of a DMA transfer, for driver APIs and logs.
#[cfg(feature = "selftest")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DmaDirection {
    /// CPU memory -> device.
    ToDevice,
    /// Device -> CPU memory.
    FromDevice,
    /// Both directions (e.g. a shared descriptor ring or status block).
    Bidirectional,
}

#[cfg(feature = "selftest")]
impl DmaDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            DmaDirection::ToDevice => "to-device",
            DmaDirection::FromDevice => "from-device",
            DmaDirection::Bidirectional => "bidirectional",
        }
    }
}

/// One physically contiguous segment of a scatter-gather list.
#[cfg(feature = "selftest")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DmaSeg {
    pub phys: u64,
    pub len: usize,
}

/// A list of `DmaSeg` runs covering a DMA buffer (or several).
#[cfg(feature = "selftest")]
pub struct ScatterList {
    segs: Vec<DmaSeg>,
}

#[cfg(feature = "selftest")]
impl ScatterList {
    pub fn new() -> Self {
        Self { segs: Vec::new() }
    }

    /// Append one segment; rejects zero-length or overflowing segments.
    pub fn push(&mut self, phys: u64, len: usize) -> Result<()> {
        if len == 0 {
            return Err(Error::invalid("dma: zero-length scatter segment"));
        }
        if phys.checked_add(len as u64).is_none() {
            return Err(Error::invalid(
                "dma: scatter segment overflows address space",
            ));
        }
        self.segs.push(DmaSeg { phys, len });
        Ok(())
    }

    /// Split `buf` into segments of at most `max_seg` bytes each; the last
    /// segment holds the remainder.
    pub fn from_buffer(buf: &DmaBuffer, max_seg: usize) -> Result<Self> {
        if max_seg == 0 {
            return Err(Error::invalid("dma: zero max segment size"));
        }
        let mut list = Self::new();
        let mut off = 0usize;
        while off < buf.len() {
            let len = core::cmp::min(max_seg, buf.len() - off);
            list.push(buf.phys() + off as u64, len)?;
            off += len;
        }
        Ok(list)
    }

    pub fn segs(&self) -> &[DmaSeg] {
        &self.segs
    }

    /// Number of segments.
    pub fn len(&self) -> usize {
        self.segs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.segs.is_empty()
    }

    /// Total byte length covered by all segments.
    pub fn total_len(&self) -> usize {
        self.segs.iter().map(|s| s.len).sum()
    }
}

#[cfg(feature = "selftest")]
fn free_pages() -> Result<usize> {
    heap::with_phys(|phys| phys.stats().free_pages)
        .ok_or(Error::missing("dma: physical allocator unavailable"))
}

/// Exercise the DMA buffer API, scatter lists and a real device DMA transfer.
/// Runs with interrupts enabled (uses blocking waits); logs on success.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    let baseline = free_pages()?;
    let baseline_live = live_buffers();

    // ---- DmaBuffer: 1, 4 and 16 contiguous pages below 4 GiB -------------
    for pages in [1usize, 4, 16] {
        let mut buf = DmaBuffer::alloc(pages)?;
        let mut sample = [0; 3];
        buf.copy_from(&[1, 2, 3]);
        buf.copy_to(&mut sample);
        if sample != [1, 2, 3] {
            return Err(Error::corrupt("dma: prefix copy mismatch"));
        }
        if buf.pages() != pages {
            return Err(Error::corrupt("dma: buffer page count mismatch"));
        }
        let phys = buf.phys();
        let bytes = buf.len();
        if !phys.is_multiple_of(PAGE_SIZE) {
            return Err(Error::corrupt("dma: buffer not page aligned"));
        }
        if phys
            .checked_add(bytes as u64)
            .is_none_or(|end| end > DMA32_LIMIT)
        {
            return Err(Error::corrupt("dma: buffer not below 4 GiB"));
        }
        if buf.virt() != buf.virt_ptr() as u64 || buf.virt() == 0 {
            return Err(Error::corrupt("dma: buffer virtual address mismatch"));
        }
        let ptr = buf.virt_ptr();
        for p in 0..pages {
            let off = p * PAGE_SIZE as usize;
            // SAFETY: `buf` owns these pages through the direct map.
            unsafe {
                core::ptr::write_volatile(ptr.add(off), 0xA0 | p as u8);
                core::ptr::write_volatile(ptr.add(off + PAGE_SIZE as usize - 1), 0x50 | p as u8);
            }
        }
        for p in 0..pages {
            let off = p * PAGE_SIZE as usize;
            // SAFETY: as above.
            let (a, b) = unsafe {
                (
                    core::ptr::read_volatile(ptr.add(off)),
                    core::ptr::read_volatile(ptr.add(off + PAGE_SIZE as usize - 1)),
                )
            };
            if a != (0xA0 | p as u8) || b != (0x50 | p as u8) {
                return Err(Error::corrupt("dma: buffer readback mismatch"));
            }
        }
        buf.zero();
        for p in 0..pages {
            let off = p * PAGE_SIZE as usize;
            // SAFETY: as above.
            let (a, b) = unsafe {
                (
                    core::ptr::read_volatile(ptr.add(off)),
                    core::ptr::read_volatile(ptr.add(off + PAGE_SIZE as usize - 1)),
                )
            };
            if a != 0 || b != 0 {
                return Err(Error::corrupt("dma: buffer zero failed"));
            }
        }
        buf.free()?;
    }
    if free_pages()? != baseline {
        return Err(Error::corrupt(
            "dma: pool not balanced after page-size test",
        ));
    }

    // ---- Alignment and byte-sized requests --------------------------------
    let aligned = DmaBuffer::alloc_aligned(2, 65536)?;
    if aligned.phys() % 65536 != 0 || aligned.pages() != 2 {
        return Err(Error::corrupt("dma: 64 KiB aligned buffer not aligned"));
    }
    aligned.free()?;
    let bytes = DmaBuffer::alloc_bytes(4097)?;
    if bytes.pages() != 2 || bytes.len() < 4097 {
        return Err(Error::corrupt("dma: alloc_bytes rounding wrong"));
    }
    bytes.free()?;
    let small = DmaBuffer::alloc_bytes(64)?;
    if small.pages() != 1 || small.len() != PAGE_SIZE as usize {
        return Err(Error::corrupt("dma: 64-byte request should map one page"));
    }
    small.free()?;
    if DmaBuffer::alloc_bytes(0).is_ok() {
        return Err(Error::corrupt("dma: zero-length allocation accepted"));
    }
    if free_pages()? != baseline {
        return Err(Error::corrupt("dma: pool not balanced after aligned frees"));
    }

    // ---- ScatterList: page-granular and odd chunk sizes -------------------
    let buf = DmaBuffer::alloc(4)?;
    let page_list = ScatterList::from_buffer(&buf, PAGE_SIZE as usize)?;
    if page_list.len() != 4 || page_list.total_len() != buf.len() {
        return Err(Error::corrupt("dma: scatter list page split wrong"));
    }
    for (i, seg) in page_list.segs().iter().enumerate() {
        if seg.phys != buf.phys() + (i * PAGE_SIZE as usize) as u64 || seg.len != PAGE_SIZE as usize
        {
            return Err(Error::corrupt("dma: scatter segment address/length wrong"));
        }
    }
    let odd_list = ScatterList::from_buffer(&buf, 3000)?;
    let expect_segs = buf.len().div_ceil(3000);
    if odd_list.len() != expect_segs || odd_list.total_len() != buf.len() {
        return Err(Error::corrupt("dma: scatter list odd split wrong"));
    }
    let mut sum = 0usize;
    for seg in odd_list.segs() {
        if seg.phys != buf.phys() + sum as u64 || seg.len == 0 || seg.len > 3000 {
            return Err(Error::corrupt("dma: scatter list segment mismatch"));
        }
        sum += seg.len;
    }
    if sum != buf.len() {
        return Err(Error::corrupt("dma: scatter list does not cover buffer"));
    }
    let mut empty = ScatterList::new();
    if empty.push(buf.phys(), 0).is_ok() || !empty.is_empty() {
        return Err(Error::corrupt("dma: zero-length scatter segment accepted"));
    }
    if ScatterList::from_buffer(&buf, 0).is_ok() {
        return Err(Error::corrupt("dma: zero max segment size accepted"));
    }
    buf.free()?;
    if free_pages()? != baseline {
        return Err(Error::corrupt("dma: pool not balanced after scatter test"));
    }
    if live_buffers() != baseline_live {
        return Err(Error::corrupt(
            "dma: live buffer count not balanced after frees",
        ));
    }

    for d in [
        DmaDirection::ToDevice,
        DmaDirection::FromDevice,
        DmaDirection::Bidirectional,
    ] {
        if d.as_str().is_empty() {
            return Err(Error::internal("dma: direction has no name"));
        }
    }

    kprintln!(
        "[kernel] dma: buffer ok (1/4/16 pages, aligned, <4 GiB, zero/readback, pool balanced)"
    );
    crate::report!("dma.buffer", "ok");

    // The device DMA round-trip through QEMU edu lives in
    // `drivers::edu::dma_selftest()` and is invoked from `drivers::selftest()`
    // (keeps `mm` free of any `drivers` dependency, even in selftest builds).
    if free_pages()? != baseline {
        return Err(Error::corrupt("dma: pool not balanced after self-test"));
    }
    Ok(())
}

/// Snapshot of the DMA pool accounting: `(free physical pages, live buffers)`.
/// Used by `drivers::selftest()` to verify the edu DMA round-trip returns
/// every page and buffer it took.
#[cfg(feature = "selftest")]
pub(crate) fn pool_snapshot() -> Result<(usize, usize)> {
    Ok((free_pages()?, live_buffers()))
}
