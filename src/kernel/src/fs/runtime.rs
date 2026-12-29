//! Shared VFS namespace. A volatile /tmp exists with or without a FAT32
//! root. Optional FAT saves and the dedicated source volume have separate
//! write gates. Production defaults to volatile writes only.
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
mod access;
use super::vfs::{FileKind, Permissions};
pub(crate) use access::{update, Update};

/// Whether this build may write FAT32.
///
/// The source disk uses its own independent gate.
/// The `selftest` feature alone never changes this policy.
pub const WRITE_ENABLED: bool = cfg!(feature = "disk-write");

/// Whether the kernel may write to FAT32.
pub fn writable() -> bool {
    WRITE_ENABLED
}

/// Human-readable write policy for logs / reports.
pub fn mode_name() -> &'static str {
    if writable() {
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
    /// Live or persistent system root with optional data mounts.
    table: MountTable,
    tmp: u32,
    source: Option<u32>,
    persistent: Option<u32>,
    fat_point: &'static str,
    root_name: &'static str,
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

fn find_and_mount(mounts: &mut MountTable, mount_point: &str) -> Result<Option<Disk>> {
    // Keep the first volume as the existing saves/diagnostics backend.
    // Disk-ELF tests still select just one FAT root.
    let points: &[&str] = if mount_point == "/" {
        &["/"]
    } else {
        &["/mnt", "/mnt2", "/mnt3", "/mnt4"]
    };
    let mut count = 0;
    let mut first = None;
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
                Err(e) if count != 0 || matches!(e.kind(), Kind::Unsupported | Kind::Corrupt) => {
                    continue
                }
                Err(e) => return Err(e),
            };
            let label = VolumeLabel::from_str(&fs.label());
            let cluster_bytes = fs.cluster_bytes();
            let clusters = fs.cluster_count();
            // Make sure the volume is coherent before exposing it. A read-only
            // build never issues a flush: nothing was dirtied by mounting.
            if count == 0 && WRITE_ENABLED {
                fs.flush()?;
            }
            let mount_id = mounts.mount(points[count], Box::new(fs))?;
            count += 1;
            if first.is_none() {
                first = Some(Disk {
                    mount_id,
                    device: name,
                    device_id: id,
                    label,
                    cluster_bytes,
                    clusters,
                });
            }
            if count == points.len() {
                break;
            }
        }
        if count == points.len() {
            break;
        }
    }
    crate::report!("fs.fat_count", "{}", count);
    Ok(first)
}

