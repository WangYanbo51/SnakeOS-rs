//! VFS self-test: path normalization, mount table, mock filesystem and the
//! partition/cache mount chain.

use super::*;

mod selftest_impl {
    use super::*;
    use alloc::collections::BTreeMap;
    use alloc::format;

    use crate::error::Kind;
    use crate::fs::block_cache::BlockCache;
    use crate::fs::partition::{
        self, build_gpt_disk, build_mbr_disk, PartitionKind, PartitionSlice, Scheme,
    };
    use crate::kprintln;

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
        fn fs_type(&self) -> &'static str {
            "mock"
        }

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
                inode: self.nodes.keys().position(|k| k == &path).unwrap() as u64 + 1,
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
        expect_missing(table.close(h), "vfs selftest: double close succeeded")?;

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
            return Err(Error::corrupt("vfs selftest: create+truncate size wrong"));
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
        let parent = table.readdir("/mnt/./")?;
        assert_eq!(
            parent
                .iter()
                .filter(|e| e.name == "data" && e.kind == FileKind::Directory)
                .count(),
            1
        );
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
            return Err(Error::corrupt(
                "vfs selftest: sparse write did not zero-fill",
            ));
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
pub fn selftest() -> Result<()> {
    selftest_impl::run()
}
