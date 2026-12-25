//! Block cache (stage 6c): an LRU cache of dirty-tracked chunks on top of a
//! `BlockDevice`.
//!
//! `BlockCache` wraps any `BlockDevice` and keeps up to `capacity` fixed-size
//! cache chunks in memory (512 B or 4 KiB, always a multiple of the device's
//! logical block size). Its `BlockDevice` interface keeps the underlying
//! block size and block count, so callers can issue sector-granular requests
//! while the cache reads and writes whole chunks.
//!
//! Every cached chunk has a dirty bit. Writes only update the cached copy and
//! mark it dirty; dirty chunks are written back when they are evicted by the
//! LRU replacement policy and when `flush()` is called (which then flushes
//! the underlying device too). A read or partial write on a miss loads the
//! whole chunk first (read-modify-write).
//!
//! The self-test uses an in-memory counting disk: hit/miss accounting, LRU
//! eviction with writeback, flush persistence, cross-chunk and 512 B-chunk
//! requests, plus bounds and argument rejection.

use alloc::vec::Vec;

use crate::block::{self, BlockDevice};
use crate::error::{Error, Result};

/// Cache chunk sizes exercised by the cache (any multiple of the device
/// block size works, these are the two conventional ones).
#[cfg(feature = "selftest")]
pub const CACHE_BLOCK_512: usize = 512;
#[cfg(feature = "selftest")]
pub const CACHE_BLOCK_4K: usize = 4096;

struct Entry {
    /// Cache chunk index (in units of `cache_block_size`).
    index: u64,
    data: Vec<u8>,
    dirty: bool,
    last_used: u64,
    valid: bool,
}

/// Statistics snapshot of a `BlockCache`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub writebacks: u64,
    pub evictions: u64,
    pub flushes: u64,
}

/// LRU block cache wrapping a block device.
///
/// Owns the wrapped device by value (`D`), so a cache can be stored in a
/// long-lived mount without leaking a `&'static mut` borrow. To wrap a
/// borrowed device, pass `&mut device` (`&mut T: BlockDevice`).
pub struct BlockCache<D: BlockDevice> {
    device: D,
    cache_block_size: usize,
    device_block_size: usize,
    /// Device blocks per cache chunk.
    per_chunk: u64,
    device_blocks: u64,
    capacity: usize,
    entries: Vec<Entry>,
    tick: u64,
    stats: CacheStats,
}

impl<D: BlockDevice> BlockCache<D> {
    /// Wrap `device`. `cache_block_size` must be a positive multiple of the
    /// device block size and divide the device size; `capacity` is the
    /// maximum number of chunks held in memory.
    pub fn new(device: D, cache_block_size: usize, capacity: usize) -> Result<Self> {
        let device_block_size = device.block_size();
        if device_block_size == 0 {
            return Err(Error::invalid("cache: device block size is zero"));
        }
        if cache_block_size == 0 || !cache_block_size.is_multiple_of(device_block_size) {
            return Err(Error::invalid(
                "cache: chunk size is not a positive multiple of the device block size",
            ));
        }
        if capacity == 0 {
            return Err(Error::invalid("cache: capacity must be at least one chunk"));
        }
        let per_chunk = (cache_block_size / device_block_size) as u64;
        let device_blocks = device.num_blocks();
        if device_blocks == 0 || !device_blocks.is_multiple_of(per_chunk) {
            return Err(Error::invalid(
                "cache: device size is not a multiple of the chunk size",
            ));
        }
        Ok(Self {
            device,
            cache_block_size,
            device_block_size,
            per_chunk,
            device_blocks,
            capacity,
            entries: Vec::new(),
            tick: 0,
            stats: CacheStats::default(),
        })
    }

    #[cfg(feature = "selftest")]
    pub fn cache_block_size(&self) -> usize {
        self.cache_block_size
    }

    #[cfg(feature = "selftest")]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of chunks currently held (valid entries).
    #[cfg(feature = "selftest")]
    pub fn cached_chunks(&self) -> usize {
        self.entries.iter().filter(|e| e.valid).count()
    }

    /// Number of cached chunks with unwritten changes.
    #[cfg(feature = "selftest")]
    pub fn dirty_chunks(&self) -> usize {
        self.entries.iter().filter(|e| e.valid && e.dirty).count()
    }

    #[cfg(feature = "selftest")]
    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Drop every cached chunk without writing anything back.
    #[cfg(feature = "selftest")]
    pub fn invalidate(&mut self) {
        for e in &mut self.entries {
            e.valid = false;
            e.dirty = false;
        }
    }

    /// Find or load `chunk` and return its slot index.
    fn acquire(&mut self, chunk: u64) -> Result<usize> {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.valid && e.index == chunk)
        {
            self.tick += 1;
            self.entries[pos].last_used = self.tick;
            self.stats.hits += 1;
            return Ok(pos);
        }
        self.stats.misses += 1;

