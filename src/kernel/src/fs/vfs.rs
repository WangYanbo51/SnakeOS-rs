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

#[cfg(feature = "selftest")]
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::{Error, Result};

/// Kind of a directory entry / inode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileKind {
    File,
    Directory,
}

/// Metadata returned by `lookup` and `stat`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileStat {
    pub size: u64,
    pub kind: FileKind,
    pub readonly: bool,
}

/// One entry returned by `readdir`.
#[derive(Clone, PartialEq, Eq, Debug)]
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
    #[allow(dead_code)]
    pub const WRITE_ONLY: Self = Self {
        read: false,
        write: true,
        create: false,
        truncate: false,
    };
    #[allow(dead_code)]
    pub const READ_WRITE: Self = Self {
        read: true,
        write: true,
        create: false,
        truncate: false,
    };
    #[allow(dead_code)]
    pub const CREATE: Self = Self {
        read: true,
        write: true,
        create: true,
        truncate: false,
    };
    #[allow(dead_code)]
    pub const WRITE_TRUNCATE: Self = Self {
        read: true,
        write: true,
        create: false,
        truncate: true,
    };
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
pub trait Vfs {
    /// Resolve `path` and return its metadata (fails with `Missing` if absent).
    fn lookup(&mut self, path: &str) -> Result<FileStat>;
    /// Open an existing file or create one (`flags.create`).
    fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle>;
    /// Read up to `buf.len()` bytes at `offset`; returns bytes read (0 at EOF).
    fn read(&mut self, handle: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize>;
    /// Write `buf` at `offset`; returns bytes written.
    fn write(&mut self, handle: FileHandle, offset: u64, buf: &[u8]) -> Result<usize>;
    /// Release a handle; using it afterwards must fail.
    fn close(&mut self, handle: FileHandle) -> Result<()>;
    /// List a directory into `out`; returns the number of entries appended.
    fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize>;
    /// Metadata of `path`.
    fn stat(&mut self, path: &str) -> Result<FileStat>;
    /// Create a directory.
    fn mkdir(&mut self, path: &str) -> Result<()>;
    /// Remove a regular file (directories are rejected).
    fn unlink(&mut self, path: &str) -> Result<()>;
}

/// Normalize an absolute path: collapse repeated slashes, drop `.`, resolve
/// `..` (clamped at the root) and reject relative/empty/NUL/oversized paths.
/// The result always starts with `/`; the root is `"/"`.
pub fn normalize_path(path: &str) -> Result<String> {
    if path.is_empty() {
        return Err(Error::invalid("vfs: empty path"));
    }
    if !path.starts_with('/') {
        return Err(Error::invalid("vfs: path must be absolute"));
    }
    if path.len() > 1024 {
        return Err(Error::invalid("vfs: path too long"));
    }
    if path.contains('\0') {
        return Err(Error::invalid("vfs: path contains NUL"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => {
                if c.len() > 255 {
                    return Err(Error::invalid("vfs: path component too long"));
                }
                parts.push(c);
            }
        }
    }
    if parts.is_empty() {
        return Ok(String::from("/"));
    }
    let mut out = String::new();
    for p in parts {
        out.push('/');
        out.push_str(p);
    }
    Ok(out)
}

/// Split a normalized, non-root path into `(parent, name)`.
#[cfg(feature = "selftest")]
fn split_parent(path: &str) -> Result<(&str, &str)> {
    if path == "/" {
        return Err(Error::invalid("vfs: root has no parent"));
    }
    let idx = path
        .rfind('/')
        .ok_or(Error::invalid("vfs: path must be absolute"))?;
    let parent = if idx == 0 { "/" } else { &path[..idx] };
    let name = &path[idx + 1..];
    if name.is_empty() {
        return Err(Error::invalid("vfs: path has no file name"));
    }
    Ok((parent, name))
}

#[cfg(feature = "selftest")]
struct Mount {
    id: u32,
    point: String,
    fs: Box<dyn Vfs>,
}

/// Mount table: maps absolute paths onto mounted filesystems.
#[cfg(feature = "selftest")]
pub struct MountTable {
    mounts: Vec<Mount>,
    next_id: u32,
}

#[cfg(feature = "selftest")]
impl MountTable {
    pub fn new() -> Self {
        Self {
            mounts: Vec::new(),
            next_id: 1,
        }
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
            let matches = point == "/"
                || norm == point
                || (norm.starts_with(point) && norm.as_bytes().get(point.len()) == Some(&b'/'));
            if matches && best.map_or(true, |(_, len)| point.len() > len) {
                best = Some((i, point.len()));
            }
        }
        let (idx, len) = best.ok_or(Error::missing("vfs: no filesystem mounted for path"))?;
        let point = self.mounts[idx].point.as_str();
        let rel = if point == "/" {
            norm
        } else if norm.len() == len {
            String::from("/")
        } else {
            String::from(&norm[len..])
        };
        Ok((idx, rel))
    }

    fn mount_index_by_id(&self, id: u32) -> Result<usize> {
        self.mounts
            .iter()
            .position(|m| m.id == id)
            .ok_or(Error::invalid("vfs: stale file handle"))
    }

    pub fn lookup(&mut self, path: &str) -> Result<FileStat> {
        let (i, rel) = self.resolve(path)?;
        self.mounts[i].fs.lookup(&rel)
    }

    pub fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle> {
        let (i, rel) = self.resolve(path)?;
        let mut handle = self.mounts[i].fs.open(&rel, flags)?;
        handle.mount = self.mounts[i].id;
        Ok(handle)
    }

    pub fn read(&mut self, handle: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let i = self.mount_index_by_id(handle.mount)?;
        self.mounts[i].fs.read(handle, offset, buf)
    }

    pub fn write(&mut self, handle: FileHandle, offset: u64, buf: &[u8]) -> Result<usize> {
        let i = self.mount_index_by_id(handle.mount)?;
        self.mounts[i].fs.write(handle, offset, buf)
    }

    pub fn close(&mut self, handle: FileHandle) -> Result<()> {
        let i = self.mount_index_by_id(handle.mount)?;
        self.mounts[i].fs.close(handle)
    }

    pub fn readdir(&mut self, path: &str) -> Result<Vec<DirEntry>> {
        let (i, rel) = self.resolve(path)?;
        let mut out = Vec::new();
        self.mounts[i].fs.readdir(&rel, &mut out)?;
        Ok(out)
    }

    pub fn stat(&mut self, path: &str) -> Result<FileStat> {
        let (i, rel) = self.resolve(path)?;
        self.mounts[i].fs.stat(&rel)
    }

    pub fn mkdir(&mut self, path: &str) -> Result<()> {
        let (i, rel) = self.resolve(path)?;
        self.mounts[i].fs.mkdir(&rel)
    }

    pub fn unlink(&mut self, path: &str) -> Result<()> {
        let (i, rel) = self.resolve(path)?;
        self.mounts[i].fs.unlink(&rel)
    }
}

// ---------------------------------------------------------------------------
// Self-test (mock filesystem + synthetic MBR/GPT partition chain)
// ---------------------------------------------------------------------------

#[cfg(feature = "selftest")]
mod selftest_impl {
    use super::*;
    use alloc::collections::BTreeMap;
    use alloc::format;

