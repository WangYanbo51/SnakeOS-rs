//! FAT32 self-tests: synthetic in-memory volume and the disk volume test.

use super::*;

#[cfg(feature = "selftest")]
mod selftest_impl {
    use super::*;
    use crate::block;
    use crate::error::Kind;

    const SEC: usize = 512;
    const TOTAL: usize = 261;
    const RESERVED: usize = 2;
    const NUM_FATS: usize = 1;
    const FAT_SECTORS: usize = 3;
    const DATA_START: usize = RESERVED + NUM_FATS * FAT_SECTORS;
    const CLUSTERS: usize = 256;

    struct MemDisk {
        data: Vec<u8>,
    }

    impl MemDisk {
        fn new(data: Vec<u8>) -> Self {
            Self { data }
        }
    }

    impl BlockDevice for MemDisk {
        fn name(&self) -> &'static str {
            "fatmem"
        }

        fn block_size(&self) -> usize {
            SECTOR_SIZE
        }

        fn num_blocks(&self) -> u64 {
            (self.data.len() / SECTOR_SIZE) as u64
        }

        fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
            block::validate_range(SECTOR_SIZE, self.num_blocks(), lba, buf.len())?;
            let off = lba as usize * SECTOR_SIZE;
            buf.copy_from_slice(&self.data[off..off + buf.len()]);
            Ok(())
        }

        fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
            block::validate_range(SECTOR_SIZE, self.num_blocks(), lba, buf.len())?;
            let off = lba as usize * SECTOR_SIZE;
            self.data[off..off + buf.len()].copy_from_slice(buf);
            Ok(())
        }

        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn set_fat(img: &mut [u8], c: usize, v: u32) {
        wr32(img, RESERVED * SEC + c * 4, v & 0x0FFF_FFFF);
    }

    fn cluster_off(c: usize) -> usize {
        (DATA_START + (c - 2)) * SEC
    }

    fn raw_entry(name8: &[u8; 8], ext3: &[u8; 3], attr: u8, cluster: u32, size: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[0..8].copy_from_slice(name8);
        e[8..11].copy_from_slice(ext3);
        e[11] = attr;
        set_entry_cluster(&mut e, cluster);
        set_entry_size(&mut e, size);
        e
    }

    fn build_image() -> Vec<u8> {
        let mut img = vec![0u8; TOTAL * SEC];
        {
            let bs = &mut img[0..SEC];
            bs[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
            bs[3..11].copy_from_slice(b"SNAKEOS ");
            wr16(bs, 0x0B, 512);
            bs[0x0D] = 1;
            wr16(bs, 0x0E, RESERVED as u16);
            bs[0x10] = NUM_FATS as u8;
            wr16(bs, 0x11, 0);
            wr16(bs, 0x13, 0);
            bs[0x15] = 0xF8;
            wr16(bs, 0x16, 0);
            wr16(bs, 0x18, 63);
            wr16(bs, 0x1A, 255);
            wr32(bs, 0x20, TOTAL as u32);
            wr32(bs, 0x24, FAT_SECTORS as u32);
            wr32(bs, 0x2C, 2);
            wr16(bs, 0x30, 1);
            wr16(bs, 0x32, 6);
            bs[0x40] = 0x80;
            bs[0x42] = 0x29;
            wr32(bs, 0x43, 0x5A4B_4E53);
            bs[0x47..0x52].copy_from_slice(VOLUME_LABEL_11);
            bs[0x52..0x5A].copy_from_slice(b"FAT32   ");
            bs[0x1FE..0x200].copy_from_slice(&[0x55, 0xAA]);
        }
        {
            let fi = &mut img[SEC..2 * SEC];
            fi[0..4].copy_from_slice(b"RRaA");
            fi[484..488].copy_from_slice(b"rrAa");
            wr32(fi, 488, (CLUSTERS - 5) as u32);
            wr32(fi, 492, 7);
            wr32(fi, 508, 0xAA55_0000);
        }
        set_fat(&mut img, 0, 0x0FFF_FFF8);
        set_fat(&mut img, 1, FAT_EOC);
        for c in 2..7 {
            set_fat(&mut img, c, FAT_EOC);
        }
        // Root directory (cluster 2): volume label + LFN (both skipped) + files.
        let mut root = Vec::new();
        let mut vol = [0u8; 32];
        vol[0..11].copy_from_slice(b"SNAKEOS    ");
        vol[11] = ATTR_VOLUME_ID;
        root.extend_from_slice(&vol);
        let mut lfn = [0u8; 32];
        lfn[0] = 0x41;
        lfn[11] = ATTR_LFN;
        root.extend_from_slice(&lfn);
        root.extend_from_slice(&raw_entry(
            b"HELLO   ",
            b"TXT",
            ATTR_ARCHIVE,
            3,
            HELLO_CONTENT.len() as u32,
        ));
        root.extend_from_slice(&raw_entry(b"SUB     ", b"   ", ATTR_DIRECTORY, 4, 0));
        root.extend_from_slice(&raw_entry(
            b"RO      ",
            b"TXT",
            ATTR_READ_ONLY | ATTR_ARCHIVE,
            6,
            2,
        ));
        let off = cluster_off(2);
        img[off..off + root.len()].copy_from_slice(&root);
        let off = cluster_off(3);
        img[off..off + HELLO_CONTENT.len()].copy_from_slice(HELLO_CONTENT);
        let mut sub = Vec::new();
        sub.extend_from_slice(&raw_entry(b".       ", b"   ", ATTR_DIRECTORY, 4, 0));
        sub.extend_from_slice(&raw_entry(b"..      ", b"   ", ATTR_DIRECTORY, 0, 0));
        sub.extend_from_slice(&raw_entry(b"IN      ", b"TXT", ATTR_ARCHIVE, 5, 8));
        let off = cluster_off(4);
        img[off..off + sub.len()].copy_from_slice(&sub);
        let off = cluster_off(5);
        img[off..off + 8].copy_from_slice(b"sub data");
        let off = cluster_off(6);
        img[off..off + 2].copy_from_slice(b"ro");
        img
    }

    fn expect_mount_err(img: Vec<u8>, what: &'static str) -> Result<()> {
        match Fat32::new(MemDisk::new(img)) {
            Err(_) => Ok(()),
            Ok(_) => Err(Error::corrupt(what)),
        }
    }

    fn expect_invalid(r: Result<impl Sized>, what: &'static str) -> Result<()> {
        match r {
            Err(e) if e.kind() == Kind::Invalid => Ok(()),
            _ => Err(Error::corrupt(what)),
        }
    }

    fn expect_missing(r: Result<impl Sized>, what: &'static str) -> Result<()> {
        match r {
            Err(e) if e.kind() == Kind::Missing => Ok(()),
            _ => Err(Error::corrupt(what)),
        }
    }

    fn expect_conflict(r: Result<impl Sized>, what: &'static str) -> Result<()> {
        match r {
            Err(e) if e.kind() == Kind::Conflict => Ok(()),
            _ => Err(Error::corrupt(what)),
        }
    }

    pub fn run() -> Result<()> {
        let img = build_image();

        // ---- BPB validation ----------------------------------------------
        let mut bad = img.clone();
        bad[510] = 0;
        expect_mount_err(bad, "fat32 selftest: missing boot signature accepted")?;
        let mut bad = img.clone();
        wr16(&mut bad, 0x0B, 1024);
        expect_mount_err(bad, "fat32 selftest: 1024-byte sectors accepted")?;
        let mut bad = img.clone();
        bad[0x0D] = 3;
        expect_mount_err(bad, "fat32 selftest: non-power-of-two spc accepted")?;
        let mut bad = img.clone();
        wr16(&mut bad, 0x0E, 0);
        expect_mount_err(bad, "fat32 selftest: zero reserved sectors accepted")?;
        let mut bad = img.clone();
        bad[0x10] = 0;
        expect_mount_err(bad, "fat32 selftest: zero FAT copies accepted")?;
        let mut bad = img.clone();
        wr16(&mut bad, 0x11, 16);
        expect_mount_err(bad, "fat32 selftest: FAT12/16 root entries accepted")?;
        let mut bad = img.clone();
        wr16(&mut bad, 0x16, 1);
        expect_mount_err(bad, "fat32 selftest: FAT16 BPB accepted")?;
        let mut bad = img.clone();
        wr32(&mut bad, 0x2C, 1);
        expect_mount_err(bad, "fat32 selftest: root cluster 1 accepted")?;
        let mut bad = img.clone();
        wr32(&mut bad, 0x20, TOTAL as u32 + 10);
        expect_mount_err(bad, "fat32 selftest: volume larger than device accepted")?;

        // FSInfo missing/invalid falls back to scanning the FAT.
        let mut no_fsi = img.clone();
        no_fsi[SEC..SEC + 4].fill(0);
        let fs = Fat32::new(MemDisk::new(no_fsi))?;
        if fs.free_clusters() != (CLUSTERS - 5) as u32 {
            return Err(Error::corrupt("fat32 selftest: FAT recount wrong"));
        }

        // ---- Mount + read path -------------------------------------------
        let mut fs = Fat32::new(MemDisk::new(img.clone()))?;
        if fs.cluster_bytes() != 512
            || fs.cluster_count() != CLUSTERS as u32
            || fs.total_sectors() != TOTAL as u32
            || fs.label() != VOLUME_LABEL
            || fs.free_clusters() != (CLUSTERS - 5) as u32
        {
            return Err(Error::corrupt("fat32 selftest: mount info wrong"));
        }
        crate::report!("fs.bpb", "ok");

        let mut entries = Vec::new();
        let n = fs.readdir("/", &mut entries)?;
        if n != 3 {
            return Err(Error::corrupt("fat32 selftest: root readdir count wrong"));
        }
        let hello = entries
            .iter()
            .find(|e| e.name == "HELLO.TXT")
            .ok_or(Error::corrupt("fat32 selftest: HELLO.TXT missing"))?;
        if hello.kind != FileKind::File || hello.size != HELLO_CONTENT.len() as u64 {
            return Err(Error::corrupt("fat32 selftest: HELLO.TXT entry wrong"));
        }
        if !entries
            .iter()
            .any(|e| e.name == "SUB" && e.kind == FileKind::Directory)
        {
            return Err(Error::corrupt("fat32 selftest: SUB directory missing"));
        }
        let st = fs.stat("/hello.txt")?;
        if st.kind != FileKind::File || st.size != HELLO_CONTENT.len() as u64 || st.readonly {
            return Err(Error::corrupt(
                "fat32 selftest: case-insensitive stat wrong",
            ));
        }
        if fs.stat("/")?.kind != FileKind::Directory {
            return Err(Error::corrupt("fat32 selftest: root stat wrong"));
        }
        if !fs.lookup("/RO.TXT")?.readonly {
            return Err(Error::corrupt("fat32 selftest: readonly attribute wrong"));
        }

        let h = fs.open("/HELLO.TXT", OpenFlags::READ_ONLY)?;
        let mut buf = [0u8; 32];
        let got = fs.read(h, 0, &mut buf)?;
        if got != HELLO_CONTENT.len() || &buf[..got] != HELLO_CONTENT {
            return Err(Error::corrupt("fat32 selftest: HELLO.TXT read mismatch"));
        }
        let got = fs.read(h, 6, &mut buf)?;
        if got != HELLO_CONTENT.len() - 6 || buf[..got] != HELLO_CONTENT[6..] {
            return Err(Error::corrupt("fat32 selftest: offset read mismatch"));
        }
        if fs.read(h, HELLO_CONTENT.len() as u64, &mut buf)? != 0 {
            return Err(Error::corrupt(
                "fat32 selftest: read past EOF returned data",
            ));
        }
        expect_invalid(
            fs.write(h, 0, b"x"),
            "fat32 selftest: write on read-only handle succeeded",
        )?;
        fs.close(h)?;
        expect_missing(
            fs.read(h, 0, &mut buf),
            "fat32 selftest: read on closed handle succeeded",
        )?;
        expect_missing(fs.close(h), "fat32 selftest: double close succeeded")?;

        let mut subents = Vec::new();
        let n = fs.readdir("/SUB", &mut subents)?;
        if n != 1 || subents[0].name != "IN.TXT" || subents[0].size != 8 {
            return Err(Error::corrupt("fat32 selftest: SUB readdir wrong"));
        }
        let h = fs.open("/SUB/IN.TXT", OpenFlags::READ_ONLY)?;
        let mut sbuf = [0u8; 8];
        if fs.read(h, 0, &mut sbuf)? != 8 || &sbuf != b"sub data" {
            return Err(Error::corrupt("fat32 selftest: SUB/IN.TXT read wrong"));
        }
        fs.close(h)?;

        expect_missing(
            fs.open("/MISSING.TXT", OpenFlags::READ_ONLY),
            "fat32 selftest: open of missing file succeeded",
        )?;
        expect_invalid(
            fs.open("/SUB", OpenFlags::READ_ONLY),
            "fat32 selftest: open of directory succeeded",
        )?;
        expect_invalid(
            fs.open("/HELLO.TXT", OpenFlags::default()),
            "fat32 selftest: open without access mode succeeded",
        )?;
        expect_invalid(
            fs.open("/RO.TXT", OpenFlags::WRITE_ONLY),
            "fat32 selftest: read-only file opened for writing",
        )?;
        expect_invalid(
            fs.unlink("/SUB"),
            "fat32 selftest: unlink of directory succeeded",
        )?;
        expect_conflict(
            fs.mkdir("/SUB"),
            "fat32 selftest: duplicate mkdir succeeded",
        )?;
        expect_invalid(
            fs.open("/BAD:NAME.TXT", OpenFlags::CREATE),
            "fat32 selftest: invalid VFAT create name accepted",
        )?;
        let mut tmp = Vec::new();
        if !matches!(fs.readdir("/HELLO.TXT", &mut tmp), Err(e) if e.kind() == Kind::NotDirectory) {
            return Err(Error::corrupt("fat32 selftest: expected NotDirectory"));
        }

        // ---- Write / multi-cluster chain / truncate / unlink -------------
        let free_before = fs.free_clusters();
        let h = fs.open("/TEST.TXT", OpenFlags::CREATE)?;
        if fs.stat("/TEST.TXT")?.size != 0 {
            return Err(Error::corrupt("fat32 selftest: new file size not 0"));
        }
        let mut data = Vec::new();
        for i in 0..1200usize {
            data.push((i as u8).wrapping_mul(7).wrapping_add(3));
        }
        if fs.write(h, 0, &data)? != 1200 {
            return Err(Error::corrupt("fat32 selftest: write count wrong"));
        }
        if fs.stat("/TEST.TXT")?.size != 1200 {
            return Err(Error::corrupt("fat32 selftest: size after write wrong"));
        }
        let mut back = vec![0u8; 1200];
        if fs.read(h, 0, &mut back)? != 1200 || back != data {
            return Err(Error::corrupt(
                "fat32 selftest: multi-cluster readback wrong",
            ));
        }
        let mut mid = [0u8; 32];
        if fs.read(h, 600, &mut mid)? != 32 || mid[..] != data[600..632] {
            return Err(Error::corrupt(
                "fat32 selftest: cross-cluster offset read wrong",
            ));
        }
        if fs.write(h, 500, b"ZZZZ")? != 4 {
            return Err(Error::corrupt("fat32 selftest: overwrite write failed"));
        }
        data[500..504].copy_from_slice(b"ZZZZ");
        if fs.read(h, 0, &mut back)? != 1200 || back != data {
            return Err(Error::corrupt("fat32 selftest: overwrite readback wrong"));
        }
        // Sparse write zero-fills the gap.
        let hg = fs.open("/GAP.TXT", OpenFlags::CREATE)?;
        if fs.write(hg, 4, b"z")? != 1 {
            return Err(Error::corrupt("fat32 selftest: sparse write failed"));
        }
        let mut g = [0xFFu8; 5];
        if fs.read(hg, 0, &mut g)? != 5 || g != [0, 0, 0, 0, b'z'] {
            return Err(Error::corrupt(
                "fat32 selftest: sparse write did not zero-fill",
            ));
        }
        fs.close(hg)?;
        fs.unlink("/GAP.TXT")?;
        // Truncate clears the chain and the size.
        let ht = fs.open("/TEST.TXT", OpenFlags::WRITE_TRUNCATE)?;
        if fs.stat("/TEST.TXT")?.size != 0 {
            return Err(Error::corrupt(
                "fat32 selftest: truncate did not clear size",
            ));
        }
        if fs.read(ht, 0, &mut back)? != 0 {
            return Err(Error::corrupt(
                "fat32 selftest: truncated file still readable",
            ));
        }
        fs.close(ht)?;
        fs.close(h)?;
        fs.unlink("/TEST.TXT")?;
        expect_missing(
            fs.lookup("/TEST.TXT"),
            "fat32 selftest: unlinked file still visible",
        )?;
        if fs.free_clusters() != free_before {
            return Err(Error::corrupt(
                "fat32 selftest: cluster free count not restored",
            ));
        }
        crate::report!("fs.chain", "ok");
        crate::report!("fs.io", "ok");

        // ---- Read-only file rules ----------------------------------------
        expect_invalid(
            fs.open("/RO.TXT", OpenFlags::WRITE_ONLY),
            "fat32 selftest: readonly file opened for writing",
        )?;
        expect_invalid(
            fs.unlink("/RO.TXT"),
            "fat32 selftest: readonly file unlinked",
        )?;
        let h = fs.open("/RO.TXT", OpenFlags::READ_ONLY)?;
        let mut rb = [0u8; 2];
        if fs.read(h, 0, &mut rb)? != 2 || &rb != b"ro" {
            return Err(Error::corrupt("fat32 selftest: readonly file read wrong"));
        }
        fs.close(h)?;

        // ---- mkdir / nested paths / directory chain growth --------------
        fs.mkdir("/NEW")?;
        fs.mkdir("/NEW/SUB2")?;
        if fs.stat("/NEW/SUB2")?.kind != FileKind::Directory {
            return Err(Error::corrupt("fat32 selftest: nested mkdir wrong"));
        }
        let h = fs.open("/NEW/SUB2/A.TXT", OpenFlags::CREATE_TRUNCATE)?;
        fs.write(h, 0, b"nested")?;
        fs.close(h)?;
        let h = fs.open("/NEW/SUB2/A.TXT", OpenFlags::READ_ONLY)?;
        let mut nb = [0u8; 6];
        if fs.read(h, 0, &mut nb)? != 6 || &nb != b"nested" {
            return Err(Error::corrupt("fat32 selftest: nested file readback wrong"));
        }
        fs.close(h)?;
        fs.unlink("/NEW/SUB2/A.TXT")?;

        fs.mkdir("/MANY")?;
        for i in 0..18 {
            let name = alloc::format!("/MANY/F{}.TXT", i);
            let h = fs.open(&name, OpenFlags::CREATE)?;
            fs.write(h, 0, b"x")?;
            fs.close(h)?;
        }
        let mut many = Vec::new();
        if fs.readdir("/MANY", &mut many)? != 18 {
            return Err(Error::corrupt(
                "fat32 selftest: grown directory readdir wrong",
            ));
        }
        fs.unlink("/MANY/F0.TXT")?;
        fs.unlink("/MANY/F17.TXT")?;
        let mut many = Vec::new();
        if fs.readdir("/MANY", &mut many)? != 16 {
            return Err(Error::corrupt("fat32 selftest: readdir after unlink wrong"));
        }
        expect_missing(
            fs.lookup("/MANY/F0.TXT"),
            "fat32 selftest: deleted entry still visible",
        )?;
        // Force a numeric alias collision, a UTF-16 surrogate pair, and
        // a 20-record name crossing a cluster boundary.
        fs.mkdir("/\u{6587}\u{6863}")?;
        let dir = "/\u{6587}\u{6863}";
        let h = fs.open("/\u{6587}\u{6863}/LONGFI~1.TXT", OpenFlags::CREATE)?;
        fs.close(h)?;
        let path = "/\u{6587}\u{6863}/Long file \u{4e2d}\u{6587}\u{1f40d}.txt";
        let alias = "/\u{6587}\u{6863}/LONGFI~2.TXT";
        let h = fs.open(path, OpenFlags::CREATE_TRUNCATE)?;
        fs.write(h, 0, b"long")?;
        fs.close(h)?;
        assert_eq!(fs.stat(path)?.inode, fs.stat(alias)?.inode);
        assert_eq!(
            fs.stat("/\u{6587}\u{6863}/LONG FILE \u{4e2d}\u{6587}\u{1f40d}.TXT")?
                .size,
            4
        );
        let max_name = alloc::format!("{dir}/{}", "x".repeat(255));
        let h = fs.open(&max_name, OpenFlags::CREATE)?;
        fs.close(h)?;
        let h = fs.open("/\u{6587}\u{6863}/MiXeD.Rs", OpenFlags::CREATE)?;
        fs.close(h)?;
        crate::report!("fs.dir", "ok");

        // ---- Flush + remount persistence ---------------------------------
        let h = fs.open("/PERSIST.TXT", OpenFlags::CREATE_TRUNCATE)?;
        fs.write(h, 0, PERSIST_CONTENT)?;
        fs.close(h)?;
        fs.flush()?;
        let disk = fs.into_inner();
        let mut fs2 = Fat32::new(disk)?;
        let h = fs2.open("/PERSIST.TXT", OpenFlags::READ_ONLY)?;
        let mut pb = [0u8; 32];
        let n = fs2.read(h, 0, &mut pb[..PERSIST_CONTENT.len()])?;
        fs2.close(h)?;
        if n != PERSIST_CONTENT.len() || &pb[..n] != PERSIST_CONTENT {
            return Err(Error::corrupt("fat32 selftest: remount readback wrong"));
        }
        let mut names = Vec::new();
        assert_eq!(fs2.readdir(dir, &mut names)?, 4);
        assert!(names
            .iter()
            .any(|e| e.name == "Long file \u{4e2d}\u{6587}\u{1f40d}.txt"));
        assert!(names.iter().any(|e| e.name == "MiXeD.Rs"));
        assert!(names.iter().any(|e| e.name.len() == 255));
        let h = fs2.open(alias, OpenFlags::READ_ONLY)?;
        let mut text = [0; 4];
        assert_eq!(fs2.read(h, 0, &mut text)?, 4);
        assert_eq!(&text, b"long");
        fs2.close(h)?;
        fs2.unlink(alias)?;
        assert!(fs2.stat(path).is_err());
        fs2.unlink(&max_name)?;
        assert!(fs2.stat("/\u{6587}\u{6863}/MiXeD.Rs").is_ok());
        crate::report!("fs.lfn", "ok");
        crate::report!("fs.vfs", "ok");
        crate::report!("fs.selftest", "ok");
        crate::kprintln!(
            "[kernel] fat32: ok (BPB validation, cluster chain alloc/free, 8.3 dirs, multi-cluster write, truncate, mkdir, unlink, flush/remount)"
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Disk self-test: mount the first FAT32 partition of block device 0
// ---------------------------------------------------------------------------

mod disk_impl {
    use super::*;
    use crate::block;
    use crate::error::Kind;
    use crate::fs::block_cache::BlockCache;
    use crate::fs::partition::{self, Partition, PartitionSlice};

    struct Outcome {
        label: String,
        cluster_bytes: u32,
        clusters: u32,
        readdir_ok: bool,
        hello_ok: bool,
        subdir_ok: bool,
        write_ok: bool,
        mkdir_ok: bool,
        persist: &'static str,
        writable: bool,
    }

    struct ReadCheck {
        label: String,
        cluster_bytes: u32,
        clusters: u32,
        readdir_ok: bool,
        hello_ok: bool,
        subdir_ok: bool,
    }

    fn check_reads<D: BlockDevice>(fs: &mut Fat32<D>) -> Result<ReadCheck> {
        let label = fs.label();
        let cluster_bytes = fs.cluster_bytes();
        let clusters = fs.cluster_count();

        let mut root = Vec::new();
        let root_count = fs.readdir("/", &mut root)?;
        let has_hello = root.iter().any(|e| {
            e.name.eq_ignore_ascii_case("HELLO.TXT")
                && e.kind == FileKind::File
                && e.size == HELLO_CONTENT.len() as u64
        });
        let has_docs = root
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case("DOCS") && e.kind == FileKind::Directory);
        let readdir_ok = root_count >= 2 && has_hello && has_docs;

        let mut buf = [0u8; 64];
        let h = fs.open(HELLO_NAME, OpenFlags::READ_ONLY)?;
        let got = fs.read(h, 0, &mut buf[..HELLO_CONTENT.len()])?;
        let st = fs.stat(HELLO_NAME)?;
        fs.close(h)?;
        let hello_ok = got == HELLO_CONTENT.len()
            && &buf[..got] == HELLO_CONTENT
            && st.kind == FileKind::File
            && st.size == HELLO_CONTENT.len() as u64;

        let mut sub = Vec::new();
        fs.readdir("/DOCS", &mut sub)?;
        let has_readme = sub
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case("README.TXT") && e.kind == FileKind::File);
        let h = fs.open(README_NAME, OpenFlags::READ_ONLY)?;
        let mut rbuf = [0u8; 64];
        let rgot = fs.read(h, 0, &mut rbuf[..README_CONTENT.len()])?;
        fs.close(h)?;
        let subdir_ok =
            has_readme && rgot == README_CONTENT.len() && &rbuf[..rgot] == README_CONTENT;
        Ok(ReadCheck {
            label,
            cluster_bytes,
            clusters,
            readdir_ok,
            hello_ok,
            subdir_ok,
        })
    }

    /// True only when the mounted volume carries the SnakeOS FAT32 fixture
    /// (`HELLO.TXT` and `DOCS/README.TXT` with the expected contents). Real
    /// machines have FAT32 volumes of their own (the EFI system partition,
    /// for instance); those are not test volumes and must be left untouched.
    fn is_fixture<D: BlockDevice>(fs: &mut Fat32<D>) -> bool {
        let mut buf = [0u8; 64];
        for (name, expect) in [(HELLO_NAME, HELLO_CONTENT), (README_NAME, README_CONTENT)] {
            let h = match fs.open(name, OpenFlags::READ_ONLY) {
                Ok(h) => h,
                Err(_) => return false,
            };
            let got = fs.read(h, 0, &mut buf[..expect.len()]);
            crate::error::best_effort(fs.close(h));
            match got {
                Ok(n) if n == expect.len() && &buf[..n] == expect => {}
                _ => return false,
            }
        }
        true
    }

    fn check_fs<D: BlockDevice>(fs: &mut Fat32<D>) -> Result<Outcome> {
        let ReadCheck {
            label,
            cluster_bytes,
            clusters,
            readdir_ok,
            hello_ok,
            subdir_ok,
        } = check_reads(fs)?;
        let mut buf = [0u8; 64];

        // Multi-cluster create/write/read/overwrite/truncate/unlink.
        let mut pattern = Vec::with_capacity(1200);
        for i in 0..1200usize {
            pattern.push((i as u8).wrapping_mul(7).wrapping_add(3));
        }
        let h = fs.open("/TEST.TXT", OpenFlags::CREATE_TRUNCATE)?;
        let wrote = fs.write(h, 0, &pattern)?;
        fs.close(h)?;
        let st = fs.stat("/TEST.TXT")?;
        let h = fs.open("/TEST.TXT", OpenFlags::READ_ONLY)?;
        let mut back = vec![0u8; 1200];
        let read_back = fs.read(h, 0, &mut back)?;
        let mut mid = [0u8; 32];
        let read_mid = fs.read(h, 600, &mut mid)?;
        fs.close(h)?;
        let mut write_ok = wrote == 1200
            && st.size == 1200
            && read_back == 1200
            && back == pattern
            && read_mid == 32
            && mid[..] == pattern[600..632];
        let ht = fs.open("/TEST.TXT", OpenFlags::WRITE_TRUNCATE)?;
        fs.close(ht)?;
        if fs.stat("/TEST.TXT")?.size != 0 {
            write_ok = false;
        }
        let h = fs.open("/TEST.TXT", OpenFlags::READ_ONLY)?;
        if fs.read(h, 0, &mut buf)? != 0 {
            write_ok = false;
        }
        fs.close(h)?;
        fs.unlink("/TEST.TXT")?;
        if fs.lookup("/TEST.TXT").is_ok() {
            write_ok = false;
        }

        // mkdir + file inside it.
        let mut mkdir_ok = true;
        if fs.lookup("/TMP").is_err() {
            fs.mkdir("/TMP")?;
        }
        if fs.stat("/TMP")?.kind != FileKind::Directory {
            mkdir_ok = false;
        }
        let h = fs.open("/TMP/T.TXT", OpenFlags::CREATE_TRUNCATE)?;
        fs.write(h, 0, b"tmp")?;
        fs.close(h)?;
        let h = fs.open("/TMP/T.TXT", OpenFlags::READ_ONLY)?;
        let mut tb = [0u8; 3];
        let tn = fs.read(h, 0, &mut tb)?;
        fs.close(h)?;
        if tn != 3 || &tb != b"tmp" {
            mkdir_ok = false;
        }
        fs.unlink("/TMP/T.TXT")?;

        // Persistence marker: created on the first boot, verified afterwards.
        let mut persist = "failed";
        match fs.lookup(PERSIST_NAME) {
            Ok(st) if st.kind == FileKind::File && st.size == PERSIST_CONTENT.len() as u64 => {
                let h = fs.open(PERSIST_NAME, OpenFlags::READ_ONLY)?;
                let mut pb = [0u8; 32];
                let pn = fs.read(h, 0, &mut pb[..PERSIST_CONTENT.len()])?;
                fs.close(h)?;
                if pn == PERSIST_CONTENT.len() && &pb[..pn] == PERSIST_CONTENT {
                    persist = "ok";
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == Kind::Missing => {
                let h = fs.open(PERSIST_NAME, OpenFlags::CREATE_TRUNCATE)?;
                fs.write(h, 0, PERSIST_CONTENT)?;
                fs.close(h)?;
                fs.flush()?;
                let h = fs.open(PERSIST_NAME, OpenFlags::READ_ONLY)?;
                let mut pb = [0u8; 32];
                let pn = fs.read(h, 0, &mut pb[..PERSIST_CONTENT.len()])?;
                fs.close(h)?;
                if pn == PERSIST_CONTENT.len() && &pb[..pn] == PERSIST_CONTENT {
                    persist = "created";
                }
            }
            Err(e) => return Err(e),
        }
        fs.flush()?;
        if !readdir_ok || !hello_ok || !subdir_ok || !write_ok || !mkdir_ok || persist == "failed" {
            return Err(Error::corrupt("fat32: disk self-test failed"));
        }
        crate::kprintln!(
            "[fat32] mounted: label \"{}\", {} clusters x {} B, HELLO.TXT + DOCS/README.TXT ok, write/mkdir ok, persist {}",
            label,
            clusters,
            cluster_bytes,
            persist
        );
        Ok(Outcome {
            label,
            cluster_bytes,
            clusters,
            readdir_ok,
            hello_ok,
            subdir_ok,
            write_ok,
            mkdir_ok,
            persist,
            writable: true,
        })
    }

    /// Read-only verification for selftest builds without `disk-write`: the
    /// fixture volume is checked without writing or flushing anything.
    fn check_fs_readonly<D: BlockDevice>(fs: &mut Fat32<D>) -> Result<Outcome> {
        let r = check_reads(fs)?;
        if !r.readdir_ok || !r.hello_ok || !r.subdir_ok {
            return Err(Error::corrupt("fat32: disk self-test failed"));
        }
        crate::kprintln!(
            "[fat32] mounted: label \"{}\", {} clusters x {} B, HELLO.TXT + DOCS/README.TXT ok, write/mkdir skipped (read-only build)",
            r.label,
            r.clusters,
            r.cluster_bytes
        );
        Ok(Outcome {
            label: r.label,
            cluster_bytes: r.cluster_bytes,
            clusters: r.clusters,
            readdir_ok: r.readdir_ok,
            hello_ok: r.hello_ok,
            subdir_ok: r.subdir_ok,
            write_ok: true,
            mkdir_ok: true,
            persist: "skipped",
            writable: false,
        })
    }

    fn mount_and_check(dev: &mut dyn BlockDevice, part: &Partition) -> Result<Option<Outcome>> {
        let mut slice = PartitionSlice::new(dev, part)?;
        let cache = BlockCache::new(&mut slice, 512, 512)?;
        let mut fs = match Fat32::new(cache) {
            Ok(fs) => fs,
            Err(e) if matches!(e.kind(), Kind::Unsupported | Kind::Corrupt) => return Ok(None),
            Err(e) => return Err(e),
        };
        // Only the SnakeOS fixture volume is a test target. Any other FAT32
        // partition (a real machine's EFI system partition, for example) is
        // skipped read-only instead of failing the boot or being written to.
        if !is_fixture(&mut fs) {
            crate::kprintln!(
                "[fat32] skipping FAT32 partition #{}: not a SnakeOS test volume",
                part.index
            );
            return Ok(None);
        }
        if cfg!(feature = "disk-write") {
            Ok(Some(check_fs(&mut fs)?))
        } else {
            Ok(Some(check_fs_readonly(&mut fs)?))
        }
    }

    pub fn run() -> Result<()> {
        let devices = block::count();
        let mut outcome: Option<Outcome> = None;
        if devices > 0 {
            let first = block::id_at(0);
            outcome = first
                .and_then(|id| {
                    block::with_device(id, |dev| -> Result<Option<Outcome>> {
                        let table = match partition::probe(dev) {
                            Ok(t) => t,
                            Err(e) if e.kind() == Kind::Missing => return Ok(None),
                            Err(e) => return Err(e),
                        };
                        for part in &table.partitions {
                            if part.num_blocks < 16 {
                                continue;
                            }
                            if let Some(o) = mount_and_check(&mut *dev, part)? {
                                return Ok(Some(o));
                            }
                        }
                        Ok(None)
                    })
                })
                .transpose()?
                .flatten();
        }
        match outcome {
            Some(o) => {
                crate::report!("fs.present", "1");
                crate::report!("fs.volume", "fat32");
                crate::report!("fs.label", "{}", o.label);
                crate::report!("fs.cluster_bytes", "{}", o.cluster_bytes);
                crate::report!("fs.clusters", "{}", o.clusters);
                crate::report!(
                    "fs.readdir",
                    "{}",
                    if o.readdir_ok { "ok" } else { "failed" }
                );
                crate::report!("fs.hello", "{}", if o.hello_ok { "ok" } else { "failed" });
                crate::report!("fs.subdir", "{}", if o.subdir_ok { "ok" } else { "failed" });
                crate::report!(
                    "fs.write",
                    "{}",
                    if !o.writable {
                        "skipped"
                    } else if o.write_ok {
                        "ok"
                    } else {
                        "failed"
                    }
                );
                crate::report!(
                    "fs.mkdir",
                    "{}",
                    if !o.writable {
                        "skipped"
                    } else if o.mkdir_ok {
                        "ok"
                    } else {
                        "failed"
                    }
                );
                crate::report!("fs.persist", "{}", o.persist);
            }
            None => {
                crate::report!("fs.present", "0");
                crate::report!("fs.volume", "none");
                crate::report!("fs.label", "-");
                crate::report!("fs.cluster_bytes", "0");
                crate::report!("fs.clusters", "0");
                crate::report!("fs.readdir", "skipped");
                crate::report!("fs.hello", "skipped");
                crate::report!("fs.subdir", "skipped");
                crate::report!("fs.write", "skipped");
                crate::report!("fs.mkdir", "skipped");
                crate::report!("fs.persist", "skipped");
            }
        }
        Ok(())
    }
}

/// Exercise the FAT32 implementation on a synthetic in-memory volume.
pub fn selftest() -> Result<()> {
    selftest_impl::run()
}

/// Mount the first FAT32 partition of block device 0 and exercise it.
pub fn selftest_disk() -> Result<()> {
    disk_impl::run()
}
