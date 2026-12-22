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

/// Test volume contents shared with `tools/mkfat.py` (keep in sync).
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
/// Fixed timestamp written into new directory entries (2024-01-01 09:17:02).
const FIXED_TIME: u16 = 0x4A21;
const FIXED_DATE: u16 = 0x5821;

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
        wr16(&mut e, 14, FIXED_TIME);
        wr16(&mut e, 16, FIXED_DATE);
        wr16(&mut e, 18, FIXED_DATE);
        wr16(&mut e, 22, FIXED_TIME);
        wr16(&mut e, 24, FIXED_DATE);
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
        wr16(&mut dot, 14, FIXED_TIME);
        wr16(&mut dot, 16, FIXED_DATE);
        wr16(&mut dot, 18, FIXED_DATE);
        wr16(&mut dot, 22, FIXED_TIME);
        wr16(&mut dot, 24, FIXED_DATE);
        set_entry_cluster(&mut dot, dir_cluster);
        let mut dotdot = [0u8; 32];
        dotdot[0..8].copy_from_slice(b"..      ");
        dotdot[8..11].copy_from_slice(b"   ");
        dotdot[11] = ATTR_DIRECTORY;
        wr16(&mut dotdot, 14, FIXED_TIME);
        wr16(&mut dotdot, 16, FIXED_DATE);
        wr16(&mut dotdot, 18, FIXED_DATE);
        wr16(&mut dotdot, 22, FIXED_TIME);
        wr16(&mut dotdot, 24, FIXED_DATE);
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
}

// ---------------------------------------------------------------------------
// Self-test: synthetic FAT32 volume in memory
// ---------------------------------------------------------------------------

#[cfg(feature = "selftest")]
mod selftest_impl {
    use super::*;
    use crate::fs::block;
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
            bs[0x47..0x52].copy_from_slice(b"SNAKEOS-RS ");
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
            || fs.label() != "SNAKEOS-RS"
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
            return Err(Error::corrupt("fat32 selftest: case-insensitive stat wrong"));
        }
        if fs.stat("/")?.kind != FileKind::Directory {
            return Err(Error::corrupt("fat32 selftest: root stat wrong"));
        }
        if fs.lookup("/RO.TXT")?.readonly != true {
            return Err(Error::corrupt("fat32 selftest: readonly attribute wrong"));
        }

        let h = fs.open("/HELLO.TXT", OpenFlags::READ_ONLY)?;
        let mut buf = [0u8; 32];
        let got = fs.read(h, 0, &mut buf)?;
        if got != HELLO_CONTENT.len() || &buf[..got] != HELLO_CONTENT {
            return Err(Error::corrupt("fat32 selftest: HELLO.TXT read mismatch"));
        }
        let got = fs.read(h, 6, &mut buf)?;
        if got != HELLO_CONTENT.len() - 6 || &buf[..got] != &HELLO_CONTENT[6..] {
            return Err(Error::corrupt("fat32 selftest: offset read mismatch"));
        }
        if fs.read(h, HELLO_CONTENT.len() as u64, &mut buf)? != 0 {
            return Err(Error::corrupt("fat32 selftest: read past EOF returned data"));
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
        expect_missing(
            fs.close(h),
            "fat32 selftest: double close succeeded",
        )?;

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
            fs.open("/TOOLONGNAME.TXT", OpenFlags::CREATE),
            "fat32 selftest: invalid 8.3 create name accepted",
        )?;
        let mut tmp = Vec::new();
        expect_invalid(
            fs.readdir("/HELLO.TXT", &mut tmp),
            "fat32 selftest: readdir of file succeeded",
        )?;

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
            return Err(Error::corrupt("fat32 selftest: multi-cluster readback wrong"));
        }
        let mut mid = [0u8; 32];
        if fs.read(h, 600, &mut mid)? != 32 || &mid[..] != &data[600..632] {
            return Err(Error::corrupt("fat32 selftest: cross-cluster offset read wrong"));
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
            return Err(Error::corrupt("fat32 selftest: sparse write did not zero-fill"));
        }
        fs.close(hg)?;
        fs.unlink("/GAP.TXT")?;
        // Truncate clears the chain and the size.
        let ht = fs.open("/TEST.TXT", OpenFlags::WRITE_TRUNCATE)?;
        if fs.stat("/TEST.TXT")?.size != 0 {
            return Err(Error::corrupt("fat32 selftest: truncate did not clear size"));
        }
        if fs.read(ht, 0, &mut back)? != 0 {
            return Err(Error::corrupt("fat32 selftest: truncated file still readable"));
        }
        fs.close(ht)?;
        fs.close(h)?;
        fs.unlink("/TEST.TXT")?;
        expect_missing(
            fs.lookup("/TEST.TXT"),
            "fat32 selftest: unlinked file still visible",
        )?;
        if fs.free_clusters() != free_before {
            return Err(Error::corrupt("fat32 selftest: cluster free count not restored"));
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
            return Err(Error::corrupt("fat32 selftest: grown directory readdir wrong"));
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

#[cfg(feature = "selftest")]
mod disk_impl {
    use super::*;
    use crate::fs::block;
    use crate::fs::block_cache::BlockCache;
    use crate::error::Kind;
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
    }

    fn check_fs<D: BlockDevice>(fs: &mut Fat32<D>) -> Result<Outcome> {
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
        let subdir_ok = has_readme
            && rgot == README_CONTENT.len()
            && &rbuf[..rgot] == README_CONTENT;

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
            && &mid[..] == &pattern[600..632];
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
        Ok(Some(check_fs(&mut fs)?))
    }

    pub fn run() -> Result<()> {
        let devices = block::count();
        let mut outcome: Option<Outcome> = None;
        if devices > 0 {
            outcome = block::with_device(0, |dev| -> Result<Option<Outcome>> {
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
            .unwrap_or(Ok(None))?;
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
                crate::report!(
                    "fs.subdir",
                    "{}",
                    if o.subdir_ok { "ok" } else { "failed" }
                );
                crate::report!("fs.write", "{}", if o.write_ok { "ok" } else { "failed" });
                crate::report!("fs.mkdir", "{}", if o.mkdir_ok { "ok" } else { "failed" });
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
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    selftest_impl::run()
}

/// Mount the first FAT32 partition of block device 0 and exercise it.
#[cfg(feature = "selftest")]
pub fn selftest_disk() -> Result<()> {
    disk_impl::run()
}