fn report_mount(info: Option<FsInfo>) {
    crate::report!("fs.runtime.mode", "{}", mode_name());
    match info {
        Some(i) => {
            crate::kprintln!(
                "[fs] {} cluster={} free={:?}",
                i.device_id,
                i.cluster_bytes,
                i.free_clusters
            );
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

/// Namespace layout inputs chosen by the boot orchestrator.
pub struct MountRequest {
    pub(crate) system: super::vfs::info::System,
    /// Raw initramfs bytes when a range-checked `EFI_LOADER_DATA` archive is
    /// available; `None` when absent or out of range.
    pub initrd: Option<&'static [u8]>,
    /// Set when the boot config claimed an initrd whose physical range failed
    /// checks (reported as `initrd.state=corrupt` even with `initrd=None`).
    pub corrupt_hint: bool,
    /// Keep FAT32 at `/` (explicit `POST_ACTION_USER_ELF`/`USER_INIT` tests)
    /// and attach a valid initramfs at `/initrd` instead of `/`.
    pub fat_root: bool,
}

/// Mount the namespace once: `/tmp` ramfs, `/dev` devfs, and either the
/// read-only initramfs root (with FAT32 at `/mnt`) or a FAT32/empty root
/// depending on `req`. Returns `true` when a FAT32 volume is mounted.
pub fn mount(req: MountRequest) -> Result<bool> {
    if MOUNT.lock().is_none() {
        let mut table = MountTable::new();
        let tmp = table.mount("/tmp", Box::new(super::vfs::RamFs::default()))?;
        table.mount("/dev", Box::new(super::vfs::DevFs))?;
        let initramfs = match req.initrd {
            Some(bytes) => super::vfs::InitRamFs::new(bytes).ok(),
            None => None,
        };
        let initrd_state = if initramfs.is_some() {
            "ok"
        } else if req.corrupt_hint || req.initrd.is_some() {
            // Either the physical range was rejected (`corrupt_hint`) or bytes
            // were delivered but failed newc parsing.
            "corrupt"
        } else {
            "missing"
        };

        let mut persistent = None;
        let (fat_point, disk_res) = if req.fat_root {
            if let Some(fs) = initramfs {
                table.mount("/initrd", Box::new(fs))?;
            }
            ("/", find_and_mount(&mut table, "/"))
        } else if let Some(fs) = initramfs {
            persistent = table.mount_system(fs, super::vfs::RamFs::persistent_root())?;
            ("/mnt", find_and_mount(&mut table, "/mnt"))
        } else {
            ("/", find_and_mount(&mut table, "/"))
        };
        let (disk, error) = match disk_res {
            Ok(volume) => (volume, None),
            Err(e) => (None, Some(e)),
        };
        let root_name = if persistent.is_some() {
            "persistent"
        } else if fat_point == "/mnt" {
            "initramfs"
        } else if disk.is_some() {
            "fat32"
        } else {
            // Keep `/` valid as a directory even with neither initrd nor FAT32.
            table.mount("/", Box::new(super::vfs::RamFs::default()))?;
            "empty"
        };
        let source = if let Some(fs) = super::vfs::RamFs::source_disk() {
            crate::report!("fs.source", "mounted");
            Some(table.mount("/src", Box::new(fs))?)
        } else {
            None
        };
        table.mount_info(req.system, |id, kind| {
            if Some(id) == persistent {
                ("rootfs", "rw")
            } else if Some(id) == source {
                (
                    "sourcefs",
                    if cfg!(feature = "source-write") {
                        "rw"
                    } else {
                        "ro"
                    },
                )
            } else if id == tmp {
                (kind, "rw")
            } else if kind == "devfs" {
                (kind, "devices")
            } else if WRITE_ENABLED
                && fat_point == "/mnt"
                && disk.as_ref().is_some_and(|d| d.mount_id == id)
            {
                (kind, "rw:SAVES")
            } else {
                (kind, "ro")
            }
        })?;
        *MOUNT.lock() = Some(Mounted {
            source,
            persistent,
            table,
            tmp,
            fat_point,
            root_name,
            disk,
        });
        crate::report!("initrd.state", "{}", initrd_state);
        crate::report!("fs.root", "{}", root_name);
        if let Some(e) = error {
            return Err(e);
        }
    }
    let disk = info();
    report_mount(disk);
    Ok(disk.is_some())
}

/// Mount point of the FAT32 volume (or preferred FAT32 path prefix), `"/"` or
/// `"/mnt"` once mounted. Used by filesystem self-tests.
#[cfg(feature = "selftest")]
fn fat_mount_point() -> &'static str {
    MOUNT.lock().as_ref().map(|m| m.fat_point).unwrap_or("/")
}

/// Prefix a FAT32-root-relative path with `fat_mount_point()`.
#[cfg(feature = "selftest")]
fn fat_path(path: &str) -> alloc::string::String {
    let point = fat_mount_point();
    if point == "/" {
        alloc::string::String::from(path)
    } else {
        alloc::format!("{point}{path}")
    }
}

/// True when /init is pinned to the verified read-only boot archive.
pub fn has_live_init() -> bool {
    MOUNT
        .lock()
        .as_ref()
        .is_some_and(|m| matches!(m.root_name, "initramfs" | "persistent"))
}

/// Whether a FAT32 volume is currently mounted.
#[cfg(feature = "selftest")]
fn is_mounted() -> bool {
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
    fn writable_tree(&self, id: u32) -> bool {
        id == self.tmp
            || self.persistent == Some(id)
            || (cfg!(feature = "source-write") && self.source == Some(id))
    }

    // Check the resolved mount, never the raw pathname prefix.
    fn writable_mount(&self, path: &str, kernel: bool) -> Result<u32> {
        self.require_write(self.table.mount_id(path)?, path, kernel)
    }

    fn require_write(&self, id: u32, path: &str, kernel: bool) -> Result<u32> {
        if self.writable_tree(id) {
            return Ok(id);
        }
        if WRITE_ENABLED && self.disk.as_ref().is_some_and(|d| d.mount_id == id) {
            if kernel {
                return Ok(id);
            }
            // Only the separate FAT data mount may hold user saves. Never
            // grant writes to a disk-ELF root, even with disk-write enabled.
            if self.fat_point == "/mnt" {
                let canonical = super::vfs::normalize_path(path)?;
                if snake_logic::path::is_under_mount(&canonical, "/mnt/SAVES") {
                    return Ok(id);
                }
            }
        }
        let kind = if kernel {
            Kind::Unsupported
        } else {
            Kind::ReadOnly
        };
        Err(Error::new(kind, "read-only mount").context_str(path))
    }
}

#[cfg(feature = "selftest")]
fn open_user(path: &str, flags: OpenFlags) -> Result<FileHandle> {
    open_checked(0, path, flags, false)
}

pub(crate) fn open_checked(
    uid: u32,
    path: &str,
    flags: OpenFlags,
    exclusive: bool,
) -> Result<FileHandle> {
    with_mounted(|m| {
        let created = m.check_open(uid, path, flags)?;
        if flags.write || flags.create || flags.truncate {
            m.writable_mount(path, false)?;
        }
        // Existence check and creation share the mount lock.
        if exclusive {
            match m.table.stat(path) {
                Ok(_) => return Err(Error::conflict("file exists")),
                Err(e) if e.kind() == Kind::Missing => (),
                Err(e) => return Err(e),
            }
        }
        let fd = m.table.open(path, flags)?;
        if created {
            m.created(uid, path);
        }
        Ok(fd)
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
        // The open description carries the write permission checked at open.
        if !m.writable_tree(handle.mount)
            && !(WRITE_ENABLED
                && m.fat_point == "/mnt"
                && m.disk.as_ref().is_some_and(|d| d.mount_id == handle.mount))
        {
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

pub(crate) fn user_mkdir(uid: u32, path: &str) -> Result<()> {
    with_mounted(|m| {
        m.parent_write(uid, path)?;
        let id = m.writable_mount(path, false)?;
        m.table.mkdir(path)?;
        m.created(uid, path);
        if id != m.tmp {
            m.table.flush(id)?;
        }
        Ok(())
    })
}

pub(crate) fn change_name(uid: u32, old: &str, new: &str, rename: bool) -> Result<()> {
    with_mounted(|m| {
        m.parent_write(uid, new)?;
        if rename {
            m.parent_write(uid, old)?;
        } else if uid != 0 {
            m.search(uid, old)?;
            if m.attrs(old).is_none_or(|p| p.uid != uid) {
                return Err(Error::new(Kind::Denied, "link owner"));
            }
        }
        m.writable_mount(old, false)?;
        m.writable_mount(new, false)?;
        m.table.change_name(old, new, rename)
    })
}

pub(crate) fn try_lock(h: FileHandle, mode: u32) -> Result<bool> {
    with_mounted(|m| m.table.try_lock(h, mode))
}

pub(crate) fn user_unlink(uid: u32, path: &str) -> Result<()> {
    with_mounted(|m| {
        m.parent_write(uid, path)?;
        let id = m.writable_mount(path, false)?;
        m.table.unlink(path)?;
        if id != m.tmp {
            m.table.flush(id)?;
        }
        Ok(())
    })
}

/// Copy one consistent range without consuming the open description's offset.
pub(crate) fn snapshot(h: FileHandle, offset: u64, len: usize) -> Result<Vec<u8>> {
    with_mounted(|m| {
        let size = m.table.size(h)?;
        if offset.checked_add(len as u64).is_none_or(|end| end > size) {
            return Err(Error::invalid("mapping past EOF"));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| Error::exhausted("file snapshot"))?;
        bytes.resize(len, 0);
        let mut done = 0;
        while done < len {
            let n = m.table.read(h, offset + done as u64, &mut bytes[done..])?;
            if n == 0 {
                return Err(Error::corrupt("short file mapping"));
            }
            done += n;
        }
        Ok(bytes)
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
#[cfg(feature = "selftest")]
fn read_file(path: &str, buf: &mut [u8]) -> Result<usize> {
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
    load_bytes(path, limit, None)
}

pub(crate) fn load_bytes(path: &str, limit: u64, execute_as: Option<u32>) -> Result<BoundedFile> {
    with_mounted(|m| {
        if let Some(uid) = execute_as {
            m.search(uid, path)?;
        }
        let stat = m.table.stat(path)?;
        if stat.kind == crate::fs::vfs::FileKind::Directory {
            return Ok(BoundedFile::Directory);
        }
        if let Some(uid) = execute_as {
            m.execute(uid, path)?;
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
#[cfg(feature = "selftest")]
fn write_file(path: &str, data: &[u8]) -> Result<()> {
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

pub(crate) fn user_stat(uid: u32, path: &str, enter: bool) -> Result<FileStat> {
    with_mounted(|m| {
        m.search(uid, path)?;
        let info = m.table.stat(path)?;
        if enter && info.kind == FileKind::Directory {
            m.directory(uid, path, 1)?;
        }
        Ok(info)
    })
}

// The legacy Stat ABI keeps kind-derived defaults on fixed-mode mounts.
pub(crate) fn handle_info(h: FileHandle) -> Result<(u64, Option<u32>)> {
    with_mounted(|m| {
        let mode = if h.mount == m.tmp {
            m.table.handle_mode(h)
        } else {
            None
        };
        Ok((m.table.size(h)?, mode))
    })
}

pub(crate) fn path_info(uid: u32, path: &str) -> Result<(FileStat, Option<u32>)> {
    with_mounted(|m| {
        m.search(uid, path)?;
        Ok((m.table.stat(path)?, m.attrs(path).map(|p| p.mode)))
    })
}

/// Resolve identity and effective read-only state under one namespace lock.
pub(crate) fn statx(uid: u32, path: &str) -> Result<(u32, FileStat, Permissions)> {
    with_mounted(|m| {
        m.search(uid, path)?;
        let (id, mut info) = m.table.stat_with_mount(path)?;
        if !info.readonly && !matches!(info.kind, crate::fs::vfs::FileKind::Device(_)) {
            match m.require_write(id, path, false) {
                Err(e) if e.kind() == Kind::ReadOnly => info.readonly = true,
                Err(e) => return Err(e),
                Ok(_) => {}
            }
        }
        Ok((id, info, m.access_info(path, info)))
    })
}

/// Return an owned listing so the mount lock is released before user copy.
pub(crate) fn list_dir(uid: u32, path: &str) -> Result<Vec<DirEntry>> {
    with_mounted(|m| {
        m.directory(uid, path, 5)?;
        m.table.readdir(path)
    })
}

/// Create a directory and flush the volume. Requires a writable mount.
#[allow(dead_code)] // consumed by the future syscall layer (stages 7–9) and selftest builds
#[cfg(feature = "selftest")]
fn mkdir(path: &str) -> Result<()> {
    with_mounted(|m| {
        let id = m.writable_mount(path, true)?;
        m.table.mkdir(path)?;
        m.table.flush(id)
    })
}

/// Remove a regular file and flush the volume. Requires a writable mount.
#[allow(dead_code)] // consumed by the future syscall layer (stages 7–9) and selftest builds
#[cfg(feature = "selftest")]
fn remove(path: &str) -> Result<()> {
    with_mounted(|m| {
        let id = m.writable_mount(path, true)?;
        m.table.unlink(path)?;
        m.table.flush(id)
    })
}
/// Exercise the runtime API against the mounted volume (selftest builds):
/// read the fixture `HELLO.TXT`, then write/stat/read/list/unlink a 700-byte
/// file through the kernel path API.
#[cfg(feature = "selftest")]
pub fn selftest_api() -> Result<()> {
    write_file("/tmp/probe", b"ramfs")?;
    let mut data = [0; 5];
    assert_eq!(read_file("/tmp/./probe", &mut data)?, data.len());
    assert_eq!(&data, b"ramfs");
    remove("/tmp/probe")?;
    assert_eq!(stat("/tmp/probe").unwrap_err().kind(), Kind::Missing);
    crate::report!("fs.ramfs", "ok");
    if WRITE_ENABLED && fat_mount_point() == "/mnt" && is_mounted() {
        for path in ["/mnt/SAVES/../ESC.TXT", "/mnt/SAVES2/X", "/mnt/HELLO.TXT"] {
            assert!(
                matches!(open_user(path,OpenFlags::CREATE_TRUNCATE),Err(e) if e.kind()==Kind::ReadOnly)
            );
        }
    }
    selftest_initramfs()?;
    api_impl::run()
}

#[cfg(feature = "selftest")]
fn selftest_initramfs() -> Result<()> {
    use crate::fs::vfs::FileKind;
    let root_name = MOUNT.lock().as_ref().map_or("", |m| m.root_name);
    let base: Option<&str> = match root_name {
        "initramfs" | "persistent" => Some(""),
        "fat32" | "empty" => {
            // Explicit disk-ELF test mode attaches a valid initramfs at /initrd.
            let candidate = "/initrd/HELLO.TXT";
            if stat(candidate).is_ok() {
                Some("/initrd")
            } else {
                None
            }
        }
        _ => None,
    };
    let Some(prefix) = base else {
        crate::report!("fs.initramfs", "absent");
        return Ok(());
    };
    let hello_path = alloc::format!("{prefix}/HELLO.TXT");
    let mut buf = [0u8; 64];
    let n = read_file(&hello_path, &mut buf)?;
    assert_eq!(&buf[..n], snake_logic::initramfs::INITRD_HELLO);
    let st = stat(&hello_path)?;
    assert!(st.readonly && st.kind == FileKind::File && st.size == n as u64);
    let root_path = if prefix.is_empty() { "/" } else { prefix };
    assert_eq!(stat(root_path).unwrap().kind, FileKind::Directory);
    assert!(matches!(
        open_user(&hello_path, OpenFlags::WRITE_ONLY),
        Err(e) if e.kind() == Kind::ReadOnly
    ));
    let new_path = alloc::format!("{prefix}/NEW.TXT");
    assert!(matches!(
        open_user(&new_path, OpenFlags::CREATE_TRUNCATE),
        Err(e) if e.kind() == Kind::ReadOnly
    ));
    let mkdir_path = alloc::format!("{prefix}/NEWDIR");
    assert!(matches!(user_mkdir(0, &mkdir_path), Err(e) if e.kind() == Kind::ReadOnly));
    assert!(matches!(user_unlink(0, &hello_path), Err(e) if e.kind() == Kind::ReadOnly));
    let dir_path = alloc::format!("{prefix}/BIN");
    if let Ok(dir_entries) = list_dir(0, &dir_path) {
        let shell = alloc::format!("{dir_path}/SH.ELF");
        assert_eq!(
            dir_entries.iter().any(|e| e.name == "SH.ELF"),
            stat(&shell).is_ok()
        );
        assert!(dir_entries.iter().any(|e| e.name == "MYAPP.ELF"));
    }
    let handle = open_user(&hello_path, OpenFlags::READ_ONLY)?;
    assert_eq!(size(handle)?, st.size);
    let other = open_user(&hello_path, OpenFlags::READ_ONLY)?;
    close_file(handle)?;
    let reopened = open_user(&hello_path, OpenFlags::READ_ONLY)?;
    assert!(size(handle).is_err());
    assert!(read_at(handle, 0, &mut buf).is_err());
    assert!(close_file(handle).is_err());
    assert_eq!(size(other)?, st.size);
    assert_eq!(size(reopened)?, st.size);
    close_file(other)?;
    close_file(reopened)?;
    if stat(&dir_path).is_ok() {
        assert!(matches!(
            open_user(&dir_path, OpenFlags::READ_ONLY),
            Err(e) if e.kind() == Kind::IsDirectory
        ));
    }
    crate::report!("fs.initramfs", "ok");
    Ok(())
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
        let hello_path = fat_path(HELLO_NAME);
        let hello_ok = match read_file(&hello_path, &mut hello) {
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
        let api_path = fat_path("/API.TXT");
        let dir_path = fat_path("/APIDIR");
        write_file(&api_path, &pattern)?;
        let st = stat(&api_path)?;
        let mut back = alloc::vec![0u8; 700];
        let rn = read_file(&api_path, &mut back)?;
        let root = list_dir(0, fat_mount_point())?;
        let listed = root
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case("API.TXT") && e.kind == FileKind::File);
        // Fixture disks persist across boots. FAT32 unlink removes files only,
        // so a successful first run leaves this directory on the volume.
        match stat(&dir_path) {
            Err(e) if e.kind() == Kind::Missing => mkdir(&dir_path)?,
            Err(e) => return Err(e),
            Ok(st) if st.kind == FileKind::Directory => {}
            Ok(_) => return Err(Error::conflict("fs: APIDIR is not a directory")),
        }
        let dir_ok = stat(&dir_path)?.kind == FileKind::Directory
            && matches!(mkdir(&dir_path), Err(e) if e.kind() == Kind::Conflict);
        remove(&api_path)?;
        let gone = matches!(stat(&api_path), Err(e) if e.kind() == Kind::Missing);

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
