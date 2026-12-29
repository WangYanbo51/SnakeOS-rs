//! Virtual filesystem core (stage 6c).
//!
//! `Vfs` is the trait a filesystem backend (the in-memory mock in this
//! stage, FAT32 in 6d) implements: `lookup/open/read/write/close/readdir/
//! stat/mkdir/unlink`. Paths handed to a backend are absolute and normalized
//! relative to its mount root.
//!
//! `MountTable` owns the mounted filesystems, resolves a path to the
//! longest-prefix mount (so nested mount points like `/mnt/data` work),
//! normalizes paths (`//`, `.` and `..` collapsed, `..` clamped at `/`) and
//! stamps every `FileHandle` with the mount id so handles from one filesystem
//! can never reach another and go stale when their filesystem is unmounted.
//!
//! The self-test covers path normalization, the mount table (nested mounts,
//! longest-prefix resolution, duplicate mount rejection, unmount staling
//! handles), a mock filesystem implementing every `Vfs` operation, and the
//! partition -> slice -> block cache -> mock mount chain on synthetic MBR
//! and GPT disks.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::{Error, Result};

/// Kind of a directory entry / inode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
// VFS API type: constructed by filesystem backends for lookup/stat/readdir.
#[allow(dead_code)]
pub enum FileKind {
    Device(Device),
    File,
    Directory,
}

#[derive(Clone, Copy)]
pub struct Permissions {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

impl Permissions {
    pub(super) fn root(mode: u32) -> Self {
        Self {
            uid: 0,
            gid: 0,
            mode,
        }
    }
}

/// Metadata returned by `lookup` and `stat`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub struct FileStat {
    pub inode: u64,
    pub size: u64,
    pub kind: FileKind,
    pub readonly: bool,
}

/// One entry returned by `readdir`.
#[derive(Clone, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub struct DirEntry {
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
}

/// Access mode and creation flags for `open`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct OpenFlags {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub truncate: bool,
}

impl OpenFlags {
    pub const READ_ONLY: Self = Self {
        read: true,
        write: false,
        create: false,
        truncate: false,
    };
    #[cfg(feature = "selftest")]
    pub const WRITE_ONLY: Self = Self {
        read: false,
        write: true,
        create: false,
        truncate: false,
    };
    #[cfg(feature = "selftest")]
    pub const READ_WRITE: Self = Self {
        read: true,
        write: true,
        create: false,
        truncate: false,
    };
    #[cfg(feature = "selftest")]
    pub const CREATE: Self = Self {
        read: true,
        write: true,
        create: true,
        truncate: false,
    };
    #[cfg(feature = "selftest")]
    pub const WRITE_TRUNCATE: Self = Self {
        read: true,
        write: true,
        create: false,
        truncate: true,
    };
    #[cfg(feature = "selftest")]
    pub const CREATE_TRUNCATE: Self = Self {
        read: true,
        write: true,
        create: true,
        truncate: true,
    };
}

/// Opaque open-file handle. `mount` is stamped by `MountTable`; `id` is the
/// backend handle and is invalid after `close`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileHandle {
    pub mount: u32,
    pub id: u64,
}

