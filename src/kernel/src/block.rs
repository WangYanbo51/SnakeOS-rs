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
use alloc::sync::Arc;
#[cfg(feature = "selftest")]
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result};
#[cfg(feature = "selftest")]
use crate::kprintln;
use crate::task::sync::Mutex;

/// Conventional PC sector size (bytes).
pub const SECTOR_SIZE: usize = 512;

/// A random-access block device with fixed-size blocks.
pub trait BlockDevice: Send {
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

/// Forwarding impl so a `&mut D` can be used wherever an owned `D` is expected
/// (e.g. `BlockCache::new(&mut disk, ...)` in tests and self-tests).
impl<T: BlockDevice + ?Sized> BlockDevice for &mut T {
    fn name(&self) -> &'static str {
        (**self).name()
    }

    fn block_size(&self) -> usize {
        (**self).block_size()
    }

    fn num_blocks(&self) -> u64 {
        (**self).num_blocks()
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        (**self).read_blocks(lba, buf)
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        (**self).write_blocks(lba, buf)
    }

    fn flush(&mut self) -> Result<()> {
        (**self).flush()
    }
}

/// Validate an I/O request against a device geometry; returns the block count.
pub fn validate_range(block_size: usize, num_blocks: u64, lba: u64, len: usize) -> Result<usize> {
    if block_size == 0 || len == 0 || !len.is_multiple_of(block_size) {
        return Err(Error::invalid(
            "block: request length is not a positive multiple of the block size",
        )
        .context(core::format_args!(
            "lba {} len {} block_size {}",
            lba,
            len,
            block_size
        )));
    }
    let blocks = (len / block_size) as u64;
    if lba.checked_add(blocks).is_none_or(|end| end > num_blocks) {
        return Err(
            Error::invalid("block: request beyond end of device").context(core::format_args!(
                "lba {} blocks {} num_blocks {}",
                lba,
                blocks,
                num_blocks
            )),
        );
    }
    Ok(blocks as usize)
}

/// Opaque handle to a registered block device. The slot index alone is not a
/// handle: `generation` changes whenever a slot is reused, so a handle kept
/// across a `remove` fails cleanly instead of addressing another device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DeviceId {
    slot: usize,
    generation: u64,
}

impl core::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}#{}", self.slot, self.generation)
    }
}

/// Per-device state: the device itself sits behind its own mutex so the
/// registry lock is only held while looking up / cloning the handle, never
/// across an I/O wait.
struct DeviceCell {
    device: Mutex<Box<dyn BlockDevice>>,
}

struct Entry {
    generation: u64,
    name: &'static str,
    block_size: usize,
    num_blocks: u64,
    cell: Arc<DeviceCell>,
}

static DEVICES: Mutex<Vec<Option<Entry>>> = Mutex::new(Vec::new());
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Register a block device; returns its handle.
pub fn register(device: Box<dyn BlockDevice>) -> Result<DeviceId> {
    let name = device.name();
    let block_size = device.block_size();
    let num_blocks = device.num_blocks();
    let mut list = DEVICES.lock();
    if list.iter().flatten().any(|e| e.name == name) {
        return Err(Error::conflict("block: device name already registered"));
    }
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    let entry = Entry {
        generation,
        name,
        block_size,
        num_blocks,
        // Single-core kernel: devices are guarded by IRQ-safe locks, so `Arc`
        // only provides shared ownership (no cross-thread Send bound).
        #[allow(clippy::arc_with_non_send_sync)]
        cell: Arc::new(DeviceCell {
            device: Mutex::new(device),
        }),
    };
    let slot = if let Some(free) = list.iter().position(|e| e.is_none()) {
        list[free] = Some(entry);
        free
    } else {
        list.push(Some(entry));
        list.len() - 1
    };
    Ok(DeviceId { slot, generation })
}

/// Remove a device by handle (used by the self-test). Returns whether the
/// handle was still valid; stale handles never remove a reused slot.
#[cfg(feature = "selftest")]
pub fn remove(id: DeviceId) -> bool {
    let mut list = DEVICES.lock();
    match list.get_mut(id.slot) {
        Some(entry)
            if entry
                .as_ref()
                .is_some_and(|e| e.generation == id.generation) =>
        {
            *entry = None;
            true
        }
        _ => false,
    }
}

/// Number of registered block devices.
pub fn count() -> usize {
    DEVICES.lock().iter().flatten().count()
}

