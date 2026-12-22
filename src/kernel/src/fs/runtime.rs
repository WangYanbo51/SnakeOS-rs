//! Runtime filesystem layer (stage 6e).
//!
//! The 6d self-test mounted FAT32 on a temporary stack of `PartitionSlice` +
//! `BlockCache` and threw it away. This module keeps one FAT32 volume mounted
//! for the lifetime of the kernel so the demo loop (and future user programs)
//! can read and write files through a small path-based API.
//!
//! Mounting scans the registered block devices (device 0 first, the same rule
//! as the 6d disk self-test) for the first partition whose boot sector looks
//! like FAT32, wraps it in a block cache and stores the `Fat32` instance in a
//! global `Mutex`. The partition device is leaked once at mount time so the
//! cache and filesystem can hold a `'static` borrow; the volume is never
//! unmounted.
//!
//! **Write policy:** production (real-hardware) builds are strictly read-only
//! (`WRITE_ENABLED = false`): mounting, reading and listing work, but every
//! mutating call is rejected before touching the disk and the mount path does
//! not even issue a device flush. Writes are enabled by the independent
//! `disk-write` feature, orthogonal to `selftest`: regression builds enable
//! both (`--features selftest,disk-write`, used by `scripts/check.ps1` against
//! disposable QEMU disk images), while turning on `selftest` alone does not
//! make the volume writable. Callers can query [`writable`] to skip write
//! attempts altogether.
//!
//! All calls run from thread context with interrupts enabled (the block
//! registry and the mount slot both use blocking mutexes). With no FAT32
//! volume attached the API reports `fs.runtime=none`, `fs.api=skipped` and
//! every accessor returns `Error::missing`; callers such as the demo treat
//! that as "optional persistence unavailable".

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::error::{Error, Kind, Result};
use crate::fs::block::{self, BlockDevice};
use crate::fs::block_cache::BlockCache;
use crate::fs::fat32::Fat32;
use crate::fs::partition;
use crate::fs::vfs::{DirEntry, FileStat, OpenFlags, Vfs};
use crate::task::sync::Mutex;

/// Whether this build may write to the mounted volume.
///
/// `false` in production builds (real-hardware safety: no disk writes, at
/// most reads), `true` only when the independent `disk-write` feature is on.
/// The `selftest` feature alone never changes this policy.
pub const WRITE_ENABLED: bool = cfg!(feature = "disk-write");

/// Whether write operations are compiled in for this build.
pub fn writable() -> bool {
    WRITE_ENABLED
}

/// Human-readable write policy for logs / reports.
pub fn mode_name() -> &'static str {
    if WRITE_ENABLED {
        "read-write"
    } else {
        "read-only"
    }
}

/// A partition view over a registered block device.
///
/// Unlike `PartitionSlice` this owns the device index instead of borrowing
/// the registry entry, so the FAT32 instance can live in a global.
struct KernelPartition {
    index: usize,
    name: &'static str,
    start_lba: u64,
    num_blocks: u64,
    block_size: usize,
}

impl BlockDevice for KernelPartition {
    fn name(&self) -> &'static str {
        self.name
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    fn num_blocks(&self) -> u64 {
        self.num_blocks
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        block::validate_range(self.block_size, self.num_blocks, lba, buf.len())?;
        block::read_blocks(self.index, self.start_lba + lba, buf)
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        block::validate_range(self.block_size, self.num_blocks, lba, buf.len())?;
        block::write_blocks(self.index, self.start_lba + lba, buf)
    }

    fn flush(&mut self) -> Result<()> {
        block::flush(self.index)
    }
}

type MountedFs = Fat32<BlockCache<'static>>;

struct Mounted {
    fs: MountedFs,
    device: &'static str,
    label: &'static str,
    cluster_bytes: u32,
    clusters: u32,
}

static MOUNT: Mutex<Option<Mounted>> = Mutex::new(None);

/// Public snapshot of the mounted volume (free clusters are read live).
#[derive(Clone, Copy)]
pub struct FsInfo {
    pub device: &'static str,
    pub label: &'static str,
    pub cluster_bytes: u32,
    pub clusters: u32,
    pub free_clusters: u32,
}

/// Cheap BPB pre-filter so non-FAT32 partitions (e.g. the FAT12/16 EFI
/// System Partition on the hybrid ISO) are skipped before allocating a block
/// cache. `Fat32::new` still performs the full validation.
fn looks_like_fat32(sector: &[u8; block::SECTOR_SIZE]) -> bool {
    if sector[510] != 0x55 || sector[511] != 0xAA {
        return false;
    }
    let bytes_per_sector = u16::from_le_bytes([sector[11], sector[12]]);
    let sectors_per_cluster = sector[13];
    let reserved = u16::from_le_bytes([sector[14], sector[15]]);
    let num_fats = sector[16];
    let root_entries = u16::from_le_bytes([sector[17], sector[18]]);
    let total16 = u16::from_le_bytes([sector[19], sector[20]]);
    let fat16 = u16::from_le_bytes([sector[22], sector[23]]);
    let fat32 = u32::from_le_bytes([sector[36], sector[37], sector[38], sector[39]]);
    bytes_per_sector == 512
        && sectors_per_cluster.is_power_of_two()
        && sectors_per_cluster <= 128
        && reserved != 0
        && num_fats != 0
        && root_entries == 0
        && total16 == 0
        && fat16 == 0
        && fat32 != 0
}

