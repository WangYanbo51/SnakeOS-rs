//! Block device abstraction (stage 6a).
//!
//! Storage drivers (NVMe in 6a, AHCI in 6b) expose fixed-size logical blocks
//! through the `BlockDevice` trait and register themselves in one small
//! global registry. Higher layers (partitions, block cache, VFS and FAT32 in
//! stage 6c/6d) only talk to this trait, so filesystem code never depends on
//! the transport.
//!
//! All calls run from thread context with interrupts enabled: the registry is
//! protected by a blocking `Mutex`, and a device may sleep while it waits for
//! an I/O completion. The self-test registers an in-memory mock disk, checks
//! the range validation and registry contract (duplicate names, removal) and
//! exercises read/write/flush through the registry before removing it again.

use alloc::boxed::Box;
#[cfg(feature = "selftest")]
use alloc::vec;
use alloc::vec::Vec;

use crate::error::{Error, Result};
#[cfg(feature = "selftest")]
use crate::kprintln;
use crate::task::sync::Mutex;

/// Conventional PC sector size (bytes).
pub const SECTOR_SIZE: usize = 512;

/// A random-access block device with fixed-size blocks.
pub trait BlockDevice {
    /// Stable short name (e.g. "nvme0").
    fn name(&self) -> &'static str;
    /// Logical block size in bytes.
    fn block_size(&self) -> usize;
    /// Total number of logical blocks.
    fn num_blocks(&self) -> u64;
    /// Read `buf.len() / block_size` blocks starting at `lba`.
    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()>;
    /// Write `buf.len() / block_size` blocks starting at `lba`.
    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()>;
    /// Flush volatile write caches to the medium.
    fn flush(&mut self) -> Result<()>;
}

/// Validate an I/O request against a device geometry; returns the block count.
pub fn validate_range(block_size: usize, num_blocks: u64, lba: u64, len: usize) -> Result<usize> {
    if block_size == 0 || len == 0 || len % block_size != 0 {
        return Err(Error::invalid(
            "block: request length is not a positive multiple of the block size",
        ));
    }
    let blocks = (len / block_size) as u64;
    if lba.checked_add(blocks).map_or(true, |end| end > num_blocks) {
        return Err(Error::invalid("block: request beyond end of device"));
    }
    Ok(blocks as usize)
}

static DEVICES: Mutex<Vec<Box<dyn BlockDevice>>> = Mutex::new(Vec::new());

/// Register a block device; returns its registry index.
pub fn register(device: Box<dyn BlockDevice>) -> Result<usize> {
    let mut list = DEVICES.lock();
    if list.iter().any(|d| d.name() == device.name()) {
        return Err(Error::conflict("block: device name already registered"));
    }
    list.push(device);
    Ok(list.len() - 1)
}

/// Remove a device by index (used by the self-test).
#[allow(dead_code)]
pub fn remove(index: usize) -> Option<Box<dyn BlockDevice>> {
    let mut list = DEVICES.lock();
    if index < list.len() {
        Some(list.remove(index))
    } else {
        None
    }
}

/// Number of registered block devices.
pub fn count() -> usize {
    DEVICES.lock().len()
}

/// `(name, block_size, num_blocks)` of device `index`.
pub fn info(index: usize) -> Option<(&'static str, usize, u64)> {
    with_device(index, |d| (d.name(), d.block_size(), d.num_blocks()))
}

/// Run `f` on device `index` while holding the registry lock.
pub fn with_device<R>(index: usize, f: impl FnOnce(&mut dyn BlockDevice) -> R) -> Option<R> {
    let mut list = DEVICES.lock();
    list.get_mut(index).map(|d| f(d.as_mut()))
}

/// Read blocks from device `index`.
pub fn read_blocks(index: usize, lba: u64, buf: &mut [u8]) -> Result<()> {
    with_device(index, |d| d.read_blocks(lba, buf))
        .unwrap_or(Err(Error::missing("block: device index out of range")))
}