    use crate::fs::block_cache::BlockCache;
    use crate::error::Kind;
    use crate::kprintln;
    use crate::fs::partition::{
        self, build_gpt_disk, build_mbr_disk, PartitionKind, PartitionSlice, Scheme,
    };

    const MOCK_MAGIC: &[u8; 16] = b"SNAKEOSMOCKFS\0\0\0";
    const MOCK_MAX_FILE: u64 = 1 << 20;

    struct Node {
        kind: FileKind,
        data: Vec<u8>,
        readonly: bool,
    }

    struct OpenFile {
        path: String,
        readable: bool,
        writable: bool,
    }

    /// In-memory mock filesystem: a flat map of normalized paths.
    struct MemFs {
        label: String,
        nodes: BTreeMap<String, Node>,
        open: BTreeMap<u64, OpenFile>,
        next_id: u64,
    }

    impl MemFs {
        fn new(label: &str) -> Self {
            let mut nodes = BTreeMap::new();
            nodes.insert(
                String::from("/"),
                Node {
                    kind: FileKind::Directory,
                    data: Vec::new(),
                    readonly: false,
                },
            );
            Self {
                label: String::from(label),
                nodes,
                open: BTreeMap::new(),
                next_id: 1,
            }
        }

        fn label(&self) -> &str {
            &self.label
        }