/// Handle of the `index`-th registered device (enumeration order).
pub fn id_at(index: usize) -> Option<DeviceId> {
    let list = DEVICES.lock();
    let mut seen = 0usize;
    for (slot, entry) in list.iter().enumerate() {
        if let Some(e) = entry {
            if seen == index {
                return Some(DeviceId {
                    slot,
                    generation: e.generation,
                });
            }
            seen += 1;
        }
    }
    None
}

/// `(name, block_size, num_blocks)` of device `id`.
pub fn info(id: DeviceId) -> Option<(&'static str, usize, u64)> {
    let list = DEVICES.lock();
    let e = list.get(id.slot)?.as_ref()?;
    if e.generation != id.generation {
        return None;
    }
    Some((e.name, e.block_size, e.num_blocks))
}

/// Run `f` on device `id`. Only the handle lookup happens under the registry
/// lock; the device's own lock is held for the duration of `f`, so an I/O
/// wait never blocks other devices or registry queries.
pub fn with_device<R>(id: DeviceId, f: impl FnOnce(&mut dyn BlockDevice) -> R) -> Option<R> {
    let cell = {
        let list = DEVICES.lock();
        let e = list.get(id.slot)?.as_ref()?;
        if e.generation != id.generation {
            return None;
        }
        e.cell.clone()
    };
    let mut dev = cell.device.lock();
    Some(f((*dev).as_mut()))
}

/// Stale or out-of-range handle error, carrying the handle's slot/generation.
fn stale_handle(id: DeviceId) -> Error {
    Error::missing("block: device handle is stale or out of range")
        .context(core::format_args!("device {}", id))
}

/// Read blocks from device `id`.
pub fn read_blocks(id: DeviceId, lba: u64, buf: &mut [u8]) -> Result<()> {
    match with_device(id, |d| d.read_blocks(lba, buf)) {
        Some(result) => {
            result.map_err(|e| e.context(core::format_args!("device {} lba {}", id, lba)))
        }
        None => Err(stale_handle(id)),
    }
}

/// Write blocks to device `id`.
pub fn write_blocks(id: DeviceId, lba: u64, buf: &[u8]) -> Result<()> {
    match with_device(id, |d| d.write_blocks(lba, buf)) {
        Some(result) => {
            result.map_err(|e| e.context(core::format_args!("device {} lba {}", id, lba)))
        }
        None => Err(stale_handle(id)),
    }
}

/// Flush device `id`.
pub fn flush(id: DeviceId) -> Result<()> {
    match with_device(id, |d| d.flush()) {
        Some(result) => result.map_err(|e| e.context(core::format_args!("device {}", id))),
        None => Err(stale_handle(id)),
    }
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
            return Err(Error::corrupt(
                "block selftest: registry not empty at start",
            ));
        }

        let disk = MockDisk {
            data: vec![0u8; SECTOR_SIZE * 8],
            block_size: SECTOR_SIZE,
            flushes: 0,
        };
        let idx = register(Box::new(disk))?;
        if count() != base + 1 {
            return Err(Error::corrupt(
                "block selftest: register did not add device",
            ));
        }
        if register(Box::new(MockDisk {
            data: vec![0u8; SECTOR_SIZE],
            block_size: SECTOR_SIZE,
            flushes: 0,
        }))
        .is_ok()
        {
            // Selftest cleanup: the duplicate-name rejection is the error reported.
            let _ = remove(idx);
            return Err(Error::corrupt(
                "block selftest: duplicate device name accepted",
            ));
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
        if with_device(idx, |d| d.name()) != Some("mock0")
            || info(idx) != Some(("mock0", SECTOR_SIZE, 8))
        {
            return Err(Error::corrupt("block selftest: device info mismatch"));
        }

        if !remove(idx) {
            return Err(Error::corrupt(
                "block selftest: valid handle rejected by remove",
            ));
        }
        if count() != base {
            return Err(Error::corrupt("block selftest: remove left device behind"));
        }
        if info(idx).is_some() || id_at(0).is_some() {
            return Err(Error::corrupt(
                "block selftest: stale handle still resolves",
            ));
        }
        kprintln!("[kernel] block: abstraction ok (mock disk read/write/flush, bounds, registry)");
        crate::report!("block.selftest", "ok");
        Ok(())
    }
}

#[cfg(feature = "selftest")]
pub use selftests::selftest;
