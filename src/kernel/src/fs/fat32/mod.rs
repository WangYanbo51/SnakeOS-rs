//! FAT32 filesystem (stage 6d): read/write support on top of a block cache.
//!
//! `Fat32<D>` owns a `BlockDevice` `D` (in practice a `BlockCache` over a
//! `PartitionSlice`, see `partition.rs` and `block_cache.rs`) and implements
//! the `Vfs` trait from stage 6c, so a FAT32 volume can be mounted in the VFS
//! mount table. It parses the FAT32 BPB (bytes/sector, sectors/cluster,
//! reserved sectors, FAT count/size, root cluster, FSInfo), walks and updates
//! FAT cluster chains (allocate/free, EOC/bad handling, cycle guards), reads
//! and writes 8.3 directory entries (LFN entries are skipped on read and
//! removed together with their short entry on unlink), and implements
//! `lookup/open/read/write/close/readdir/stat/mkdir/unlink` plus `flush()`
//! (writes FSInfo and flushes the device).
//!
//! Scope: 512-byte sectors, 8.3 short names (created names must be valid 8.3,
//! lookups are ASCII case-insensitive), FAT32 only (FAT12/FAT16 volumes such
//! as the ISO ESP image are rejected at mount), file size limit 4 GiB - 1.
//!
//! The in-memory self-test builds a small FAT32 volume and exercises BPB
//! validation, cluster chains, directory listing/creation/deletion, multi-
//! cluster writes, truncation, unlink, mkdir, read-only enforcement and a
//! flush + remount persistence round trip. The disk self-test mounts the
//! first FAT32 partition of block device 0 (the QEMU NVMe/SATA data disk),
//! lists the root directory, reads `HELLO.TXT` and `DOCS/README.TXT`, creates
//! and verifies a file, and checks `PERSIST.TXT` (created on the first boot,
//! verified on the next one: `fs.persist=created` -> `fs.persist=ok`).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::fs::block::BlockDevice;
use crate::error::{Error, Result};
use crate::fs::vfs::{normalize_path, DirEntry, FileHandle, FileKind, FileStat, OpenFlags, Vfs};

/// Test volume contents shared with `tools/mkfat.py` (keep in sync; verified
/// by `scripts/check_fixtures.py` during the baseline run).
#[cfg(feature = "selftest")]
pub const VOLUME_LABEL: &str = "SNAKEOS-RS";
#[cfg(feature = "selftest")]
pub const VOLUME_LABEL_11: &[u8; 11] = b"SNAKEOS-RS ";
#[cfg(feature = "selftest")]
pub const HELLO_NAME: &str = "/HELLO.TXT";
#[cfg(feature = "selftest")]
pub const HELLO_CONTENT: &[u8] = b"Hello from FAT32!\n";
#[cfg(feature = "selftest")]
pub const README_NAME: &str = "/DOCS/README.TXT";
#[cfg(feature = "selftest")]
pub const README_CONTENT: &[u8] = b"SnakeOS FAT32 test volume\n";
#[cfg(feature = "selftest")]
pub const PERSIST_NAME: &str = "/PERSIST.TXT";
#[cfg(feature = "selftest")]
pub const PERSIST_CONTENT: &[u8] = b"snakeos-fat32-persist-v1\n";

const SECTOR_SIZE: usize = 512;
const FAT_EOC: u32 = 0x0FFF_FFFF;
const FAT_EOC_MIN: u32 = 0x0FFF_FFF8;
const FAT_BAD: u32 = 0x0FFF_FFF7;
const ATTR_READ_ONLY: u8 = 0x01;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0F;
/// Timestamp written into new directory entries: the CMOS RTC wall clock,
/// with a fixed fallback when no usable RTC is present (see `task::time`).
fn entry_timestamp() -> (u16, u16) {
    crate::task::time::fat_now()
}

fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn wr16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn wr32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// Location of one 32-byte directory entry: cluster number and byte offset
/// inside that cluster.
#[derive(Clone, Copy)]
struct Slot {
    cluster: u32,
    offset: usize,
}

#[derive(Clone, Copy)]
struct OpenFile {
    id: u64,
    slot: Slot,
    readable: bool,
    writable: bool,
}

#[derive(Clone, Copy)]
struct RawEntry {
    slot: Slot,
    attr: u8,
    first_cluster: u32,
    size: u32,
}

fn entry_cluster(e: &[u8; 32]) -> u32 {
    ((rd16(e, 20) as u32) << 16) | rd16(e, 26) as u32
}

fn entry_size(e: &[u8; 32]) -> u32 {
    rd32(e, 28)
}

fn set_entry_cluster(e: &mut [u8; 32], cluster: u32) {
    wr16(e, 20, (cluster >> 16) as u16);
    wr16(e, 26, (cluster & 0xFFFF) as u16);
}

fn set_entry_size(e: &mut [u8; 32], size: u32) {
    wr32(e, 28, size);
}

fn is_eoc(v: u32) -> bool {
    v >= FAT_EOC_MIN
}

fn valid_83_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'$' | b'%'
                | b'\''
                | b'-'
                | b'_'
                | b'@'
                | b'~'
                | b'`'
                | b'!'
                | b'('
                | b')'
                | b'{'
                | b'}'
                | b'^'
                | b'#'
                | b'&'
        )
}