fn find_and_mount() -> Result<Option<Mounted>> {
    let devices = block::count();
    for index in 0..devices {
        let Some((name, block_size, num_blocks)) = block::info(index) else {
            continue;
        };
        if block_size != block::SECTOR_SIZE || num_blocks == 0 {
            continue;
        }
        let table = match block::with_device(index, |dev| partition::probe(dev)) {
            Some(Ok(t)) => t,
            // No partition table (or unreadable): normal for non-data disks.
            _ => continue,
        };
        for part in &table.partitions {
            if part.num_blocks < 16 {
                continue;
            }
            let mut boot = [0u8; block::SECTOR_SIZE];
            if block::read_blocks(index, part.start_lba, &mut boot).is_err() {
                continue;
            }
            if !looks_like_fat32(&boot) {
                continue;
            }
            let dev = Box::new(KernelPartition {
                index,
                name,
                start_lba: part.start_lba,
                num_blocks: part.num_blocks,
                block_size,
            });
            // The volume stays mounted forever, so leaking the partition
            // device to get a `'static` borrow is fine (one small allocation
            // per successful mount).
            let dev: &'static mut dyn BlockDevice = Box::leak(dev);
            let cache = match BlockCache::new(dev, 512, 512) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let mut fs = match Fat32::new(cache) {
                Ok(f) => f,
                Err(e) if matches!(e.kind(), Kind::Unsupported | Kind::Corrupt) => continue,
                Err(e) => return Err(e),
            };
            let label: &'static str = Box::leak(fs.label().into_boxed_str());
            let cluster_bytes = fs.cluster_bytes();
            let clusters = fs.cluster_count();
            // Make sure the volume is coherent before exposing it. A read-only
            // build never issues a flush: nothing was dirtied by mounting.
            if WRITE_ENABLED {
                fs.flush()?;
            }
            return Ok(Some(Mounted {
                fs,
                device: name,
                label,
                cluster_bytes,
                clusters,
            }));
        }
    }
    Ok(None)
}

fn report_mount(info: Option<FsInfo>) {
    crate::report!("fs.runtime.mode", "{}", mode_name());
    match info {
        Some(i) => {
            crate::report!("fs.runtime", "mounted");
            crate::report!("fs.runtime.device", "{}", i.device);
            crate::report!("fs.runtime.label", "{}", i.label);
            crate::report!("fs.runtime.clusters", "{}", i.clusters);
        }
        None => {
            crate::report!("fs.runtime", "none");
            crate::report!("fs.runtime.device", "-");
            crate::report!("fs.runtime.label", "-");
            crate::report!("fs.runtime.clusters", "0");
        }
    }
}

/// Mount the first FAT32 volume found on the registered block devices.
/// Returns `true` when a volume is mounted. Runs once at boot (both the
/// selftest and the production build); calling it again keeps the existing
/// mount and just re-reports its keys.
pub fn mount() -> Result<bool> {
    if MOUNT.lock().is_some() {
        report_mount(info());
        return Ok(true);
    }
    match find_and_mount()? {
        Some(m) => {
            crate::kprintln!(
                "[fs] runtime mounted {}: FAT32 \"{}\", {} clusters x {} B ({})",
                m.device,
                m.label,
                m.clusters,
                m.cluster_bytes,
                mode_name()
            );
            *MOUNT.lock() = Some(m);
            report_mount(info());
            Ok(true)
        }
        None => {
            crate::kprintln!("[fs] runtime: no FAT32 volume on any block device");
            report_mount(None);
            Ok(false)
        }
    }
}

/// Whether a FAT32 volume is currently mounted.
pub fn is_mounted() -> bool {
    MOUNT.lock().is_some()
}

/// Information about the mounted volume, or `None` when unmounted.
pub fn info() -> Option<FsInfo> {
    let mut guard = MOUNT.lock();
    guard.as_mut().map(|m| FsInfo {
        device: m.device,
        label: m.label,
        cluster_bytes: m.cluster_bytes,
        clusters: m.clusters,
        free_clusters: m.fs.free_clusters(),
    })
}

fn with_mounted<R>(f: impl FnOnce(&mut Mounted) -> Result<R>) -> Result<R> {
    let mut guard = MOUNT.lock();
    let Some(m) = guard.as_mut() else {
        return Err(Error::missing("fs: no FAT32 volume mounted"));
    };
    f(m)
}

