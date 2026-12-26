//! Shared VFS namespace. A volatile /tmp exists with or without a FAT32
//! root. User programs can mutate ramfs only. Kernel disk writes require
//! the disk-write feature and flush before returning.
//!
//! The mount mutex may block. Call from thread context with interrupts on.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::block::{self, BlockDevice};
use crate::error::{Error, Kind, Result};
use crate::fs::block_cache::BlockCache;
use crate::fs::fat32::Fat32;
use crate::fs::partition;
use crate::fs::vfs::{DirEntry, FileHandle, FileStat, MountTable, OpenFlags};
use crate::task::sync::Mutex;

/// Whether this build may write to the mounted volume.
///
/// `false` in production builds (real-hardware safety: no disk writes, at
/// most reads), `true` only when the independent `disk-write` feature is on.
/// The `selftest` feature alone never changes this policy.
pub const WRITE_ENABLED: bool = cfg!(feature = "disk-write");

/// Whether the kernel may write to FAT32.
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
    device: block::DeviceId,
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
        block::read_blocks(self.device, self.start_lba + lba, buf)
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        block::validate_range(self.block_size, self.num_blocks, lba, buf.len())?;
        block::write_blocks(self.device, self.start_lba + lba, buf)
    }

    fn flush(&mut self) -> Result<()> {
        block::flush(self.device)
    }
}

/// Fixed-capacity FAT volume label (11 on-disk bytes, trailing blanks trimmed,
/// non-printable bytes replaced with `?`). Stored by value so neither the
/// mount nor `FsInfo` needs a leaked `&'static str`.
#[derive(Clone, Copy)]
pub struct VolumeLabel {
    bytes: [u8; 11],
    len: u8,
}

impl VolumeLabel {
    pub const EMPTY: Self = Self {
        bytes: [0; 11],
        len: 0,
    };

    pub fn from_str(s: &str) -> Self {
        let mut out = Self::EMPTY;
        for &b in s.as_bytes() {
            if (out.len as usize) >= out.bytes.len() {
                break;
            }
            let ch = if (0x20..0x7F).contains(&b) { b } else { b'?' };
            out.bytes[out.len as usize] = ch;
            out.len += 1;
        }
        out
    }

    pub fn as_str(&self) -> &str {
        // Only printable ASCII is ever stored.
        core::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }
}

impl core::fmt::Display for VolumeLabel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

struct Mounted {
    /// Shared namespace with optional FAT32 at `/`.
    table: MountTable,
    tmp: u32,
    disk: Option<Disk>,
}

struct Disk {
    mount_id: u32,
    device: &'static str,
    device_id: block::DeviceId,
    label: VolumeLabel,
    cluster_bytes: u32,
    clusters: u32,
}

static MOUNT: Mutex<Option<Mounted>> = Mutex::new(None);