/// Encode an 8.3 name into padded uppercase `(base[8], ext[3])`.
fn parse_83(name: &str) -> Result<([u8; 8], [u8; 3])> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || name == "." || name == ".." {
        return Err(Error::invalid("fat32: invalid 8.3 name"));
    }
    let mut base = [b' '; 8];
    let mut ext = [b' '; 3];
    let (base_part, ext_part) = match bytes.iter().position(|&b| b == b'.') {
        Some(i) => {
            let rest = &bytes[i + 1..];
            if rest.is_empty() || rest.contains(&b'.') {
                return Err(Error::invalid("fat32: invalid 8.3 name"));
            }
            (&bytes[..i], rest)
        }
        None => (bytes, &b""[..]),
    };
    if base_part.is_empty() || base_part.len() > 8 || ext_part.len() > 3 {
        return Err(Error::invalid("fat32: invalid 8.3 name"));
    }
    for (i, &b) in base_part.iter().enumerate() {
        if !valid_83_char(b) {
            return Err(Error::invalid("fat32: invalid 8.3 name"));
        }
        base[i] = b.to_ascii_uppercase();
    }
    for (i, &b) in ext_part.iter().enumerate() {
        if !valid_83_char(b) {
            return Err(Error::invalid("fat32: invalid 8.3 name"));
        }
        ext[i] = b.to_ascii_uppercase();
    }
    Ok((base, ext))
}

/// True for the "." and ".." directory self-entries (hidden from readdir).
fn is_dot_entry(e: &[u8; 32]) -> bool {
    if e[0] != b'.' {
        return false;
    }
    let dots = if e[1] == b'.' { 2 } else { 1 };
    e[dots..8].iter().all(|&b| b == b' ')
}

/// Decode an 8.3 entry name for `readdir`/`stat` display (honouring the NT
/// lowercase flags in `NTRes`).
fn decode_display(e: &[u8; 32]) -> String {
    let nt = e[12];
    let mut base = [0u8; 8];
    base.copy_from_slice(&e[0..8]);
    if base[0] == 0x05 {
        base[0] = 0xE5;
    }
    let mut bend = 8;
    while bend > 0 && base[bend - 1] == b' ' {
        bend -= 1;
    }
    let mut s = String::new();
    for &b in &base[..bend] {
        if b == 0xE5 || b < 0x20 || b >= 0x7F {
            s.push('?');
        } else if nt & 0x08 != 0 {
            s.push((b as char).to_ascii_lowercase());
        } else {
            s.push(b as char);
        }
    }
    let mut ext = [0u8; 3];
    ext.copy_from_slice(&e[8..11]);
    let mut eend = 3;
    while eend > 0 && ext[eend - 1] == b' ' {
        eend -= 1;
    }
    if eend > 0 {
        s.push('.');
        for &b in &ext[..eend] {
            if b < 0x20 || b >= 0x7F {
                s.push('?');
            } else if nt & 0x10 != 0 {
                s.push((b as char).to_ascii_lowercase());
            } else {
                s.push(b as char);
            }
        }
    }
    s
}

/// A mounted FAT32 volume on a block device.
pub struct Fat32<D: BlockDevice> {
    dev: D,
    sectors_per_cluster: u32,
    cluster_bytes: u32,
    num_fats: u32,
    fat_sectors: u32,
    #[cfg(feature = "selftest")]
    total_sectors: u32,
    root_cluster: u32,
    fat_start_lba: u32,
    data_start_lba: u32,
    cluster_count: u32,
    fsinfo_sector: u32,
    fsinfo_valid: bool,
    free_count: u32,
    next_free: u32,
    label: [u8; 11],
    open: Vec<OpenFile>,
    next_id: u64,
}