        fn node(&self, path: &str) -> Result<&Node> {
            self.nodes
                .get(path)
                .ok_or(Error::missing("mockfs: no such file or directory"))
        }

        fn parent_is_dir(&self, path: &str) -> Result<()> {
            let (parent, _) = split_parent(path)?;
            match self.nodes.get(parent) {
                Some(n) if n.kind == FileKind::Directory => Ok(()),
                Some(_) => Err(Error::invalid("mockfs: parent is not a directory")),
                None => Err(Error::missing("mockfs: parent directory does not exist")),
            }
        }

        fn mark_readonly(&mut self, path: &str) -> Result<()> {
            let n = self
                .nodes
                .get_mut(path)
                .ok_or(Error::missing("mockfs: no such file"))?;
            n.readonly = true;
            Ok(())
        }
    }

    impl Vfs for MemFs {
        fn lookup(&mut self, path: &str) -> Result<FileStat> {
            self.stat(path)
        }

        fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle> {
            let path = normalize_path(path)?;
            if !flags.read && !flags.write {
                return Err(Error::invalid("open: neither read nor write requested"));
            }
            if path == "/" {
                return Err(Error::invalid("open: is a directory"));
            }
            if self.nodes.contains_key(&path) {
                let node = self.nodes.get_mut(&path).unwrap();
                if node.kind == FileKind::Directory {
                    return Err(Error::invalid("open: is a directory"));
                }
                if flags.write && node.readonly {
                    return Err(Error::invalid("open: file is read-only"));
                }
                if flags.truncate {
                    if !flags.write {
                        return Err(Error::invalid("open: truncate requires write access"));
                    }
                    node.data.clear();
                }
            } else {
                if !flags.create {
                    return Err(Error::missing("open: no such file"));
                }
                self.parent_is_dir(&path)?;
                self.nodes.insert(
                    path.clone(),
                    Node {
                        kind: FileKind::File,
                        data: Vec::new(),
                        readonly: false,
                    },
                );
            }
            let id = self.next_id;
            self.next_id += 1;
            self.open.insert(
                id,
                OpenFile {
                    path,
                    readable: flags.read,
                    writable: flags.write,
                },
            );
            Ok(FileHandle { mount: 0, id })
        }

        fn read(&mut self, handle: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
            let of = self
                .open
                .get(&handle.id)
                .ok_or(Error::missing("mockfs: handle not open"))?;
            if !of.readable {
                return Err(Error::invalid("read: handle is not readable"));
            }
            let node = self
                .nodes
                .get(&of.path)
                .ok_or(Error::missing("mockfs: file was removed"))?;
            if node.kind != FileKind::File {
                return Err(Error::invalid("read: not a regular file"));
            }
            let len = node.data.len() as u64;
            if offset >= len {
                return Ok(0);
            }
            let start = offset as usize;
            let n = core::cmp::min(buf.len(), node.data.len() - start);
            buf[..n].copy_from_slice(&node.data[start..start + n]);
            Ok(n)
        }