/// Read a whole file into `buf`; returns the number of bytes read (clamped
/// to `buf.len()`). Returns `Error::missing` when unmounted or absent.
pub fn read_file(path: &str, buf: &mut [u8]) -> Result<usize> {
    with_mounted(|m| {
        let handle = m.fs.open(path, OpenFlags::READ_ONLY)?;
        let mut total = 0usize;
        let result = loop {
            if total == buf.len() {
                break Ok(total);
            }
            match m.fs.read(handle, total as u64, &mut buf[total..]) {
                Ok(0) => break Ok(total),
                Ok(n) => total += n,
                Err(e) => break Err(e),
            }
        };
        let closed = m.fs.close(handle);
        let total = result?;
        closed?;
        Ok(total)
    })
}

/// Create or truncate `path`, write `data` and flush the volume.
/// Read-only builds reject this without touching the disk.
pub fn write_file(path: &str, data: &[u8]) -> Result<()> {
    if !WRITE_ENABLED {
        return Err(Error::unsupported("fs: runtime volume is read-only"));
    }
    with_mounted(|m| {
        let handle = m.fs.open(path, OpenFlags::CREATE_TRUNCATE)?;
        let mut total = 0usize;
        let result = loop {
            if total == data.len() {
                break Ok(());
            }
            match m.fs.write(handle, total as u64, &data[total..]) {
                Ok(0) => break Err(Error::corrupt("fs: write made no progress")),
                Ok(n) => total += n,
                Err(e) => break Err(e),
            }
        };
        let closed = m.fs.close(handle);
        result?;
        closed?;
        m.fs.flush()
    })
}

/// Metadata of `path`.
#[allow(dead_code)]
pub fn stat(path: &str) -> Result<FileStat> {
    with_mounted(|m| m.fs.stat(path))
}

/// List a directory, appending entries to `out`.
#[allow(dead_code)]
pub fn list_dir(path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
    with_mounted(|m| m.fs.readdir(path, out))
}

/// Create a directory. Rejected on read-only builds.
#[allow(dead_code)]
pub fn mkdir(path: &str) -> Result<()> {
    if !WRITE_ENABLED {
        return Err(Error::unsupported("fs: runtime volume is read-only"));
    }
    with_mounted(|m| m.fs.mkdir(path))
}

/// Remove a regular file. Rejected on read-only builds.
#[allow(dead_code)]
pub fn remove(path: &str) -> Result<()> {
    if !WRITE_ENABLED {
        return Err(Error::unsupported("fs: runtime volume is read-only"));
    }
    with_mounted(|m| m.fs.unlink(path))
}

/// Whether `path` exists.
#[allow(dead_code)]
pub fn exists(path: &str) -> bool {
    with_mounted(|m| Ok(m.fs.lookup(path).is_ok())).unwrap_or(false)
}

/// Exercise the runtime API against the mounted volume (selftest builds):
/// read the fixture `HELLO.TXT`, then write/stat/read/list/unlink a 700-byte
/// file through the same functions the demo uses.
#[cfg(feature = "selftest")]
pub fn selftest_api() -> Result<()> {
    api_impl::run()
}

#[cfg(feature = "selftest")]
mod api_impl {
    use super::*;
    use crate::fs::fat32::{HELLO_CONTENT, HELLO_NAME};
    use crate::fs::vfs::FileKind;

    pub fn run() -> Result<()> {
        if !is_mounted() {
            crate::report!("fs.api", "skipped");
            return Ok(());
        }
        let mut hello = [0u8; 64];
        let n = read_file(HELLO_NAME, &mut hello)?;
        let hello_ok = n == HELLO_CONTENT.len() && &hello[..n] == HELLO_CONTENT;

        let mut pattern = Vec::with_capacity(700);
        for i in 0..700usize {
            pattern.push((i as u8).wrapping_mul(13).wrapping_add(5));
        }
        write_file("/API.TXT", &pattern)?;
        let st = stat("/API.TXT")?;
        let mut back = alloc::vec![0u8; 700];
        let rn = read_file("/API.TXT", &mut back)?;
        let mut root = Vec::new();
        list_dir("/", &mut root)?;
        let listed = root
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case("API.TXT") && e.kind == FileKind::File);
        remove("/API.TXT")?;
        let gone = stat("/API.TXT").is_err();

        let ok = hello_ok
            && st.kind == FileKind::File
            && st.size == 700
            && rn == 700
            && back == pattern
            && listed
            && gone;
        if !ok {
            crate::report!("fs.api", "failed");
            return Err(Error::corrupt("fs: runtime api selftest failed"));
        }
        crate::kprintln!(
            "[fs] runtime api ok (read_file HELLO.TXT, write/read/stat/list/unlink API.TXT 700 B)"
        );
        crate::report!("fs.api", "ok");
        Ok(())
    }
}