impl<D: BlockDevice> Fat32<D> {
    /// Parse the BPB and mount the volume. Rejects non-512-byte block devices,
    /// FAT12/16 BPBs and inconsistent geometry.
    pub fn new(mut dev: D) -> Result<Self> {
        if dev.block_size() != SECTOR_SIZE {
            return Err(Error::unsupported("fat32: unsupported device block size"));
        }
        let mut bs = [0u8; SECTOR_SIZE];
        dev.read_blocks(0, &mut bs)?;
        if rd16(&bs, 0x1FE) != 0xAA55 {
            return Err(Error::corrupt("fat32: missing boot sector signature"));
        }
        let bytes_per_sector = rd16(&bs, 0x0B) as u32;
        if bytes_per_sector != SECTOR_SIZE as u32 {
            return Err(Error::unsupported("fat32: unsupported bytes per sector"));
        }
        let spc = bs[0x0D] as u32;
        if spc == 0 || spc > 128 || (spc & (spc - 1)) != 0 {
            return Err(Error::corrupt("fat32: invalid sectors per cluster"));
        }
        let reserved = rd16(&bs, 0x0E) as u32;
        if reserved == 0 {
            return Err(Error::corrupt("fat32: no reserved sectors"));
        }
        let num_fats = bs[0x10] as u32;
        if num_fats == 0 {
            return Err(Error::corrupt("fat32: no FAT copies"));
        }
        let root_entries = rd16(&bs, 0x11);
        let total16 = rd16(&bs, 0x13);
        let fat16 = rd16(&bs, 0x16);
        let total32 = rd32(&bs, 0x20);
        let fat32 = rd32(&bs, 0x24);
        if root_entries != 0 || total16 != 0 || fat16 != 0 {
            return Err(Error::unsupported("fat32: not a FAT32 BPB"));
        }
        if fat32 == 0 || total32 == 0 {
            return Err(Error::corrupt("fat32: zero FAT or volume size"));
        }
        if total32 as u64 > dev.num_blocks() {
            return Err(Error::corrupt("fat32: volume larger than device"));
        }
        let fat_area = num_fats
            .checked_mul(fat32)
            .ok_or(Error::corrupt("fat32: FAT area overflows"))?;
        let data_start = reserved
            .checked_add(fat_area)
            .ok_or(Error::corrupt("fat32: data start overflows"))?;
        if data_start >= total32 {
            return Err(Error::corrupt("fat32: no data area"));
        }
        let data_sectors = total32 - data_start;
        let cluster_count = data_sectors / spc;
        if cluster_count < 2 {
            return Err(Error::corrupt("fat32: too few clusters"));
        }
        let root_cluster = rd32(&bs, 0x2C);
        if root_cluster < 2 || root_cluster >= cluster_count + 2 {
            return Err(Error::corrupt("fat32: root cluster out of range"));
        }
        let mut label = [0u8; 11];
        label.copy_from_slice(&bs[0x47..0x52]);
        let fsinfo_raw = rd16(&bs, 0x30) as u32;
        let mut fsinfo_valid = false;
        let mut free_count = 0xFFFF_FFFFu32;
        let mut next_free = 2u32;
        if fsinfo_raw != 0 && fsinfo_raw < reserved {
            let mut fi = [0u8; SECTOR_SIZE];
            if dev.read_blocks(fsinfo_raw as u64, &mut fi).is_ok()
                && &fi[0..4] == b"RRaA"
                && &fi[484..488] == b"rrAa"
                && rd32(&fi, 508) == 0xAA55_0000
            {
                fsinfo_valid = true;
                free_count = rd32(&fi, 488);
                let nf = rd32(&fi, 492);
                if nf >= 2 && nf < cluster_count + 2 {
                    next_free = nf;
                }
            }
        }
        let mut fs = Self {
            dev,
            sectors_per_cluster: spc,
            cluster_bytes: spc * SECTOR_SIZE as u32,
            num_fats,
            fat_sectors: fat32,
            #[cfg(feature = "selftest")]
            total_sectors: total32,
            root_cluster,
            fat_start_lba: reserved,
            data_start_lba: data_start,
            cluster_count,
            fsinfo_sector: if fsinfo_valid { fsinfo_raw } else { 0 },
            fsinfo_valid,
            free_count,
            next_free,
            label,
            open: Vec::new(),
            next_id: 1,
        };
        if !fs.fsinfo_valid || fs.free_count == 0xFFFF_FFFF || fs.free_count > fs.cluster_count {
            fs.recount_free()?;
        }
        Ok(fs)
    }

    /// Scan the FAT to count free clusters and find the first free cluster.
    fn recount_free(&mut self) -> Result<()> {
        let total = self.cluster_count;
        let mut free = 0u32;
        let mut first_free = 0u32;
        for c in 2..total + 2 {
            if self.read_fat(c)? == 0 {
                free += 1;
                if first_free == 0 {
                    first_free = c;
                }
            }
        }
        self.free_count = free;
        self.next_free = if first_free == 0 { total + 2 } else { first_free };
        Ok(())
    }

    pub fn cluster_bytes(&self) -> u32 {
        self.cluster_bytes
    }

    pub fn cluster_count(&self) -> u32 {
        self.cluster_count
    }

    #[cfg(feature = "selftest")]
    pub fn total_sectors(&self) -> u32 {
        self.total_sectors
    }

    pub fn free_clusters(&self) -> u32 {
        self.free_count
    }

    pub fn label(&self) -> String {
        let mut end = self.label.len();
        while end > 0 && (self.label[end - 1] == b' ' || self.label[end - 1] == 0) {
            end -= 1;
        }
        let mut s = String::new();
        for &b in &self.label[..end] {
            if b < 0x20 || b >= 0x7F {
                s.push('?');
            } else {
                s.push(b as char);
            }
        }
        s
    }

    /// Give the underlying device back (used by the self-test to remount).
    #[cfg(feature = "selftest")]
    pub fn into_inner(self) -> D {
        self.dev
    }

    fn cluster_lba(&self, cluster: u32) -> Result<u32> {
        if cluster < 2 || cluster >= self.cluster_count + 2 {
            return Err(Error::corrupt("fat32: cluster out of range"));
        }
        Ok(self.data_start_lba + (cluster - 2) * self.sectors_per_cluster)
    }

    fn read_cluster(&mut self, cluster: u32, buf: &mut [u8]) -> Result<()> {
        if buf.len() != self.cluster_bytes as usize {
            return Err(Error::internal("fat32: cluster buffer size mismatch"));
        }
        let lba = self.cluster_lba(cluster)?;
        self.dev.read_blocks(lba as u64, buf)
    }