        fn write(&mut self, handle: FileHandle, offset: u64, buf: &[u8]) -> Result<usize> {
            let of = self
                .open
                .get(&handle.id)
                .ok_or(Error::missing("mockfs: handle not open"))?;
            if !of.writable {
                return Err(Error::invalid("write: handle is not writable"));
            }
            let path = of.path.clone();
            let node = self
                .nodes
                .get_mut(&path)
                .ok_or(Error::missing("mockfs: file was removed"))?;
            if node.kind != FileKind::File {
                return Err(Error::invalid("write: not a regular file"));
            }
            if node.readonly {
                return Err(Error::invalid("write: file is read-only"));
            }
            let end = offset
                .checked_add(buf.len() as u64)
                .ok_or(Error::invalid("write: offset overflow"))?;
            if end > MOCK_MAX_FILE {
                return Err(Error::invalid("write: mock file size limit exceeded"));
            }
            let start = offset as usize;
            let end = end as usize;
            if end > node.data.len() {
                node.data.resize(end, 0);
            }
            node.data[start..end].copy_from_slice(buf);
            Ok(buf.len())
        }

        fn close(&mut self, handle: FileHandle) -> Result<()> {
            self.open
                .remove(&handle.id)
                .map(|_| ())
                .ok_or(Error::missing("close: handle not open"))
        }

        fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
            let path = normalize_path(path)?;
            let node = self.node(&path)?;
            if node.kind != FileKind::Directory {
                return Err(Error::invalid("readdir: not a directory"));
            }
            let prefix = if path == "/" {
                String::from("/")
            } else {
                format!("{}/", path)
            };
            let mut entries = Vec::new();
            for (p, n) in &self.nodes {
                if let Some(rest) = p.strip_prefix(prefix.as_str()) {
                    if !rest.is_empty() && !rest.contains('/') {
                        entries.push(DirEntry {
                            name: String::from(rest),
                            kind: n.kind,
                            size: if n.kind == FileKind::File {
                                n.data.len() as u64
                            } else {
                                0
                            },
                        });
                    }
                }
            }
            let count = entries.len();
            out.extend(entries);
            Ok(count)
        }

        fn stat(&mut self, path: &str) -> Result<FileStat> {
            let path = normalize_path(path)?;
            let n = self.node(&path)?;
            Ok(FileStat {
                size: if n.kind == FileKind::File {
                    n.data.len() as u64
                } else {
                    0
                },
                kind: n.kind,
                readonly: n.readonly,
            })
        }

        fn mkdir(&mut self, path: &str) -> Result<()> {
            let path = normalize_path(path)?;
            if path == "/" || self.nodes.contains_key(&path) {
                return Err(Error::conflict("mkdir: already exists"));
            }
            self.parent_is_dir(&path)?;
            self.nodes.insert(
                path,
                Node {
                    kind: FileKind::Directory,
                    data: Vec::new(),
                    readonly: false,
                },
            );
            Ok(())
        }

        fn unlink(&mut self, path: &str) -> Result<()> {
            let path = normalize_path(path)?;
            if path == "/" {
                return Err(Error::invalid("unlink: cannot remove root"));
            }
            match self.nodes.get(&path) {
                Some(n) if n.kind == FileKind::Directory => {
                    return Err(Error::invalid("unlink: is a directory"));
                }
                Some(n) if n.readonly => {
                    return Err(Error::invalid("unlink: file is read-only"));
                }
                Some(_) => {}
                None => return Err(Error::missing("unlink: no such file")),
            }
            self.nodes.remove(&path);
            Ok(())
        }
    }

    fn expect_invalid(r: Result<impl Sized>, what: &'static str) -> Result<()> {
        match r {
            Err(e) if e.kind() == Kind::Invalid => Ok(()),
            _ => Err(Error::corrupt(what)),
        }
    }

    fn expect_conflict(r: Result<impl Sized>, what: &'static str) -> Result<()> {
        match r {
            Err(e) if e.kind() == Kind::Conflict => Ok(()),
            _ => Err(Error::corrupt(what)),
        }
    }