/// Filesystem backend interface.
pub trait Vfs: Send {
    fn permissions(&mut self, _path: &str) -> Option<&mut Permissions> {
        None
    }
    fn handle_mode(&self, _handle: FileHandle) -> Option<u32> {
        None
    }
    fn fs_type(&self) -> &'static str;
    /// Resolve `path` and return its metadata (fails with `Missing` if absent).
    #[allow(dead_code)]
    fn lookup(&mut self, path: &str) -> Result<FileStat>;
    /// Open an existing file or create one (`flags.create`).
    fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle>;
    /// Read up to `buf.len()` bytes at `offset`; returns bytes read (0 at EOF).
    fn read(&mut self, handle: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize>;
    /// Write `buf` at `offset`; returns bytes written.
    fn write(&mut self, handle: FileHandle, offset: u64, buf: &[u8]) -> Result<usize>;
    fn size(&mut self, _handle: FileHandle) -> Result<u64> {
        Err(Error::unsupported("vfs: not seekable"))
    }
    /// Release a handle; using it afterwards must fail.
    fn close(&mut self, handle: FileHandle) -> Result<()>;
    /// List a directory into `out`; returns the number of entries appended.
    #[allow(dead_code)]
    fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize>;
    /// Metadata of `path`.
    #[allow(dead_code)]
    fn stat(&mut self, path: &str) -> Result<FileStat>;
    /// Create a directory.
    #[allow(dead_code)]
    fn mkdir(&mut self, path: &str) -> Result<()>;
    /// Remove a regular file (directories are rejected).
    #[allow(dead_code)]
    fn unlink(&mut self, path: &str) -> Result<()>;
    fn link(&mut self, _old: &str, _new: &str) -> Result<()> {
        Err(Error::invalid("link unsupported"))
    }
    fn rename(&mut self, _old: &str, _new: &str) -> Result<()> {
        Err(Error::invalid("rename unsupported"))
    }
    fn try_lock(&mut self, _h: FileHandle, _mode: u32) -> Result<bool> {
        Err(Error::invalid("flock unsupported"))
    }
    /// Write back cached modifications to the medium. In-memory backends keep
    /// the default no-op.
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
    /// Number of free clusters when the backend tracks them (FAT32); `None`
    /// for backends without cluster accounting.
    fn free_clusters(&self) -> Option<u32> {
        None
    }
}

/// Normalize an absolute path: collapse repeated slashes, drop `.`, resolve
/// `..` (clamped at the root) and reject relative/empty/NUL/oversized paths.
/// The result always starts with `/`; the root is `"/"`. The pure algorithm
/// lives in `snake_logic::path` (host-tested).
pub fn normalize_path(path: &str) -> Result<String> {
    snake_logic::path::normalize(path).map_err(|e| match e {
        snake_logic::path::PathError::NoMemory => Error::exhausted(e.describe()),
        _ => Error::invalid(e.describe()),
    })
}

/// Split a normalized, non-root path into `(parent, name)`.
fn split_parent(path: &str) -> Result<(&str, &str)> {
    snake_logic::path::split_parent(path).map_err(|e| Error::invalid(e.describe()))
}

struct Mount {
    id: u32,
    point: String,
    fs: Box<dyn Vfs>,
}

/// Attach the requested path to a VFS error (kept separate so `map_err`
/// closures stay one-liners).
fn with_path(e: Error, path: &str) -> Error {
    e.context(core::format_args!("path {}", path))
}

/// Mount table: maps absolute paths onto mounted filesystems. The runtime
/// filesystem layer mounts its FAT32 volume here, and the self-test exercises
/// nested mounts on top of the in-memory mock backend.
pub struct MountTable {
    mounts: Vec<Mount>,
    live: Option<(u32, Vec<DirEntry>)>,
    next_id: u32,
}

impl MountTable {
    pub fn new() -> Self {
        Self {
            mounts: Vec::new(),
            live: None,
            next_id: 1,
        }
    }

    /// Pin the entire top-level system tree to the boot image. The same mount
    /// backs /live and its aliases, so statx and write policy see one identity.
    pub(super) fn mount_system(
        &mut self,
        mut live: InitRamFs,
        root: Option<RamFs>,
    ) -> Result<Option<u32>> {
        let Some(root) = root else {
            self.mount("/", Box::new(live))?;
            return Ok(None);
        };
        let mut entries = Vec::new();
        // A missing system entry must never allow a disk file to become PID 1.
        if !["/init", "/BIN/SH.ELF"]
            .iter()
            .all(|p| live.stat(p).is_ok_and(|s| s.kind == FileKind::File))
            || live.readdir("/", &mut entries).is_err()
        {
            crate::report!(Warn; "fs.root_fallback", "live");
            self.mount("/", Box::new(live))?;
            return Ok(None);
        }
        let id = self.mount("/live", Box::new(live))?;
        self.live = Some((id, entries));
        self.mount("/", Box::new(root)).map(Some)
    }