    fn write_cluster(&mut self, cluster: u32, buf: &[u8]) -> Result<()> {
        if buf.len() != self.cluster_bytes as usize {
            return Err(Error::internal("fat32: cluster buffer size mismatch"));
        }
        let lba = self.cluster_lba(cluster)?;
        self.dev.write_blocks(lba as u64, buf)
    }

    fn fat_entry_location(&self, cluster: u32, copy: u32) -> Result<(u32, usize)> {
        if cluster < 2 || cluster >= self.cluster_count + 2 {
            return Err(Error::corrupt("fat32: FAT index out of range"));
        }
        let byte = cluster as u64 * 4;
        let lba = self.fat_start_lba as u64
            + copy as u64 * self.fat_sectors as u64
            + byte / SECTOR_SIZE as u64;
        Ok((lba as u32, (byte % SECTOR_SIZE as u64) as usize))
    }

    fn read_fat(&mut self, cluster: u32) -> Result<u32> {
        let (lba, off) = self.fat_entry_location(cluster, 0)?;
        let mut sec = [0u8; SECTOR_SIZE];
        self.dev.read_blocks(lba as u64, &mut sec)?;
        Ok(rd32(&sec, off) & 0x0FFF_FFFF)
    }

    fn write_fat(&mut self, cluster: u32, value: u32) -> Result<()> {
        for copy in 0..self.num_fats {
            let (lba, off) = self.fat_entry_location(cluster, copy)?;
            let mut sec = [0u8; SECTOR_SIZE];
            self.dev.read_blocks(lba as u64, &mut sec)?;
            let old = rd32(&sec, off);
            wr32(&mut sec, off, (old & 0xF000_0000) | (value & 0x0FFF_FFFF));
            self.dev.write_blocks(lba as u64, &sec)?;
        }
        Ok(())
    }

    /// Collect the cluster chain starting at `first` (bounded against cycles).
    fn chain(&mut self, first: u32) -> Result<Vec<u32>> {
        if first < 2 || first >= self.cluster_count + 2 {
            return Err(Error::corrupt("fat32: bad chain start"));
        }
        let mut out = Vec::new();
        let mut c = first;
        loop {
            if c < 2 || c >= self.cluster_count + 2 {
                return Err(Error::corrupt("fat32: bad cluster in chain"));
            }
            out.push(c);
            if out.len() > self.cluster_count as usize {
                return Err(Error::corrupt("fat32: cluster chain cycle"));
            }
            let next = self.read_fat(c)?;
            if is_eoc(next) {
                break;
            }
            if next == FAT_BAD || next == 0 {
                return Err(Error::corrupt("fat32: bad cluster in chain"));
            }
            c = next;
        }
        Ok(out)
    }

    fn nth_cluster(&mut self, first: u32, idx: u64) -> Result<u32> {
        if first < 2 || first >= self.cluster_count + 2 {
            return Err(Error::corrupt("fat32: bad first cluster"));
        }
        let mut c = first;
        let mut i = 0u64;
        while i < idx {
            let next = self.read_fat(c)?;
            if is_eoc(next) {
                return Err(Error::corrupt("fat32: chain shorter than expected"));
            }
            if next == FAT_BAD || next < 2 || next >= self.cluster_count + 2 {
                return Err(Error::corrupt("fat32: bad cluster in chain"));
            }
            c = next;
            i += 1;
            if i > self.cluster_count as u64 {
                return Err(Error::corrupt("fat32: cluster chain cycle"));
            }
        }
        Ok(c)
    }