    fn expect_missing(r: Result<impl Sized>, what: &'static str) -> Result<()> {
        match r {
            Err(e) if e.kind() == Kind::Missing => Ok(()),
            _ => Err(Error::corrupt(what)),
        }
    }

    fn check_norm(input: &str, expected: &str) -> Result<()> {
        let got = normalize_path(input)?;
        if got != expected {
            return Err(Error::corrupt("vfs selftest: path normalization mismatch"));
        }
        Ok(())
    }

    pub fn run() -> Result<()> {
        // ---- Path normalization ------------------------------------------
        check_norm("/", "/")?;
        check_norm("//", "/")?;
        check_norm("/a//b/./c", "/a/b/c")?;
        check_norm("/a/b/../c", "/a/c")?;
        check_norm("/a/b/../../..", "/")?;
        check_norm("/a/..", "/")?;
        expect_invalid(normalize_path(""), "vfs selftest: empty path accepted")?;
        expect_invalid(
            normalize_path("relative/path"),
            "vfs selftest: relative path accepted",
        )?;
        expect_invalid(
            normalize_path("/a\0b"),
            "vfs selftest: NUL in path accepted",
        )?;
        let long = format!("/{}", "x".repeat(256));
        expect_invalid(
            normalize_path(&long),
            "vfs selftest: oversized path component accepted",
        )?;

        // ---- Mount table + mock filesystem through the VFS API -----------
        let mut table = MountTable::new();
        expect_invalid(
            table.mount("relative", Box::new(MemFs::new("bad"))),
            "vfs selftest: relative mount point accepted",
        )?;
        let root_id = table.mount("/", Box::new(MemFs::new("root")))?;
        let mnt_id = table.mount("/mnt", Box::new(MemFs::new("mnt")))?;
        let data_id = table.mount("/mnt/data", Box::new(MemFs::new("data")))?;
        if root_id == 0 || mnt_id == root_id || data_id == mnt_id || table.mount_count() != 3 {
            return Err(Error::corrupt("vfs selftest: mount ids wrong"));
        }
        expect_conflict(
            table.mount("/mnt/data", Box::new(MemFs::new("dup"))),
            "vfs selftest: duplicate mount point accepted",
        )?;

        table.mkdir("/dir")?;
        expect_conflict(
            table.mkdir("/dir"),
            "vfs selftest: duplicate mkdir accepted",
        )?;
        table.mkdir("/dir/sub")?;
        expect_missing(
            table.open("/missing", OpenFlags::READ_ONLY),
            "vfs selftest: open of missing file succeeded",
        )?;
        expect_invalid(
            table.open("/dir", OpenFlags::READ_ONLY),
            "vfs selftest: open of directory succeeded",
        )?;

        // Create, sequential writes, readback, stat, lookup, close.
        let h = table.open("/dir/hello.txt", OpenFlags::CREATE)?;
        if table.write(h, 0, b"hello")? != 5 || table.write(h, 5, b" world")? != 6 {
            return Err(Error::corrupt("vfs selftest: write count wrong"));
        }
        let mut buf = [0u8; 32];
        if table.read(h, 0, &mut buf)? != 11 || &buf[..11] != b"hello world" {
            return Err(Error::corrupt("vfs selftest: readback mismatch"));
        }
        let mut part = [0u8; 5];
        if table.read(h, 6, &mut part)? != 5 || &part != b"world" {
            return Err(Error::corrupt("vfs selftest: offset read mismatch"));
        }
        if table.read(h, 11, &mut buf)? != 0 {
            return Err(Error::corrupt("vfs selftest: read past EOF returned data"));
        }
        let st = table.stat("/dir/hello.txt")?;
        if st.kind != FileKind::File || st.size != 11 || st.readonly {
            return Err(Error::corrupt("vfs selftest: stat wrong"));
        }
        if table.lookup("/dir/hello.txt")?.size != 11 {
            return Err(Error::corrupt("vfs selftest: lookup wrong"));
        }
        table.close(h)?;
        expect_missing(
            table.read(h, 0, &mut buf),
            "vfs selftest: read on closed handle succeeded",
        )?;
        expect_missing(
            table.close(h),
            "vfs selftest: double close succeeded",
        )?;

        // Access-mode enforcement and truncate.
        let hw = table.open("/dir/hello.txt", OpenFlags::WRITE_ONLY)?;
        expect_invalid(
            table.read(hw, 0, &mut buf),
            "vfs selftest: read on write-only handle succeeded",
        )?;
        table.close(hw)?;
        let hr = table.open("/dir/hello.txt", OpenFlags::READ_ONLY)?;
        expect_invalid(
            table.write(hr, 0, b"x"),
            "vfs selftest: write on read-only handle succeeded",
        )?;
        table.close(hr)?;
        expect_invalid(
            table.open("/dir/hello.txt", OpenFlags::default()),
            "vfs selftest: open without access mode succeeded",
        )?;
        let ht = table.open("/dir/hello.txt", OpenFlags::WRITE_TRUNCATE)?;
        if table.stat("/dir/hello.txt")?.size != 0 {
            return Err(Error::corrupt("vfs selftest: truncate did not clear file"));
        }
        table.write(ht, 0, b"abc")?;
        table.close(ht)?;

        // readdir, unlink rules.
        let entries = table.readdir("/dir")?;
        if entries.len() != 2
            || entries[0].name != "hello.txt"
            || entries[0].kind != FileKind::File
            || entries[0].size != 3
            || entries[1].name != "sub"
            || entries[1].kind != FileKind::Directory
        {
            return Err(Error::corrupt("vfs selftest: readdir entries wrong"));
        }
        expect_invalid(
            table.readdir("/dir/hello.txt"),
            "vfs selftest: readdir on a file succeeded",
        )?;
        expect_invalid(
            table.unlink("/dir/sub"),
            "vfs selftest: unlink of a directory succeeded",
        )?;
        table.unlink("/dir/hello.txt")?;
        expect_missing(
            table.lookup("/dir/hello.txt"),
            "vfs selftest: unlinked file still visible",
        )?;
        if table.readdir("/dir")?.len() != 1 {
            return Err(Error::corrupt("vfs selftest: readdir after unlink wrong"));
        }
        // Create + truncate in one open.
        let hc = table.open("/dir/hello.txt", OpenFlags::CREATE_TRUNCATE)?;
        table.write(hc, 0, b"new")?;
        table.close(hc)?;
        if table.stat("/dir/hello.txt")?.size != 3 {
            return Err(Error::corrupt(
                "vfs selftest: create+truncate size wrong",
            ));
        }
        table.unlink("/dir/hello.txt")?;

        // Nested mounts: longest prefix wins, contents stay isolated.
        let h = table.open("/mnt/note.txt", OpenFlags::CREATE)?;
        table.write(h, 0, b"mnt")?;
        table.close(h)?;
        let h = table.open("/mnt/data/a.bin", OpenFlags::CREATE)?;
        table.write(h, 0, b"data")?;
        table.close(h)?;
        expect_missing(
            table.lookup("/a.bin"),
            "vfs selftest: nested mount file leaked into root",
        )?;
        let mut b = [0u8; 4];
        let h = table.open("/mnt/data/a.bin", OpenFlags::READ_ONLY)?;
        if table.read(h, 0, &mut b)? != 4 || &b != b"data" {
            return Err(Error::corrupt(
                "vfs selftest: longest-prefix resolution picked wrong mount",
            ));
        }
        table.close(h)?;
        let mut nb = [0u8; 3];
        let h = table.open("/mnt/note.txt", OpenFlags::READ_ONLY)?;
        if table.read(h, 0, &mut nb)? != 3 || &nb != b"mnt" {
            return Err(Error::corrupt("vfs selftest: /mnt mount readback wrong"));
        }
        table.close(h)?;
        let de = table.readdir("/mnt/data")?;
        if de.len() != 1 || de[0].name != "a.bin" || de[0].size != 4 {
            return Err(Error::corrupt("vfs selftest: nested readdir wrong"));
        }
        if table.stat("/mnt/data")?.kind != FileKind::Directory {
            return Err(Error::corrupt("vfs selftest: mount root stat wrong"));
        }

        // Unmount: open handles go stale, the mount point can be reused.
        let h = table.open("/mnt/data/a.bin", OpenFlags::READ_ONLY)?;
        table.unmount("/mnt/data")?;
        expect_invalid(
            table.read(h, 0, &mut b),
            "vfs selftest: handle survived unmount",
        )?;
        expect_missing(
            table.unmount("/mnt/data"),
            "vfs selftest: unmount of missing mount point succeeded",
        )?;
        table.mount("/mnt/data", Box::new(MemFs::new("data2")))?;
        expect_missing(
            table.open("/mnt/data/a.bin", OpenFlags::READ_ONLY),
            "vfs selftest: remounted filesystem kept old files",
        )?;

        // Mock filesystem directly: read-only files, sparse write, label.
        let mut ro_fs = MemFs::new("ro");
        if ro_fs.label() != "ro" {
            return Err(Error::corrupt("vfs selftest: mock fs label wrong"));
        }
        ro_fs.mkdir("/d")?;
        let h = ro_fs.open("/d/f", OpenFlags::CREATE)?;
        ro_fs.write(h, 0, b"ro")?;
        ro_fs.close(h)?;
        ro_fs.mark_readonly("/d/f")?;
        expect_invalid(
            ro_fs.open("/d/f", OpenFlags::READ_WRITE),
            "vfs selftest: read-only file opened for writing",
        )?;
        expect_invalid(
            ro_fs.unlink("/d/f"),
            "vfs selftest: read-only file unlinked",
        )?;
        let hr = ro_fs.open("/d/f", OpenFlags::READ_ONLY)?;
        let mut sbuf = [0u8; 4];
        if ro_fs.read(hr, 0, &mut sbuf)? != 2 || &sbuf[..2] != b"ro" {
            return Err(Error::corrupt("vfs selftest: read-only readback wrong"));
        }
        expect_invalid(
            ro_fs.write(hr, 0, b"x"),
            "vfs selftest: write on read-only handle succeeded",
        )?;
        ro_fs.close(hr)?;
        // Sparse write zero-fills the gap.
        let hg = ro_fs.open("/gap", OpenFlags::CREATE)?;
        ro_fs.write(hg, 4, b"z")?;
        let mut gbuf = [0xFFu8; 5];
        if ro_fs.read(hg, 0, &mut gbuf)? != 5 || gbuf != [0, 0, 0, 0, b'z'] {
            return Err(Error::corrupt("vfs selftest: sparse write did not zero-fill"));
        }
        ro_fs.close(hg)?;
        expect_invalid(
            ro_fs.open("/d", OpenFlags::READ_ONLY),
            "vfs selftest: backend accepted open of a directory",
        )?;
        expect_conflict(
            ro_fs.mkdir("/d"),
            "vfs selftest: backend duplicate mkdir accepted",
        )?;

        // ---- MBR partition -> slice -> block cache -----------------------
        let mut mbr = build_mbr_disk();
        let mbr_table = partition::probe(&mut mbr)?;
        if mbr_table.scheme != Scheme::Mbr || mbr_table.partitions.len() != 2 {
            return Err(Error::corrupt("vfs selftest: MBR probe wrong"));
        }
        let mpart = &mbr_table.partitions[0];
        if mpart.kind != PartitionKind::Fat32 {
            return Err(Error::corrupt("vfs selftest: MBR partition kind wrong"));
        }
        {
            let mut slice = PartitionSlice::new(&mut mbr, mpart)?;
            let mut cache = BlockCache::new(&mut slice, 4096, 4)?;
            let mut sb = [0u8; 512];
            sb[..16].copy_from_slice(MOCK_MAGIC);
            cache.write_blocks(0, &sb)?;
            cache.flush()?;
            let mut back = [0u8; 512];
            cache.read_blocks(0, &mut back)?;
            if &back[..16] != MOCK_MAGIC {
                return Err(Error::corrupt("vfs selftest: cache readback wrong"));
            }
        }
        if &mbr.sector(2048)[..16] != MOCK_MAGIC {
            return Err(Error::corrupt(
                "vfs selftest: MBR slice superblock not at start_lba",
            ));
        }
        if mbr.sector(2047).iter().any(|&x| x != 0) {
            return Err(Error::corrupt(
                "vfs selftest: MBR slice write leaked before partition",
            ));
        }

        // ---- GPT partition -> slice -> cache -> mock FS mount ------------
        let mut gpt = build_gpt_disk();
        let gpt_table = partition::probe(&mut gpt)?;
        if gpt_table.scheme != Scheme::Gpt || gpt_table.partitions.is_empty() {
            return Err(Error::corrupt("vfs selftest: GPT probe wrong"));
        }
        let gpart = &gpt_table.partitions[0];
        if gpart.kind != PartitionKind::BasicData || gpart.name != "SNAKEOS" {
            return Err(Error::corrupt("vfs selftest: GPT partition fields wrong"));
        }
        let label = gpart.name.clone();
        {
            let mut slice = PartitionSlice::new(&mut gpt, gpart)?;
            let mut cache = BlockCache::new(&mut slice, 4096, 4)?;
            let mut sb = [0u8; 512];
            sb[..16].copy_from_slice(MOCK_MAGIC);
            cache.write_blocks(0, &sb)?;
            cache.flush()?;
        }
        if &gpt.sector(2048)[..16] != MOCK_MAGIC {
            return Err(Error::corrupt(
                "vfs selftest: GPT slice superblock not at start_lba",
            ));
        }
        // Remount from the same disk through a fresh slice/cache.
        {
            let mut slice = PartitionSlice::new(&mut gpt, gpart)?;
            let mut cache = BlockCache::new(&mut slice, 4096, 4)?;
            let mut sb = [0u8; 512];
            cache.read_blocks(0, &mut sb)?;
            if &sb[..16] != MOCK_MAGIC {
                return Err(Error::corrupt(
                    "vfs selftest: GPT remount did not read the superblock",
                ));
            }
        }
        // Mount a mock FS labelled from the GPT partition name and do I/O.
        let mut gtable = MountTable::new();
        gtable.mount("/", Box::new(MemFs::new(&label)))?;
        let h = gtable.open("/hello.txt", OpenFlags::CREATE)?;
        gtable.write(h, 0, b"gpt")?;
        gtable.close(h)?;
        let mut gbuf = [0u8; 3];
        let h = gtable.open("/hello.txt", OpenFlags::READ_ONLY)?;
        if gtable.read(h, 0, &mut gbuf)? != 3 || &gbuf != b"gpt" {
            return Err(Error::corrupt("vfs selftest: GPT mount readback wrong"));
        }
        gtable.close(h)?;
        if gtable.stat("/")?.kind != FileKind::Directory {
            return Err(Error::corrupt("vfs selftest: GPT mount root stat wrong"));
        }

        kprintln!(
            "[kernel] vfs: ok (path normalization, nested mounts, mock FS open/read/write/readdir/stat/mkdir/unlink, MBR/GPT partition + cache chain)"
        );
        crate::report!("vfs.path", "ok");
        crate::report!("vfs.mount", "ok");
        crate::report!("vfs.io", "ok");
        crate::report!("vfs.dir", "ok");
        crate::report!("vfs.partition", "ok");
        crate::report!("vfs.selftest", "ok");
        Ok(())
    }
}

/// Exercise path normalization, the mount table, a mock filesystem and the
/// partition/cache mount chain in memory.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    selftest_impl::run()
}