/// Write blocks to device `index`.
pub fn write_blocks(index: usize, lba: u64, buf: &[u8]) -> Result<()> {
    with_device(index, |d| d.write_blocks(lba, buf))
        .unwrap_or(Err(Error::missing("block: device index out of range")))
}

/// Flush device `index`.
pub fn flush(index: usize) -> Result<()> {
    with_device(index, |d| d.flush())
        .unwrap_or(Err(Error::missing("block: device index out of range")))
}

// ---------------------------------------------------------------------------
// Self-test (in-memory mock disk; runs with interrupts enabled)
// ---------------------------------------------------------------------------

#[cfg(feature = "selftest")]
mod selftests {
use super::*;

struct MockDisk {
    data: Vec<u8>,
    block_size: usize,
    flushes: u32,
}

impl BlockDevice for MockDisk {
    fn name(&self) -> &'static str {
        "mock0"
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    fn num_blocks(&self) -> u64 {
        (self.data.len() / self.block_size) as u64
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        validate_range(self.block_size, self.num_blocks(), lba, buf.len())?;
        let off = (lba as usize) * self.block_size;
        buf.copy_from_slice(&self.data[off..off + buf.len()]);
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        validate_range(self.block_size, self.num_blocks(), lba, buf.len())?;
        let off = (lba as usize) * self.block_size;
        self.data[off..off + buf.len()].copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

/// Exercise the block registry and range validation with a mock disk.
/// Logs one line on success; leaves the registry empty again.
pub fn selftest() -> Result<()> {
    let base = count();
    if base != 0 {
        return Err(Error::corrupt("block selftest: registry not empty at start"));
    }

    let disk = MockDisk {
        data: vec![0u8; SECTOR_SIZE * 8],
        block_size: SECTOR_SIZE,
        flushes: 0,
    };
    let idx = register(Box::new(disk))?;
    if count() != base + 1 {
        return Err(Error::corrupt("block selftest: register did not add device"));
    }
    if register(Box::new(MockDisk {
        data: vec![0u8; SECTOR_SIZE],
        block_size: SECTOR_SIZE,
        flushes: 0,
    }))
    .is_ok()
    {
        let _ = remove(count() - 1);
        return Err(Error::corrupt("block selftest: duplicate device name accepted"));
    }

    // Read/write round trip across two blocks starting at LBA 2.
    let mut out = vec![0u8; SECTOR_SIZE * 2];
    for (i, b) in out.iter_mut().enumerate() {
        *b = (i as u8) ^ 0xA5;
    }
    write_blocks(idx, 2, &out)?;
    let mut back = vec![0u8; SECTOR_SIZE * 2];
    read_blocks(idx, 2, &mut back)?;
    if back != out {
        return Err(Error::corrupt("block selftest: readback mismatch"));
    }

    // Reject partial blocks, zero-length requests and out-of-range LBAs.
    let mut odd = [0u8; 100];
    if read_blocks(idx, 0, &mut odd).is_ok() {
        return Err(Error::corrupt("block selftest: partial block accepted"));
    }
    let mut one = [0u8; SECTOR_SIZE];
    if read_blocks(idx, 8, &mut one).is_ok() {
        return Err(Error::corrupt("block selftest: read past end accepted"));
    }
    if read_blocks(idx, 0, &mut []).is_ok() {
        return Err(Error::corrupt("block selftest: zero-length read accepted"));
    }
    if write_blocks(idx, 7, &out).is_ok() {
        return Err(Error::corrupt("block selftest: write past end accepted"));
    }
    flush(idx)?;
    if with_device(idx, |d| d.name()) != Some("mock0") || info(idx) != Some(("mock0", SECTOR_SIZE, 8)) {
        return Err(Error::corrupt("block selftest: device info mismatch"));
    }

    remove(idx);
    if count() != base {
        return Err(Error::corrupt("block selftest: remove left device behind"));
    }
    kprintln!(
        "[kernel] block: abstraction ok (mock disk read/write/flush, bounds, registry)"
    );
    crate::report!("block.selftest", "ok");
    Ok(())
}
}

#[cfg(feature = "selftest")]
pub use selftests::selftest;