    /// Allocate one cluster (zeroed, EOC-terminated).
    fn alloc_cluster(&mut self) -> Result<u32> {
        if self.free_count == 0 {
            return Err(Error::exhausted("fat32: volume full"));
        }
        let total = self.cluster_count;
        let start = if self.next_free >= 2 && self.next_free < total + 2 {
            self.next_free
        } else {
            2
        };
        let mut found = None;
        for pass in 0..2 {
            let (from, to) = if pass == 0 { (start, total + 2) } else { (2, start) };
            for c in from..to {
                if self.read_fat(c)? == 0 {
                    found = Some(c);
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let c = found.ok_or(Error::exhausted("fat32: volume full"))?;
        self.write_fat(c, FAT_EOC)?;
        let zeros = vec![0u8; self.cluster_bytes as usize];
        self.write_cluster(c, &zeros)?;
        if self.free_count != 0xFFFF_FFFF && self.free_count > 0 {
            self.free_count -= 1;
        }
        self.next_free = if c + 1 < total + 2 { c + 1 } else { 2 };
        Ok(c)
    }

    fn free_chain(&mut self, first: u32) -> Result<()> {
        let mut c = first;
        let mut steps = 0u32;
        while c != 0 {
            if c < 2 || c >= self.cluster_count + 2 {
                return Err(Error::corrupt("fat32: bad cluster in chain"));
            }
            let next = self.read_fat(c)?;
            if next == FAT_BAD {
                return Err(Error::corrupt("fat32: bad cluster in chain"));
            }
            self.write_fat(c, 0)?;
            if self.free_count != 0xFFFF_FFFF {
                self.free_count = self.free_count.saturating_add(1);
            }
            if self.next_free >= self.cluster_count + 2 || c < self.next_free {
                self.next_free = c;
            }
            steps += 1;
            if steps > self.cluster_count + 2 {
                return Err(Error::corrupt("fat32: cluster chain cycle"));
            }
            if is_eoc(next) {
                break;
            }
            c = next;
        }
        Ok(())
    }

    fn slot_sector(&self, slot: Slot) -> Result<(u32, usize)> {
        if slot.offset >= self.cluster_bytes as usize || slot.offset % 32 != 0 {
            return Err(Error::internal("fat32: bad directory slot"));
        }
        let base = self.cluster_lba(slot.cluster)?;
        let lba = base + (slot.offset / SECTOR_SIZE) as u32;
        Ok((lba, slot.offset % SECTOR_SIZE))
    }

    fn read_slot(&mut self, slot: Slot) -> Result<[u8; 32]> {
        let (lba, off) = self.slot_sector(slot)?;
        let mut sec = [0u8; SECTOR_SIZE];
        self.dev.read_blocks(lba as u64, &mut sec)?;
        let mut e = [0u8; 32];
        e.copy_from_slice(&sec[off..off + 32]);
        Ok(e)
    }

    fn write_slot(&mut self, slot: Slot, e: &[u8; 32]) -> Result<()> {
        let (lba, off) = self.slot_sector(slot)?;
        let mut sec = [0u8; SECTOR_SIZE];
        self.dev.read_blocks(lba as u64, &mut sec)?;
        sec[off..off + 32].copy_from_slice(e);
        self.dev.write_blocks(lba as u64, &sec)?;
        Ok(())
    }

    /// Read a live (non-deleted, non-LFN, non-volume-label) directory entry.
    fn read_live_entry(&mut self, slot: Slot) -> Result<[u8; 32]> {
        let e = self.read_slot(slot)?;
        if e[0] == 0x00
            || e[0] == 0xE5
            || e[11] == ATTR_LFN
            || e[11] & ATTR_VOLUME_ID != 0
        {
            return Err(Error::missing("fat32: file was removed"));
        }
        Ok(e)
    }

    /// All entries of a directory up to the `0x00` end marker, in slot order.
    fn dir_entries_raw(&mut self, dir_cluster: u32) -> Result<Vec<(Slot, [u8; 32])>> {
        let chain = self.chain(dir_cluster)?;
        let cb = self.cluster_bytes as usize;
        let per = cb / 32;
        let mut buf = vec![0u8; cb];
        let mut out = Vec::new();
        for c in chain {
            self.read_cluster(c, &mut buf)?;
            for i in 0..per {
                let off = i * 32;
                let mut e = [0u8; 32];
                e.copy_from_slice(&buf[off..off + 32]);
                if e[0] == 0x00 {
                    return Ok(out);
                }
                out.push((Slot { cluster: c, offset: off }, e));
            }
        }
        Ok(out)
    }

    /// Find a free slot (`0x00` or `0xE5`) in a directory, extending its
    /// cluster chain by one zeroed cluster when it is full.
    fn alloc_dir_slot(&mut self, dir_cluster: u32) -> Result<Slot> {
        let chain = self.chain(dir_cluster)?;
        let cb = self.cluster_bytes as usize;
        let per = cb / 32;
        let mut buf = vec![0u8; cb];
        for &c in &chain {
            self.read_cluster(c, &mut buf)?;
            for i in 0..per {
                let b0 = buf[i * 32];
                if b0 == 0x00 || b0 == 0xE5 {
                    return Ok(Slot {
                        cluster: c,
                        offset: i * 32,
                    });
                }
            }
        }
        let last = *chain
            .last()
            .ok_or(Error::corrupt("fat32: empty directory chain"))?;
        let new = self.alloc_cluster()?;
        self.write_fat(last, new)?;
        Ok(Slot {
            cluster: new,
            offset: 0,
        })
    }

    fn create_entry(
        &mut self,
        dir_cluster: u32,
        base: &[u8; 8],
        ext: &[u8; 3],
        attr: u8,
        first_cluster: u32,
        size: u32,
    ) -> Result<Slot> {
        let slot = self.alloc_dir_slot(dir_cluster)?;
        let mut e = [0u8; 32];
        e[0..8].copy_from_slice(base);
        e[8..11].copy_from_slice(ext);
        e[11] = attr;
        let (date, time) = entry_timestamp();
        wr16(&mut e, 14, time);
        wr16(&mut e, 16, date);
        wr16(&mut e, 18, date);
        wr16(&mut e, 22, time);
        wr16(&mut e, 24, date);
        set_entry_cluster(&mut e, first_cluster);
        set_entry_size(&mut e, size);
        self.write_slot(slot, &e)?;
        Ok(slot)
    }

    /// Mark a short entry deleted and drop any LFN entries directly before it.
    fn delete_slot(&mut self, dir_cluster: u32, slot: Slot) -> Result<()> {
        let chain = self.chain(dir_cluster)?;
        let per = (self.cluster_bytes / 32) as usize;
        let mut pos = None;
        for (ci, &c) in chain.iter().enumerate() {
            if c == slot.cluster {
                let idx = slot.offset / 32;
                if idx < per {
                    pos = Some(ci * per + idx);
                }
                break;
            }
        }
        let mut p = pos.ok_or(Error::internal("fat32: slot not in directory"))?;
        let mut e = self.read_slot(slot)?;
        e[0] = 0xE5;
        self.write_slot(slot, &e)?;
        while p > 0 {
            p -= 1;
            let prev = Slot {
                cluster: chain[p / per],
                offset: (p % per) * 32,
            };
            let mut pe = self.read_slot(prev)?;
            if pe[0] == 0x00 || pe[0] == 0xE5 || pe[11] != ATTR_LFN {
                break;
            }
            pe[0] = 0xE5;
            self.write_slot(prev, &pe)?;
        }
        Ok(())
    }

    fn find_entry(&mut self, dir_cluster: u32, name: &str) -> Result<Option<RawEntry>> {
        let (want_base, want_ext) = match parse_83(name) {
            Ok(v) => v,
            // Not a valid 8.3 name: it cannot exist in our 8.3-only view.
            Err(_) => return Ok(None),
        };
        let entries = self.dir_entries_raw(dir_cluster)?;
        for (slot, e) in entries {
            if e[0] == 0xE5
                || e[0] == 0x00
                || e[11] == ATTR_LFN
                || e[11] & ATTR_VOLUME_ID != 0
            {
                continue;
            }
            let mut base = [b' '; 8];
            let mut ext = [b' '; 3];
            for i in 0..8 {
                base[i] = e[i].to_ascii_uppercase();
            }
            for i in 0..3 {
                ext[i] = e[8 + i].to_ascii_uppercase();
            }
            if base == want_base && ext == want_ext {
                return Ok(Some(RawEntry {
                    slot,
                    attr: e[11],
                    first_cluster: entry_cluster(&e),
                    size: entry_size(&e),
                }));
            }
        }
        Ok(None)
    }

    fn resolve_dir(&mut self, comps: &[&str]) -> Result<u32> {
        let mut cluster = self.root_cluster;
        for comp in comps {
            let ent = self
                .find_entry(cluster, comp)?
                .ok_or(Error::missing("fat32: no such directory"))?;
            if ent.attr & ATTR_DIRECTORY == 0 {
                return Err(Error::invalid("fat32: not a directory"));
            }
            if ent.first_cluster < 2 || ent.first_cluster >= self.cluster_count + 2 {
                return Err(Error::corrupt("fat32: directory cluster out of range"));
            }
            cluster = ent.first_cluster;
        }
        Ok(cluster)
    }

    fn resolve_parent<'a>(&mut self, comps: &[&'a str]) -> Result<(u32, &'a str)> {
        let Some((last, parents)) = comps.split_last() else {
            return Err(Error::invalid("fat32: root has no parent"));
        };
        let parent = self.resolve_dir(parents)?;
        Ok((parent, *last))
    }

    fn find_open(&self, handle: FileHandle) -> Result<usize> {
        self.open
            .iter()
            .position(|o| o.id == handle.id)
            .ok_or(Error::missing("fat32: handle not open"))
    }

    fn write_fsinfo(&mut self) -> Result<()> {
        if !self.fsinfo_valid {
            return Ok(());
        }
        let lba = self.fsinfo_sector as u64;
        let mut fi = [0u8; SECTOR_SIZE];
        self.dev.read_blocks(lba, &mut fi)?;
        if &fi[0..4] != b"RRaA" || &fi[484..488] != b"rrAa" {
            return Ok(());
        }
        wr32(&mut fi, 488, self.free_count);
        let next = if self.next_free >= 2 && self.next_free < self.cluster_count + 2 {
            self.next_free
        } else {
            0xFFFF_FFFF
        };
        wr32(&mut fi, 492, next);
        self.dev.write_blocks(lba, &fi)?;
        Ok(())
    }

    /// Write FSInfo back and flush the underlying device (through the cache).
    pub fn flush(&mut self) -> Result<()> {
        self.write_fsinfo()?;
        self.dev.flush()
    }
}

impl<D: BlockDevice> Vfs for Fat32<D> {
    fn lookup(&mut self, path: &str) -> Result<FileStat> {
        self.stat(path)
    }