        let slot = if let Some(pos) = self.entries.iter().position(|e| !e.valid) {
            pos
        } else if self.entries.len() < self.capacity {
            self.entries
                .try_reserve(1)
                .map_err(|_| Error::exhausted("cache: entry"))?;
            self.entries.push(Entry {
                index: 0,
                data: Vec::new(),
                dirty: false,
                last_used: 0,
                valid: false,
            });
            self.entries.len() - 1
        } else {
            let pos = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
                .ok_or(Error::internal("cache: no eviction candidate"))?;
            self.stats.evictions += 1;
            pos
        };

        // Write back a dirty victim before overwriting it.
        if self.entries[slot].valid && self.entries[slot].dirty {
            let victim_lba = self.entries[slot].index * self.per_chunk;
            self.device
                .write_blocks(victim_lba, &self.entries[slot].data)?;
            self.entries[slot].dirty = false;
            self.stats.writebacks += 1;
        }
        self.entries[slot].valid = false;
        self.entries[slot].dirty = false;

        // Load the chunk from the device.
        let need = self.cache_block_size;
        if self.entries[slot].data.len() != need {
            let data = &mut self.entries[slot].data;
            data.try_reserve_exact(need.saturating_sub(data.len()))
                .map_err(|_| Error::exhausted("cache: block buffer"))?;
            data.resize(need, 0);
        }
        let load_lba = chunk * self.per_chunk;
        self.device
            .read_blocks(load_lba, &mut self.entries[slot].data)?;

        self.tick += 1;
        let entry = &mut self.entries[slot];
        entry.index = chunk;
        entry.dirty = false;
        entry.last_used = self.tick;
        entry.valid = true;
        Ok(slot)
    }

    pub fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        block::validate_range(self.device_block_size, self.device_blocks, lba, buf.len())?;
        let mut done = 0usize;
        let mut cur = lba;
        while done < buf.len() {
            let chunk = cur / self.per_chunk;
            let within = (cur % self.per_chunk) as usize * self.device_block_size;
            let slot = self.acquire(chunk)?;
            let take = core::cmp::min(buf.len() - done, self.cache_block_size - within);
            buf[done..done + take].copy_from_slice(&self.entries[slot].data[within..within + take]);
            done += take;
            cur += (take / self.device_block_size) as u64;
        }
        Ok(())
    }

    pub fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        block::validate_range(self.device_block_size, self.device_blocks, lba, buf.len())?;
        let mut done = 0usize;
        let mut cur = lba;
        while done < buf.len() {
            let chunk = cur / self.per_chunk;
            let within = (cur % self.per_chunk) as usize * self.device_block_size;
            let slot = self.acquire(chunk)?;
            let take = core::cmp::min(buf.len() - done, self.cache_block_size - within);
            self.entries[slot].data[within..within + take].copy_from_slice(&buf[done..done + take]);
            self.entries[slot].dirty = true;
            done += take;
            cur += (take / self.device_block_size) as u64;
        }
        Ok(())
    }

    /// Write back every dirty chunk, then flush the underlying device.
    pub fn flush(&mut self) -> Result<()> {
        for i in 0..self.entries.len() {
            if self.entries[i].valid && self.entries[i].dirty {
                let lba = self.entries[i].index * self.per_chunk;
                self.device.write_blocks(lba, &self.entries[i].data)?;
                self.entries[i].dirty = false;
                self.stats.writebacks += 1;
            }
        }
        self.device.flush()?;
        self.stats.flushes += 1;
        Ok(())
    }
}

impl<D: BlockDevice> BlockDevice for BlockCache<D> {
    fn name(&self) -> &'static str {
        self.device.name()
    }

    fn block_size(&self) -> usize {
        self.device_block_size
    }

    fn num_blocks(&self) -> u64 {
        self.device_blocks
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        BlockCache::read_blocks(self, lba, buf)
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        BlockCache::write_blocks(self, lba, buf)
    }

    fn flush(&mut self) -> Result<()> {
        BlockCache::flush(self)
    }
}

// ---------------------------------------------------------------------------
// Self-test (counting disk in memory)
// ---------------------------------------------------------------------------

#[cfg(feature = "selftest")]
mod selftest_impl {
    use super::*;
    use crate::error::Kind;
    use crate::kprintln;
    use alloc::vec;

    const SECTOR: usize = 512;

    struct CountingDisk {
        data: Vec<u8>,
        reads: u32,
        writes: u32,
        flushes: u32,
    }

    impl CountingDisk {
        fn new(sectors: usize) -> Self {
            Self {
                data: vec![0u8; sectors * SECTOR],
                reads: 0,
                writes: 0,
                flushes: 0,
            }
        }
    }