/// Public snapshot of the mounted volume (free clusters are read live).
#[derive(Clone, Copy)]
pub struct FsInfo {
    pub device: &'static str,
    /// Stable block-device handle backing the mounted volume.
    pub device_id: block::DeviceId,
    pub label: VolumeLabel,
    pub cluster_bytes: u32,
    pub clusters: u32,
    /// Live free-cluster count when the backend tracks it; `None` is reported
    /// as-is instead of being folded to zero.
    pub free_clusters: Option<u32>,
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

fn find_and_mount(mounts: &mut MountTable) -> Result<Option<Disk>> {
    let devices = block::count();
    for index in 0..devices {
        let Some(id) = block::id_at(index) else {
            continue;
        };
        let Some((name, block_size, num_blocks)) = block::info(id) else {
            continue;
        };
        if block_size != block::SECTOR_SIZE || num_blocks == 0 {
            continue;
        }
        let table = match partition::cached_table(id) {
            Some(t) => t,
            None => match block::with_device(id, |dev| partition::probe(dev)) {
                Some(Ok(t)) => t,
                // No partition table (or unreadable): normal for non-data disks.
                _ => continue,
            },
        };
        for part in &table.partitions {
            if part.num_blocks < 16 {
                continue;
            }
            let mut boot = [0u8; block::SECTOR_SIZE];
            if block::read_blocks(id, part.start_lba, &mut boot).is_err() {
                continue;
            }
            if !looks_like_fat32(&boot) {
                continue;
            }
            let dev = KernelPartition {
                device: id,
                name,
                start_lba: part.start_lba,
                num_blocks: part.num_blocks,
                block_size,
            };
            // The cache owns the partition view and the FAT32 instance owns
            // the cache, so the mount lives in the global slot without any
            // leaked borrows.
            let cache = match BlockCache::new(dev, 512, 512) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let mut fs = match Fat32::new(cache) {
                Ok(f) => f,
                Err(e) if matches!(e.kind(), Kind::Unsupported | Kind::Corrupt) => continue,
                Err(e) => return Err(e),
            };
            let label = VolumeLabel::from_str(&fs.label());
            let cluster_bytes = fs.cluster_bytes();
            let clusters = fs.cluster_count();
            // Make sure the volume is coherent before exposing it. A read-only
            // build never issues a flush: nothing was dirtied by mounting.
            if WRITE_ENABLED {
                fs.flush()?;
            }
            let mount_id = mounts.mount("/", Box::new(fs))?;
            return Ok(Some(Disk {
                mount_id,
                device: name,
                device_id: id,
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
    if MOUNT.lock().is_none() {
        let mut table = MountTable::new();
        let tmp = table.mount("/tmp", Box::new(super::vfs::RamFs::default()))?;
        table.mount("/dev", Box::new(super::vfs::DevFs))?;
        let disk = find_and_mount(&mut table);
        let (disk, error) = match disk {
            Ok(volume) => (volume, None),
            Err(e) => (None, Some(e)),
        };
        *MOUNT.lock() = Some(Mounted { table, tmp, disk });
        if let Some(e) = error {
            return Err(e);
        }
    }
    let disk = info();
    report_mount(disk);
    Ok(disk.is_some())
}

/// Whether a FAT32 volume is currently mounted.
pub fn is_mounted() -> bool {
    MOUNT.lock().as_ref().is_some_and(|m| m.disk.is_some())
}

/// Information about the mounted volume, or `None` when unmounted.
pub fn info() -> Option<FsInfo> {
    let mut guard = MOUNT.lock();
    let mounted = guard.as_mut()?;
    let m = mounted.disk.as_ref()?;
    Some(FsInfo {
        device: m.device,
        device_id: m.device_id,
        label: m.label,
        cluster_bytes: m.cluster_bytes,
        clusters: m.clusters,
        free_clusters: mounted.table.free_clusters(m.mount_id),
    })
}

fn with_mounted<R>(f: impl FnOnce(&mut Mounted) -> Result<R>) -> Result<R> {
    let mut guard = MOUNT.lock();
    let Some(m) = guard.as_mut() else {
        return Err(Error::missing("fs: namespace not initialized"));
    };
    f(m)
}

impl Mounted {
    // Check the resolved mount, never the raw pathname prefix.
    fn writable_mount(&self, path: &str, kernel: bool) -> Result<u32> {
        let id = self.table.mount_id(path)?;
        if id == self.tmp
            || (kernel && WRITE_ENABLED && self.disk.as_ref().is_some_and(|d| d.mount_id == id))
        {
            return Ok(id);
        }
        // Keep the kernel path API's Unsupported contract. User descriptors
        // need the more precise EROFS even in disk-write regression builds.
        let kind = if kernel {
            Kind::Unsupported
        } else {
            Kind::ReadOnly
        };
        Err(Error::new(kind, "read-only mount").context_str(path))
    }
}

pub(crate) fn open_user(path: &str, flags: OpenFlags) -> Result<FileHandle> {
    with_mounted(|m| {
        if flags.write || flags.create || flags.truncate {
            m.writable_mount(path, false)?;
        }
        m.table.open(path, flags)
    })
}

pub(crate) fn sync_file(handle: FileHandle) -> Result<()> {
    #[cfg(feature = "disk-write")]
    return with_mounted(|m| m.table.flush(handle.mount));
    #[cfg(not(feature = "disk-write"))]
    {
        let _ = handle;
        Ok(())
    }
}

pub(crate) fn size(handle: FileHandle) -> Result<u64> {
    with_mounted(|m| m.table.size(handle))
}

/// Select EOF and perform the write in the same critical section, even
/// for independent open descriptions appending to the same node.
pub(crate) fn write_at(
    handle: FileHandle,
    offset: u64,
    append: bool,
    bytes: &[u8],
) -> Result<(u64, usize)> {
    with_mounted(|m| {
        if handle.mount != m.tmp {
            return Err(Error::new(Kind::ReadOnly, "read-only mount"));
        }
        let start = if append {
            m.table.size(handle)?
        } else {
            offset
        };
        let n = m.table.write(handle, start, bytes)?;
        Ok((start + n as u64, n))
    })
}

pub(crate) fn user_mkdir(path: &str) -> Result<()> {
    with_mounted(|m| {
        m.writable_mount(path, false)?;
        m.table.mkdir(path)
    })
}

pub(crate) fn user_unlink(path: &str) -> Result<()> {
    with_mounted(|m| {
        m.writable_mount(path, false)?;
        m.table.unlink(path)
    })
}

pub(crate) fn read_at(handle: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
    with_mounted(|m| m.table.read(handle, offset, buf))
}

pub(crate) fn close_file(handle: FileHandle) -> Result<()> {
    with_mounted(|m| m.table.close(handle))
}

/// Read a whole file into `buf`; returns the number of bytes read (clamped
/// to `buf.len()`). Returns `Error::missing` when unmounted or absent.
pub fn read_file(path: &str, buf: &mut [u8]) -> Result<usize> {
    with_mounted(|m| read_into(m, path, buf))
}

fn read_into(m: &mut Mounted, path: &str, buf: &mut [u8]) -> Result<usize> {
    let handle = m.table.open(path, OpenFlags::READ_ONLY)?;
    let mut total = 0usize;
    let result = loop {
        if total == buf.len() {
            break Ok(total);
        }
        match m.table.read(handle, total as u64, &mut buf[total..]) {
            Ok(0) => break Ok(total),
            Ok(n) => total += n,
            Err(e) => break Err(e),
        }
    };
    let closed = m.table.close(handle);
    let total = result?;
    closed?;
    Ok(total)
}

pub(crate) enum BoundedFile {
    Directory,
    TooLarge,
    Bytes(Vec<u8>),
}

/// Keep the mount mutex from stat through close. No other runtime caller
/// can change the file or replace the mount between sizing and reading it.
pub(crate) fn read_bounded(path: &str, limit: u64) -> Result<BoundedFile> {
    with_mounted(|m| {
        let stat = m.table.stat(path)?;
        if stat.kind == crate::fs::vfs::FileKind::Directory {
            return Ok(BoundedFile::Directory);
        }
        if stat.size > limit {
            return Ok(BoundedFile::TooLarge);
        }
        let size = stat.size as usize;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| Error::exhausted("file buffer"))?;
        bytes.resize(size, 0);
        if read_into(m, path, &mut bytes)? != size {
            return Err(Error::corrupt("short file read"));
        }
        Ok(BoundedFile::Bytes(bytes))
    })
}

/// Create or truncate `path`, write `data` and flush the volume.
/// Production builds allow writes only on ramfs.
pub fn write_file(path: &str, data: &[u8]) -> Result<()> {
    with_mounted(|m| {
        let id = m.writable_mount(path, true)?;
        let handle = m.table.open(path, OpenFlags::CREATE_TRUNCATE)?;
        let mut total = 0usize;
        let result = loop {
            if total == data.len() {
                break Ok(());
            }
            match m.table.write(handle, total as u64, &data[total..]) {
                Ok(0) => break Err(Error::corrupt("fs: write made no progress")),
                Ok(n) => total += n,
                Err(e) => break Err(e),
            }
        };
        let closed = m.table.close(handle);
        result?;
        closed?;
        m.table.flush(id)
    })
}

/// Metadata of `path`. Compiled in every build; the future syscall layer is
/// the production consumer of the full VFS operation set.
#[allow(dead_code)] // consumed by the future syscall layer (stages 7–9) and selftest builds
pub fn stat(path: &str) -> Result<FileStat> {
    with_mounted(|m| m.table.stat(path))
}

/// List a directory, appending entries to `out`. Compiled in every build.
#[allow(dead_code)] // consumed by the future syscall layer (stages 7–9) and selftest builds
pub fn list_dir(path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
    with_mounted(|m| {
        let entries = m.table.readdir(path)?;
        let n = entries.len();
        out.extend(entries);
        Ok(n)
    })
}

/// Create a directory and flush the volume. Requires a writable mount.
#[allow(dead_code)] // consumed by the future syscall layer (stages 7–9) and selftest builds
pub fn mkdir(path: &str) -> Result<()> {
    with_mounted(|m| {
        let id = m.writable_mount(path, true)?;
        m.table.mkdir(path)?;
        m.table.flush(id)
    })
}

/// Remove a regular file and flush the volume. Requires a writable mount.
#[allow(dead_code)] // consumed by the future syscall layer (stages 7–9) and selftest builds
pub fn remove(path: &str) -> Result<()> {
    with_mounted(|m| {
        let id = m.writable_mount(path, true)?;
        m.table.unlink(path)?;
        m.table.flush(id)
    })
}
/// Exercise the runtime API against the mounted volume (selftest builds):
/// read the fixture `HELLO.TXT`, then write/stat/read/list/unlink a 700-byte
/// file through the same functions the demo uses.
#[cfg(feature = "selftest")]
pub fn selftest_api() -> Result<()> {
    write_file("/tmp/probe", b"ramfs")?;
    let mut data = [0; 5];
    assert_eq!(read_file("/tmp/./probe", &mut data)?, data.len());
    assert_eq!(&data, b"ramfs");
    remove("/tmp/probe")?;
    assert_eq!(stat("/tmp/probe").unwrap_err().kind(), Kind::Missing);
    crate::report!("fs.ramfs", "ok");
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
        // Only the SnakeOS fixture volume is exercised. On a real machine
        // `mount()` may have picked another FAT32 partition (e.g. the EFI
        // system partition); never fail the boot or write to it.
        let hello_ok = match read_file(HELLO_NAME, &mut hello) {
            Ok(n) => n == HELLO_CONTENT.len() && &hello[..n] == HELLO_CONTENT,
            Err(_) => false,
        };
        if !hello_ok {
            crate::report!("fs.api", "skipped");
            return Ok(());
        }
        if !WRITE_ENABLED {
            // Read-only build: the fixture was read back correctly; the
            // write half is skipped instead of touching the volume.
            crate::kprintln!(
                "[fs] runtime api read ok (HELLO.TXT); write checks skipped (read-only build)"
            );
            crate::report!("fs.api", "read-only");
            return Ok(());
        }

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
        // Fixture disks persist across boots. FAT32 unlink removes files only,
        // so a successful first run leaves this directory on the volume.
        match stat("/APIDIR") {
            Err(e) if e.kind() == Kind::Missing => mkdir("/APIDIR")?,
            Err(e) => return Err(e),
            Ok(st) if st.kind == FileKind::Directory => {}
            Ok(_) => return Err(Error::conflict("fs: /APIDIR is not a directory")),
        }
        let dir_ok = stat("/APIDIR")?.kind == FileKind::Directory
            && matches!(mkdir("/APIDIR"), Err(e) if e.kind() == Kind::Conflict);
        remove("/API.TXT")?;
        let gone = matches!(stat("/API.TXT"), Err(e) if e.kind() == Kind::Missing);

        let ok = hello_ok
            && st.kind == FileKind::File
            && st.size == 700
            && rn == 700
            && back == pattern
            && listed
            && dir_ok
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