    fn open(&mut self, path: &str, flags: OpenFlags) -> Result<FileHandle> {
        if !flags.read && !flags.write {
            return Err(Error::invalid("open: neither read nor write requested"));
        }
        let norm = normalize_path(path)?;
        if norm == "/" {
            return Err(Error::invalid("open: is a directory"));
        }
        let comps: Vec<&str> = norm[1..].split('/').collect();
        let (parent, name) = self.resolve_parent(&comps)?;
        let slot = match self.find_entry(parent, name)? {
            Some(ent) => {
                if ent.attr & ATTR_DIRECTORY != 0 {
                    return Err(Error::invalid("open: is a directory"));
                }
                if flags.write && ent.attr & ATTR_READ_ONLY != 0 {
                    return Err(Error::invalid("open: file is read-only"));
                }
                if flags.truncate {
                    if !flags.write {
                        return Err(Error::invalid("open: truncate requires write access"));
                    }
                    if ent.first_cluster != 0 {
                        self.free_chain(ent.first_cluster)?;
                    }
                    let mut e = self.read_slot(ent.slot)?;
                    set_entry_cluster(&mut e, 0);
                    set_entry_size(&mut e, 0);
                    self.write_slot(ent.slot, &e)?;
                }
                ent.slot
            }
            None => {
                if !flags.create {
                    return Err(Error::missing("open: no such file"));
                }
                let (base, ext) = parse_83(name)?;
                self.create_entry(parent, &base, &ext, ATTR_ARCHIVE, 0, 0)?
            }
        };
        let id = self.next_id;
        self.next_id += 1;
        self.open.push(OpenFile {
            id,
            slot,
            readable: flags.read,
            writable: flags.write,
        });
        Ok(FileHandle { mount: 0, id })
    }