    /// Mount `fs` at `mountpoint` (normalized); returns the mount id.
    /// Duplicate mount points are rejected with `Conflict`.
    pub fn mount(&mut self, mountpoint: &str, fs: Box<dyn Vfs>) -> Result<u32> {
        let point = normalize_path(mountpoint)?;
        if self.mounts.iter().any(|m| m.point == point) {
            return Err(Error::conflict("vfs: mount point already in use"));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.mounts.push(Mount { id, point, fs });
        Ok(id)
    }

    /// Remove the filesystem mounted at `mountpoint`; open handles from it
    /// become stale.
    #[cfg(feature = "selftest")]
    pub fn unmount(&mut self, mountpoint: &str) -> Result<()> {
        let point = normalize_path(mountpoint)?;
        let pos = self
            .mounts
            .iter()
            .position(|m| m.point == point)
            .ok_or(Error::missing("vfs: mount point not found"))?;
        self.mounts.remove(pos);
        Ok(())
    }

    #[cfg(feature = "selftest")]
    pub fn mount_count(&self) -> usize {
        self.mounts.len()
    }

    /// Resolve an absolute path to `(mount index, path relative to the mount
    /// root)`. Longest mount point wins, compared on component boundaries.
    fn resolve(&self, path: &str) -> Result<(usize, String)> {
        let norm = normalize_path(path)?;
        let mut best: Option<(usize, usize)> = None;
        for (i, m) in self.mounts.iter().enumerate() {
            let point = m.point.as_str();
            let matches = snake_logic::path::is_under_mount(&norm, point);
            if matches && best.is_none_or(|(_, len)| point.len() > len) {
                best = Some((i, point.len()));
            }
        }
        let (idx, len) = best.ok_or(Error::missing("vfs: no filesystem mounted for path"))?;
        if len == 1 && norm != "/" {
            if let Some((id, entries)) = &self.live {
                let first = norm[1..].split('/').next().unwrap();
                if entries.iter().any(|e| e.name == first) {
                    return Ok((self.mount_index_by_id(*id)?, norm));
                }
            }
        }
        let point = self.mounts[idx].point.as_str();
        let mut rel = norm;
        if point != "/" {
            if rel.len() == len {
                rel.truncate(1);
            } else {
                rel.drain(..len);
            }
        }
        Ok((idx, rel))
    }

    pub(super) fn permissions(&mut self, id: u32, relative: &str) -> Option<&mut Permissions> {
        let i = self.mount_index_by_id(id).ok()?;
        self.mounts[i].fs.permissions(relative)
    }

    pub(super) fn handle_mode(&self, h: FileHandle) -> Option<u32> {
        self.mounts[self.mount_index_by_id(h.mount).ok()?]
            .fs
            .handle_mode(h)
    }

    pub(super) fn mount_id(&self, path: &str) -> Result<u32> {
        let (i, _) = self.resolve(path)?;
        Ok(self.mounts[i].id)
    }

    pub(super) fn size(&mut self, handle: FileHandle) -> Result<u64> {
        let i = self.mount_index_by_id(handle.mount)?;
        self.mounts[i].fs.size(handle)
    }

    fn mount_index_by_id(&self, id: u32) -> Result<usize> {
        self.mounts
            .iter()
            .position(|m| m.id == id)
            .ok_or(Error::invalid("vfs: stale file handle"))
    }

    #[allow(dead_code)]
    pub fn lookup(&mut self, path: &str) -> Result<FileStat> {
        let (i, rel) = self.resolve(path).map_err(|e| with_path(e, path))?;
        self.mounts[i]
            .fs
            .lookup(&rel)
            .map_err(|e| with_path(e, path))
    }

    pub fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle> {
        let (i, rel) = self.resolve(path).map_err(|e| with_path(e, path))?;
        let mut handle = self.mounts[i]
            .fs
            .open(&rel, flags)
            .map_err(|e| with_path(e, path))?;
        handle.mount = self.mounts[i].id;
        Ok(handle)
    }

    pub fn read(&mut self, handle: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let i = self.mount_index_by_id(handle.mount)?;
        self.mounts[i]
            .fs
            .read(handle, offset, buf)
            .map_err(|e| e.context(core::format_args!("handle {} offset {}", handle.id, offset)))
    }

    pub fn write(&mut self, handle: FileHandle, offset: u64, buf: &[u8]) -> Result<usize> {
        let i = self.mount_index_by_id(handle.mount)?;
        self.mounts[i]
            .fs
            .write(handle, offset, buf)
            .map_err(|e| e.context(core::format_args!("handle {} offset {}", handle.id, offset)))
    }

    pub fn close(&mut self, handle: FileHandle) -> Result<()> {
        let i = self.mount_index_by_id(handle.mount)?;
        self.mounts[i]
            .fs
            .close(handle)
            .map_err(|e| e.context(core::format_args!("handle {}", handle.id)))
    }

    #[allow(dead_code)]
    pub fn readdir(&mut self, path: &str) -> Result<Vec<DirEntry>> {
        let (i, rel) = self.resolve(path).map_err(|e| with_path(e, path))?;
        let mut out = Vec::new();
        self.mounts[i]
            .fs
            .readdir(&rel, &mut out)
            .map_err(|e| with_path(e, path))?;
        // A mount may have no backing entry in its parent filesystem.
        let parent = normalize_path(path)?;
        if parent == "/" {
            if let Some((id, entries)) = &self.live {
                out.retain(|e| !entries.iter().any(|sys| sys.name == e.name));
                let live = self.mount_index_by_id(*id)?;
                let mut system = Vec::new();
                self.mounts[live].fs.readdir("/", &mut system)?;
                out.try_reserve(system.len())
                    .map_err(|_| Error::exhausted("system listing"))?;
                out.append(&mut system);
            }
        }
        for mount in &self.mounts {
            if mount.point == "/" {
                continue;
            }
            let (dir, name) = split_parent(&mount.point)?;
            if dir != parent {
                continue;
            }
            if let Some(entry) = out.iter_mut().find(|e| e.name == name) {
                entry.kind = FileKind::Directory;
                entry.size = 0;
            } else {
                let mut label = String::new();
                label
                    .try_reserve(name.len())
                    .map_err(|_| Error::exhausted("mount name"))?;
                label.push_str(name);
                out.try_reserve(1)
                    .map_err(|_| Error::exhausted("mount listing"))?;
                out.push(DirEntry {
                    name: label,
                    kind: FileKind::Directory,
                    size: 0,
                });
            }
        }
        Ok(out)
    }

    #[allow(dead_code)]
    pub fn stat(&mut self, path: &str) -> Result<FileStat> {
        self.stat_with_mount(path).map(|(_, info)| info)
    }

    pub(super) fn stat_with_mount(&mut self, path: &str) -> Result<(u32, FileStat)> {
        let (i, rel) = self.resolve(path).map_err(|e| with_path(e, path))?;
        let mount = &mut self.mounts[i];
        let info = mount.fs.stat(&rel).map_err(|e| with_path(e, path))?;
        Ok((mount.id, info))
    }

    #[allow(dead_code)]
    pub fn mkdir(&mut self, path: &str) -> Result<()> {
        let (i, rel) = self.resolve(path).map_err(|e| with_path(e, path))?;
        self.mounts[i]
            .fs
            .mkdir(&rel)
            .map_err(|e| with_path(e, path))
    }

    #[allow(dead_code)]
    pub(super) fn change_name(&mut self, old: &str, new: &str, rename: bool) -> Result<()> {
        let (i, from) = self.resolve(old)?;
        let (j, to) = self.resolve(new)?;
        if i != j {
            return Err(Error::invalid("cross mount"));
        }
        let fs = &mut self.mounts[i].fs;
        if rename {
            fs.rename(&from, &to)
        } else {
            fs.link(&from, &to)
        }
    }

    pub(super) fn try_lock(&mut self, h: FileHandle, mode: u32) -> Result<bool> {
        let i = self.mount_index_by_id(h.mount)?;
        self.mounts[i].fs.try_lock(h, mode)
    }

    pub fn unlink(&mut self, path: &str) -> Result<()> {
        let (i, rel) = self.resolve(path).map_err(|e| with_path(e, path))?;
        self.mounts[i]
            .fs
            .unlink(&rel)
            .map_err(|e| with_path(e, path))
    }

    /// Flush the filesystem mounted with `id` (writes back dirty blocks).
    pub fn flush(&mut self, id: u32) -> Result<()> {
        let i = self.mount_index_by_id(id)?;
        self.mounts[i].fs.flush()
    }

    /// Free clusters of the filesystem mounted with `id`, when tracked.
    pub fn free_clusters(&self, id: u32) -> Option<u32> {
        let i = self.mounts.iter().position(|m| m.id == id)?;
        self.mounts[i].fs.free_clusters()
    }
}

mod devfs;
pub(crate) mod info;
pub(super) use devfs::DevFs;
pub use devfs::Device;
mod initramfs;
pub(super) use initramfs::InitRamFs;
mod ramfs;
#[cfg(feature = "selftest")]
mod selftest;
pub(super) use ramfs::RamFs;
#[cfg(feature = "selftest")]
pub use selftest::selftest;