    impl BlockDevice for CountingDisk {
        fn name(&self) -> &'static str {
            "counting0"
        }

        fn block_size(&self) -> usize {
            SECTOR
        }

        fn num_blocks(&self) -> u64 {
            (self.data.len() / SECTOR) as u64
        }

        fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
            block::validate_range(SECTOR, self.num_blocks(), lba, buf.len())?;
            self.reads += 1;
            let off = lba as usize * SECTOR;
            buf.copy_from_slice(&self.data[off..off + buf.len()]);
            Ok(())
        }

        fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
            block::validate_range(SECTOR, self.num_blocks(), lba, buf.len())?;
            self.writes += 1;
            let off = lba as usize * SECTOR;
            self.data[off..off + buf.len()].copy_from_slice(buf);
            Ok(())
        }

        fn flush(&mut self) -> Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    fn pattern(len: usize, mul: u8, xor: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(mul) ^ xor)
            .collect()
    }

    pub fn run() -> Result<()> {
        let a = pattern(SECTOR, 7, 0x11);
        let b = pattern(SECTOR, 13, 0x5A);
        let cross = pattern(SECTOR * 3, 29, 0xC3);

        // ---- 4 KiB chunks over 512 B sectors ------------------------------
        let mut disk = CountingDisk::new(64); // 8 chunks of 4 KiB
        {
            let mut cache = BlockCache::new(&mut disk, CACHE_BLOCK_4K, 3)?;
            if cache.block_size() != SECTOR
                || cache.num_blocks() != 64
                || cache.cache_block_size() != CACHE_BLOCK_4K
                || cache.capacity() != 3
                || cache.name() != "counting0"
            {
                return Err(Error::corrupt("cache selftest: geometry wrong"));
            }

            // One miss, then hits inside the same chunk.
            let mut sec = [0u8; SECTOR];
            cache.read_blocks(0, &mut sec)?;
            cache.read_blocks(0, &mut sec)?;
            cache.read_blocks(5, &mut sec)?;
            let st = cache.stats();
            if st.misses != 1 || st.hits != 2 || cache.cached_chunks() != 1 {
                return Err(Error::corrupt("cache selftest: hit/miss accounting wrong"));
            }

            // Writes only dirty the cached copy; no device write yet.
            cache.write_blocks(1, &a)?;
            cache.write_blocks(2, &b)?;
            if cache.stats().writebacks != 0 || cache.dirty_chunks() != 1 {
                return Err(Error::corrupt(
                    "cache selftest: write reached the device before eviction",
                ));
            }
            let mut ra = [0u8; SECTOR];
            let mut rb = [0u8; SECTOR];
            cache.read_blocks(1, &mut ra)?;
            cache.read_blocks(2, &mut rb)?;
            if ra != a[..] || rb != b[..] {
                return Err(Error::corrupt("cache selftest: cached readback mismatch"));
            }

            // Fill the cache with chunks 1 and 2, then touch chunk 3: LRU
            // chunk 0 is dirty and must be written back on eviction.
            cache.read_blocks(8, &mut sec)?;
            cache.read_blocks(16, &mut sec)?;
            cache.read_blocks(24, &mut sec)?;
            let st = cache.stats();
            if st.evictions != 1 || st.writebacks != 1 || cache.dirty_chunks() != 0 {
                return Err(Error::corrupt(
                    "cache selftest: LRU eviction/writeback wrong",
                ));
            }
            let hits = cache.stats().hits;
            cache.read_blocks(24, &mut sec)?;
            if cache.stats().hits != hits + 1 {
                return Err(Error::corrupt(
                    "cache selftest: freshly loaded chunk not cached",
                ));
            }

            // Dirty chunk 2 and flush: writeback + device flush.
            cache.write_blocks(16, &a)?;
            cache.flush()?;
            let st = cache.stats();
            if st.writebacks != 2 || st.flushes != 1 || cache.dirty_chunks() != 0 {
                return Err(Error::corrupt(
                    "cache selftest: flush did not write back the dirty chunk",
                ));
            }

            // Cross-chunk unaligned write: sectors 39..42 span chunks 4/5.
            cache.write_blocks(39, &cross)?;
            cache.flush()?;

            // invalidate() drops a dirty chunk without writing it back.
            cache.write_blocks(50, &a)?;
            let wb = cache.stats().writebacks;
            cache.invalidate();
            if cache.cached_chunks() != 0
                || cache.dirty_chunks() != 0
                || cache.stats().writebacks != wb
            {
                return Err(Error::corrupt(
                    "cache selftest: invalidate did not drop cached chunks",
                ));
            }

            // Bounds and misalignment rejection.
            let mut one = [0u8; SECTOR];
            match cache.read_blocks(64, &mut one) {
                Err(e) if e.kind() == Kind::Invalid => {}
                _ => return Err(Error::corrupt("cache selftest: read past end accepted")),
            }
            if cache.read_blocks(0, &mut [0u8; 100]).is_ok() {
                return Err(Error::corrupt(
                    "cache selftest: partial-sector read accepted",
                ));
            }
            if cache.write_blocks(63, &cross).is_ok() {
                return Err(Error::corrupt("cache selftest: write past end accepted"));
            }
        }
        // Raw device contents after the cache is dropped.
        let sec = |lba: usize| &disk.data[lba * SECTOR..(lba + 1) * SECTOR];
        if sec(1) != &a[..] || sec(2) != &b[..] {
            return Err(Error::corrupt(
                "cache selftest: evicted dirty chunk not on the device",
            ));
        }
        if sec(16) != &a[..] {
            return Err(Error::corrupt(
                "cache selftest: flushed dirty chunk not on the device",
            ));
        }
        if sec(39) != &cross[0..SECTOR]
            || sec(40) != &cross[SECTOR..2 * SECTOR]
            || sec(41) != &cross[2 * SECTOR..3 * SECTOR]
        {
            return Err(Error::corrupt(
                "cache selftest: cross-chunk write not on the device",
            ));
        }
        if sec(50).iter().any(|&x| x != 0) {
            return Err(Error::corrupt(
                "cache selftest: invalidated dirty chunk reached the device",
            ));
        }
        if disk.writes != 4 || disk.flushes != 2 {
            return Err(Error::corrupt(
                "cache selftest: unexpected device write/flush count",
            ));
        }

        // ---- 512 B chunks: one sector per chunk ---------------------------
        let mut s1 = vec![0u8; SECTOR];
        s1[0] = 0x77;
        let mut s2 = vec![0u8; SECTOR];
        s2[0] = 0x88;
        let mut small = CountingDisk::new(16);
        {
            let mut cache = BlockCache::new(&mut small, CACHE_BLOCK_512, 2)?;
            if cache.cache_block_size() != CACHE_BLOCK_512 {
                return Err(Error::corrupt("cache selftest: 512 B chunk mode wrong"));
            }
            cache.write_blocks(3, &s1)?;
            cache.write_blocks(4, &s2)?;
            // Cache holds chunks 3 and 4; touching chunk 5 evicts chunk 3.
            let mut tmp = [0u8; SECTOR];
            cache.read_blocks(5, &mut tmp)?;
            cache.flush()?;
            if cache.stats().evictions != 1 || cache.stats().writebacks != 2 {
                return Err(Error::corrupt(
                    "cache selftest: 512 B eviction accounting wrong",
                ));
            }
            // Reload both sectors from the device and compare.
            let mut r1 = [0u8; SECTOR];
            let mut r2 = [0u8; SECTOR];
            cache.read_blocks(3, &mut r1)?;
            cache.read_blocks(4, &mut r2)?;
            if r1 != s1[..] || r2 != s2[..] {
                return Err(Error::corrupt(
                    "cache selftest: 512 B chunk readback mismatch",
                ));
            }
        }
        if small.data[3 * SECTOR..4 * SECTOR] != s1[..]
            || small.data[4 * SECTOR..5 * SECTOR] != s2[..]
        {
            return Err(Error::corrupt(
                "cache selftest: 512 B chunk writeback missing",
            ));
        }

        // ---- Invalid geometry arguments -----------------------------------
        let mut odd = CountingDisk::new(60); // not a multiple of 8 sectors
        let checks: [(usize, usize); 5] = [
            (1000, 4),           // not a multiple of the sector size
            (256, 4),            // smaller than a device block
            (4096, 0),           // zero capacity
            (CACHE_BLOCK_4K, 4), // 60 sectors is not a multiple of 8
            (0, 4),              // zero chunk size
        ];
        for (chunk, cap) in checks {
            match BlockCache::new(&mut odd, chunk, cap) {
                Err(e) if e.kind() == Kind::Invalid => {}
                _ => {
                    return Err(Error::corrupt(
                        "cache selftest: invalid cache geometry accepted",
                    ))
                }
            }
        }

        kprintln!(
            "[kernel] block_cache: ok (4 KiB + 512 B chunks, LRU eviction, dirty writeback, flush, bounds)"
        );
        crate::report!("cache.hit", "ok");
        crate::report!("cache.lru", "ok");
        crate::report!("cache.flush", "ok");
        crate::report!("cache.bounds", "ok");
        crate::report!("cache.selftest", "ok");
        Ok(())
    }
}

/// Exercise the block cache against an in-memory counting disk.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    selftest_impl::run()
}