    fn read(&mut self, handle: FileHandle, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let idx = self.find_open(handle)?;
        let of = self.open[idx];
        if !of.readable {
            return Err(Error::invalid("read: handle is not readable"));
        }
        let e = self.read_live_entry(of.slot)?;
        if e[11] & ATTR_DIRECTORY != 0 {
            return Err(Error::invalid("read: not a regular file"));
        }
        let size = entry_size(&e) as u64;
        if offset >= size {
            return Ok(0);
        }
        let n = core::cmp::min(buf.len() as u64, size - offset) as usize;
        let first = entry_cluster(&e);
        if first == 0 {
            return Err(Error::corrupt("fat32: non-empty file has no cluster"));
        }
        let cb = self.cluster_bytes as u64;
        let mut cluster = self.nth_cluster(first, offset / cb)?;
        let mut within = (offset % cb) as usize;
        let mut done = 0usize;
        let mut scratch = vec![0u8; self.cluster_bytes as usize];
        while done < n {
            self.read_cluster(cluster, &mut scratch)?;
            let take = core::cmp::min(n - done, self.cluster_bytes as usize - within);
            buf[done..done + take].copy_from_slice(&scratch[within..within + take]);
            done += take;
            within = 0;
            if done < n {
                let next = self.read_fat(cluster)?;
                if is_eoc(next) {
                    return Err(Error::corrupt("fat32: chain shorter than file size"));
                }
                if next == FAT_BAD || next < 2 || next >= self.cluster_count + 2 {
                    return Err(Error::corrupt("fat32: bad cluster in chain"));
                }
                cluster = next;
            }
        }
        Ok(n)
    }

    fn write(&mut self, handle: FileHandle, offset: u64, buf: &[u8]) -> Result<usize> {
        let idx = self.find_open(handle)?;
        let of = self.open[idx];
        if !of.writable {
            return Err(Error::invalid("write: handle is not writable"));
        }
        let mut e = self.read_live_entry(of.slot)?;
        if e[11] & ATTR_DIRECTORY != 0 {
            return Err(Error::invalid("write: not a regular file"));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let old_size = entry_size(&e) as u64;
        let old_first = entry_cluster(&e);
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(Error::invalid("write: offset overflow"))?;
        if end > 0xFFFF_FFFF {
            return Err(Error::invalid("fat32: file size limit exceeded"));
        }
        let cb = self.cluster_bytes as u64;
        let last_idx = (end - 1) / cb;
        let mut first = old_first;
        if first == 0 {
            first = self.alloc_cluster()?;
        }
        // Make sure the chain covers every cluster up to `last_idx`.
        let mut c = first;
        for _ in 0..last_idx {
            let next = self.read_fat(c)?;
            if is_eoc(next) {
                let new = self.alloc_cluster()?;
                self.write_fat(c, new)?;
                c = new;
            } else {
                if next == FAT_BAD || next < 2 || next >= self.cluster_count + 2 {
                    return Err(Error::corrupt("fat32: bad cluster in chain"));
                }
                c = next;
            }
        }
        // Write the data, read-modify-writing partial clusters.
        let mut cluster = self.nth_cluster(first, offset / cb)?;
        let mut pos = offset;
        let mut done = 0usize;
        let mut scratch = vec![0u8; self.cluster_bytes as usize];
        while done < buf.len() {
            let within = (pos % cb) as usize;
            let take = core::cmp::min(buf.len() - done, cb as usize - within);
            self.read_cluster(cluster, &mut scratch)?;
            scratch[within..within + take].copy_from_slice(&buf[done..done + take]);
            self.write_cluster(cluster, &scratch)?;
            done += take;
            pos += take as u64;
            if done < buf.len() {
                let next = self.read_fat(cluster)?;
                if is_eoc(next) {
                    return Err(Error::corrupt("fat32: chain shorter than expected"));
                }
                if next == FAT_BAD || next < 2 || next >= self.cluster_count + 2 {
                    return Err(Error::corrupt("fat32: bad cluster in chain"));
                }
                cluster = next;
            }
        }
        let new_size = core::cmp::max(old_size, end) as u32;
        set_entry_cluster(&mut e, first);
        set_entry_size(&mut e, new_size);
        self.write_slot(of.slot, &e)?;
        Ok(buf.len())
    }

    fn close(&mut self, handle: FileHandle) -> Result<()> {
        let idx = self.find_open(handle)?;
        self.open.remove(idx);
        Ok(())
    }

    fn readdir(&mut self, path: &str, out: &mut Vec<DirEntry>) -> Result<usize> {
        let norm = normalize_path(path)?;
        let cluster = if norm == "/" {
            self.root_cluster
        } else {
            let comps: Vec<&str> = norm[1..].split('/').collect();
            self.resolve_dir(&comps)?
        };
        let entries = self.dir_entries_raw(cluster)?;
        let mut count = 0;
        for (_, e) in entries {
            if e[0] == 0xE5
                || e[0] == 0x00
                || e[11] == ATTR_LFN
                || e[11] & ATTR_VOLUME_ID != 0
                || is_dot_entry(&e)
            {
                continue;
            }
            let is_dir = e[11] & ATTR_DIRECTORY != 0;
            out.push(DirEntry {
                name: decode_display(&e),
                kind: if is_dir {
                    FileKind::Directory
                } else {
                    FileKind::File
                },
                size: if is_dir { 0 } else { entry_size(&e) as u64 },
            });
            count += 1;
        }
        Ok(count)
    }

    fn stat(&mut self, path: &str) -> Result<FileStat> {
        let norm = normalize_path(path)?;
        if norm == "/" {
            return Ok(FileStat {
                size: 0,
                kind: FileKind::Directory,
                readonly: false,
            });
        }
        let comps: Vec<&str> = norm[1..].split('/').collect();
        let (parent, name) = self.resolve_parent(&comps)?;
        let ent = self
            .find_entry(parent, name)?
            .ok_or(Error::missing("fat32: no such file or directory"))?;
        let is_dir = ent.attr & ATTR_DIRECTORY != 0;
        Ok(FileStat {
            size: if is_dir { 0 } else { ent.size as u64 },
            kind: if is_dir {
                FileKind::Directory
            } else {
                FileKind::File
            },
            readonly: ent.attr & ATTR_READ_ONLY != 0,
        })
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        let norm = normalize_path(path)?;
        if norm == "/" {
            return Err(Error::conflict("mkdir: already exists"));
        }
        let comps: Vec<&str> = norm[1..].split('/').collect();
        let (parent, name) = self.resolve_parent(&comps)?;
        if self.find_entry(parent, name)?.is_some() {
            return Err(Error::conflict("mkdir: already exists"));
        }
        let (base, ext) = parse_83(name)?;
        let dir_cluster = self.alloc_cluster()?;
        let mut buf = vec![0u8; self.cluster_bytes as usize];
        // "." points at the new directory; ".." at the parent (0 for root).
        let mut dot = [0u8; 32];
        dot[0..8].copy_from_slice(b".       ");
        dot[8..11].copy_from_slice(b"   ");
        dot[11] = ATTR_DIRECTORY;
        let (date, time) = entry_timestamp();
        wr16(&mut dot, 14, time);
        wr16(&mut dot, 16, date);
        wr16(&mut dot, 18, date);
        wr16(&mut dot, 22, time);
        wr16(&mut dot, 24, date);
        set_entry_cluster(&mut dot, dir_cluster);
        let mut dotdot = [0u8; 32];
        dotdot[0..8].copy_from_slice(b"..      ");
        dotdot[8..11].copy_from_slice(b"   ");
        dotdot[11] = ATTR_DIRECTORY;
        wr16(&mut dotdot, 14, time);
        wr16(&mut dotdot, 16, date);
        wr16(&mut dotdot, 18, date);
        wr16(&mut dotdot, 22, time);
        wr16(&mut dotdot, 24, date);
        set_entry_cluster(
            &mut dotdot,
            if parent == self.root_cluster { 0 } else { parent },
        );
        buf[0..32].copy_from_slice(&dot);
        buf[32..64].copy_from_slice(&dotdot);
        self.write_cluster(dir_cluster, &buf)?;
        match self.create_entry(parent, &base, &ext, ATTR_DIRECTORY, dir_cluster, 0) {
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = self.free_chain(dir_cluster);
                Err(e)
            }
        }
    }

    fn unlink(&mut self, path: &str) -> Result<()> {
        let norm = normalize_path(path)?;
        if norm == "/" {
            return Err(Error::invalid("unlink: cannot remove root"));
        }
        let comps: Vec<&str> = norm[1..].split('/').collect();
        let (parent, name) = self.resolve_parent(&comps)?;
        let ent = self
            .find_entry(parent, name)?
            .ok_or(Error::missing("unlink: no such file"))?;
        if ent.attr & ATTR_DIRECTORY != 0 {
            return Err(Error::invalid("unlink: is a directory"));
        }
        if ent.attr & ATTR_READ_ONLY != 0 {
            return Err(Error::invalid("unlink: file is read-only"));
        }
        if ent.first_cluster != 0 {
            self.free_chain(ent.first_cluster)?;
        }
        self.delete_slot(parent, ent.slot)?;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Fat32::flush(self)
    }

    fn free_clusters(&self) -> Option<u32> {
        Some(Fat32::free_clusters(self))
    }
}

#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "selftest")]
pub use selftest::{selftest, selftest_disk};
