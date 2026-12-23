//! Partition tables (stage 6c): MBR + GPT parsing and partition slices.
//!
//! `probe()` reads LBA 0 of a 512-byte-sector block device. A valid MBR
//! signature (`0x55AA`) leads to either classic MBR partition entries
//! (types `0x0B`/`0x0C` are marked FAT32) or, when a protective `0xEE` entry
//! is present, to the GPT header at LBA 1 (header CRC32 and entry-array CRC32
//! verified, basic-data GUID recognised, UTF-16LE name decoded).
//!
//! A partition is wrapped as a `BlockDevice` slice (`PartitionSlice`) that
//! translates logical block numbers by `start_lba` and validates requests
//! against the partition length, so block caches and filesystems can sit on
//! top of a partition exactly like on a whole disk.
//!
//! The self-test builds synthetic MBR and GPT disks in memory, checks both
//! parsers (including CRC rejection) and exercises read/write through a
//! partition slice.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::fs::block::{self, BlockDevice};
use crate::error::{Error, Result};
use crate::kprintln;
use crate::task::sync::Mutex;

/// Sector size required by the partition layer (bytes).
pub const SECTOR_SIZE: usize = 512;

const MBR_ENTRY_OFFSET: usize = 446;
const MBR_ENTRY_SIZE: usize = 16;
const MBR_SIGNATURE_OFFSET: usize = 510;
const MBR_SIGNATURE: u16 = 0xAA55;

/// MBR partition types.
pub const MBR_TYPE_FAT32: u8 = 0x0B;
pub const MBR_TYPE_FAT32_LBA: u8 = 0x0C;
pub const MBR_TYPE_GPT_PROTECTIVE: u8 = 0xEE;

/// Extended-partition container types (CHS/LBA/Linux).
const MBR_TYPE_EXTENDED: [u8; 3] = [0x05, 0x0F, 0x85];
/// Maximum EBR chain depth walked for logical partitions.
const MAX_EBR_CHAIN: usize = 32;

fn mbr_kind(ptype: u8) -> PartitionKind {
    match ptype {
        MBR_TYPE_FAT32 | MBR_TYPE_FAT32_LBA => PartitionKind::Fat32,
        _ => PartitionKind::Other,
    }
}

/// GPT partition type GUID for "basic data" (the generic data partition that
/// FAT32/exFAT/NTFS live in). On-disk layout is mixed-endian (first three
/// fields little-endian).
pub const GPT_BASIC_DATA: [u8; 16] = [
    0xA2, 0xD0, 0xA0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

const GPT_HEADER_SIZE_MIN: usize = 92;
const GPT_ENTRY_SIZE_MIN: usize = 128;
const GPT_MAX_ENTRIES: u32 = 1024;
const GPT_MAX_TABLE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Mbr,
    Gpt,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PartitionKind {
    /// MBR type 0x0B/0x0C (FAT32).
    Fat32,
    /// GPT basic data partition GUID.
    BasicData,
    /// Any other non-empty partition.
    Other,
}

#[derive(Clone)]
pub struct Partition {
    /// 1-based slot number in the table.
    pub index: usize,
    pub kind: PartitionKind,
    /// MBR type byte (0 for GPT entries).
    #[allow(dead_code)]
    pub mbr_type: u8,
    #[allow(dead_code)]
    pub bootable: bool,
    pub start_lba: u64,
    pub num_blocks: u64,
    /// GPT partition name (empty for MBR).
    pub name: String,
}

#[derive(Clone)]
pub struct PartitionTable {
    pub scheme: Scheme,
    pub partitions: Vec<Partition>,
    #[allow(dead_code)]
    pub disk_guid: Option<[u8; 16]>,
}

/// Standard CRC-32 (IEEE 802.3, reflected, poly 0xEDB88320) used by GPT.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn rd_u16(p: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([p[off], p[off + 1]])
}

fn rd_u32(p: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([p[off], p[off + 1], p[off + 2], p[off + 3]])
}

fn rd_u64(p: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&p[off..off + 8]);
    u64::from_le_bytes(b)
}

fn gpt_name(bytes: &[u8]) -> String {
    let mut s = String::new();
    for chunk in bytes.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        s.push(if (0x20..0x7F).contains(&u) { u as u8 as char } else { '?' });
    }
    while s.ends_with(' ') {
        s.pop();
    }
    s
}

/// Parse the partition table of `dev` (512-byte blocks). Returns
/// `Error::missing` when LBA 0 carries no MBR signature.
pub fn probe(dev: &mut dyn BlockDevice) -> Result<PartitionTable> {
    if dev.block_size() != SECTOR_SIZE {
        return Err(Error::unsupported("partition: unsupported block size"));
    }
    if dev.num_blocks() == 0 {
        return Err(Error::corrupt("partition: empty device"));
    }
    let mut mbr = [0u8; SECTOR_SIZE];
    dev.read_blocks(0, &mut mbr)?;
    if rd_u16(&mbr, MBR_SIGNATURE_OFFSET) != MBR_SIGNATURE {
        return Err(Error::missing("partition: no MBR signature"));
    }
    let mut protective = false;
    for i in 0..4 {
        let off = MBR_ENTRY_OFFSET + i * MBR_ENTRY_SIZE;
        if mbr[off + 4] == MBR_TYPE_GPT_PROTECTIVE {
            protective = true;
        }
    }
    if protective {
        parse_gpt(dev)
    } else {
        parse_mbr(dev, &mbr)
    }
}

/// Parse the four primary MBR entries plus the bounded EBR chain of an
/// extended partition (types 0x05/0x0F/0x85). A single entry that overflows or
/// lies outside the disk is skipped with a log line instead of failing the
/// whole disk; logical partitions are numbered from 5.
fn parse_mbr(dev: &mut dyn BlockDevice, mbr: &[u8; SECTOR_SIZE]) -> Result<PartitionTable> {
    let total = dev.num_blocks();
    let mut partitions = Vec::new();
    let mut next_logical_index = 5usize;
    for i in 0..4 {
        let off = MBR_ENTRY_OFFSET + i * MBR_ENTRY_SIZE;
        let status = mbr[off];
        let ptype = mbr[off + 4];
        let start = rd_u32(mbr, off + 8) as u64;
        let count = rd_u32(mbr, off + 12) as u64;
        if ptype == 0 {
            continue;
        }
        if MBR_TYPE_EXTENDED.contains(&ptype) {
            if start == 0 || start >= total {
                kprintln!(
                    "[storage] partition: extended container #{} outside disk, skipped",
                    i + 1
                );
                continue;
            }
            let base = start;
            let mut ebr_lba = base;
            let mut seen = [0u64; MAX_EBR_CHAIN];
            let mut seen_len = 0usize;
            for _ in 0..MAX_EBR_CHAIN {
                if seen[..seen_len].contains(&ebr_lba) {
                    kprintln!(
                        "[storage] partition: EBR chain loops at LBA {}, stopped",
                        ebr_lba
                    );
                    break;
                }
                seen[seen_len] = ebr_lba;
                seen_len += 1;
                let mut ebr = [0u8; SECTOR_SIZE];
                if dev.read_blocks(ebr_lba, &mut ebr).is_err()
                    || rd_u16(&ebr, MBR_SIGNATURE_OFFSET) != MBR_SIGNATURE
                {
                    break;
                }
                let ltype = ebr[MBR_ENTRY_OFFSET + 4];
                let rel_start = rd_u32(&ebr, MBR_ENTRY_OFFSET + 8) as u64;
                let rel_count = rd_u32(&ebr, MBR_ENTRY_OFFSET + 12) as u64;
                if ltype != 0 && rel_count != 0 {
                    // The first EBR entry's start is relative to the EBR
                    // itself; the second entry's start is relative to the
                    // extended container base (handled below).
                    let lstart = ebr_lba.checked_add(rel_start);
                    let lend = lstart.and_then(|s| s.checked_add(rel_count));
                    match (lstart, lend) {
                        (Some(s), Some(e)) if s != 0 && e <= total => {
                            partitions.push(Partition {
                                index: next_logical_index,
                                kind: mbr_kind(ltype),
                                mbr_type: ltype,
                                bootable: ebr[MBR_ENTRY_OFFSET] & 0x80 != 0,
                                start_lba: s,
                                num_blocks: rel_count,
                                name: String::new(),
                            });
                            next_logical_index += 1;
                        }
                        _ => kprintln!(
                            "[storage] partition: logical entry in EBR at LBA {} outside disk, skipped",
                            ebr_lba
                        ),
                    }
                }
                let next_off = MBR_ENTRY_OFFSET + MBR_ENTRY_SIZE;
                let next_type = ebr[next_off + 4];
                let next_rel = rd_u32(&ebr, next_off + 8) as u64;
                if next_type == 0 || next_rel == 0 {
                    break;
                }
                match base.checked_add(next_rel) {
                    Some(n) if n < total => ebr_lba = n,
                    _ => {
                        kprintln!("[storage] partition: next EBR outside disk, stopped");
                        break;
                    }
                }
            }
            continue;
        }
        if count == 0 {
            continue;
        }
        let end = start.checked_add(count);
        match end {
            Some(e) if start != 0 && e <= total => {}
            _ => {
                kprintln!(
                    "[storage] partition: MBR entry #{} outside disk, skipped",
                    i + 1
                );
                continue;
            }
        }
        partitions.push(Partition {
            index: i + 1,
            kind: mbr_kind(ptype),
            mbr_type: ptype,
            bootable: status & 0x80 != 0,
            start_lba: start,
            num_blocks: count,
            name: String::new(),
        });
    }
    Ok(PartitionTable {
        scheme: Scheme::Mbr,
        partitions,
        disk_guid: None,
    })
}

fn parse_gpt(dev: &mut dyn BlockDevice) -> Result<PartitionTable> {
    let total = dev.num_blocks();
    if total < 3 {
        return Err(Error::corrupt("partition: disk too small for GPT"));
    }
    let mut hdr = [0u8; SECTOR_SIZE];
    dev.read_blocks(1, &mut hdr)?;
    if &hdr[0..8] != b"EFI PART" {
        return Err(Error::corrupt("partition: missing GPT header signature"));
    }
    let revision = rd_u32(&hdr, 8);
    let header_size = rd_u32(&hdr, 12) as usize;
    let header_crc = rd_u32(&hdr, 16);
    if !(GPT_HEADER_SIZE_MIN..=SECTOR_SIZE).contains(&header_size) {
        return Err(Error::corrupt("partition: bad GPT header size"));
    }
    let mut copy = [0u8; SECTOR_SIZE];
    copy[..header_size].copy_from_slice(&hdr[..header_size]);
    copy[16..20].fill(0);
    if crc32(&copy[..header_size]) != header_crc {
        return Err(Error::corrupt("partition: GPT header CRC mismatch"));
    }
    if (revision >> 16) != 1 {
        return Err(Error::unsupported("partition: unsupported GPT revision"));
    }
    let current_lba = rd_u64(&hdr, 24);
    if current_lba != 1 {
        return Err(Error::corrupt("partition: GPT header not at LBA 1"));
    }
    let first_usable = rd_u64(&hdr, 40);
    let last_usable = rd_u64(&hdr, 48);
    let entry_lba = rd_u64(&hdr, 72);
    let num_entries = rd_u32(&hdr, 80);
    let entry_size = rd_u32(&hdr, 84) as usize;
    let entries_crc = rd_u32(&hdr, 88);
    if num_entries == 0 || num_entries > GPT_MAX_ENTRIES {
        return Err(Error::corrupt("partition: bad GPT entry count"));
    }
    if !(GPT_ENTRY_SIZE_MIN..=SECTOR_SIZE).contains(&entry_size) || entry_size % 8 != 0 {
        return Err(Error::corrupt("partition: bad GPT entry size"));
    }
    let bytes = (num_entries as usize)
        .checked_mul(entry_size)
        .ok_or(Error::corrupt("partition: GPT entry table too large"))?;
    if bytes > GPT_MAX_TABLE_BYTES {
        return Err(Error::corrupt("partition: GPT entry table too large"));
    }
    let sectors = bytes.div_ceil(SECTOR_SIZE);
    let mut raw = vec![0u8; sectors * SECTOR_SIZE];
    dev.read_blocks(entry_lba, &mut raw)?;
    if crc32(&raw[..bytes]) != entries_crc {
        return Err(Error::corrupt("partition: GPT entry array CRC mismatch"));
    }

    let mut partitions = Vec::new();
    for i in 0..num_entries as usize {
        let e = &raw[i * entry_size..i * entry_size + GPT_ENTRY_SIZE_MIN];
        let type_guid = &e[0..16];
        if type_guid.iter().all(|&b| b == 0) {
            continue;
        }
        let first = rd_u64(e, 32);
        let last = rd_u64(e, 40);
        if last < first {
            return Err(Error::corrupt("partition: GPT entry has last < first"));
        }
        if first < first_usable || last > last_usable || last >= total {
            return Err(Error::corrupt("partition: GPT entry outside usable range"));
        }
        let kind = if type_guid == GPT_BASIC_DATA {
            PartitionKind::BasicData
        } else {
            PartitionKind::Other
        };
        partitions.push(Partition {
            index: i + 1,
            kind,
            mbr_type: 0,
            bootable: false,
            start_lba: first,
            num_blocks: last - first + 1,
            name: gpt_name(&e[56..128]),
        });
    }
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&hdr[56..72]);
    Ok(PartitionTable {
        scheme: Scheme::Gpt,
        partitions,
        disk_guid: Some(guid),
    })
}

/// A `BlockDevice` view of one partition: LBAs are offset by `start_lba`
/// and bounds-checked against the partition length.
#[cfg(feature = "selftest")]
pub struct PartitionSlice<'a> {
    parent: &'a mut dyn BlockDevice,
    start_lba: u64,
    num_blocks: u64,
    block_size: usize,
}

#[cfg(feature = "selftest")]
impl<'a> PartitionSlice<'a> {
    pub fn new(parent: &'a mut dyn BlockDevice, part: &Partition) -> Result<Self> {
        let block_size = parent.block_size();
        let total = parent.num_blocks();
        let end = part
            .start_lba
            .checked_add(part.num_blocks)
            .ok_or(Error::corrupt("partition: slice overflows"))?;
        if part.num_blocks == 0 || part.start_lba == 0 || end > total {
            return Err(Error::invalid("partition: slice outside device"));
        }
        Ok(Self {
            parent,
            start_lba: part.start_lba,
            num_blocks: part.num_blocks,
            block_size,
        })
    }

    pub fn start_lba(&self) -> u64 {
        self.start_lba
    }
}

#[cfg(feature = "selftest")]
impl BlockDevice for PartitionSlice<'_> {
    fn name(&self) -> &'static str {
        "part"
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    fn num_blocks(&self) -> u64 {
        self.num_blocks
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        block::validate_range(self.block_size, self.num_blocks, lba, buf.len())?;
        self.parent.read_blocks(self.start_lba + lba, buf)
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
        block::validate_range(self.block_size, self.num_blocks, lba, buf.len())?;
        self.parent.write_blocks(self.start_lba + lba, buf)
    }

    fn flush(&mut self) -> Result<()> {
        self.parent.flush()
    }
}

/// Human-readable partition table scheme name (logs / `[report]` values).
pub fn scheme_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Mbr => "mbr",
        Scheme::Gpt => "gpt",
    }
}

/// Human-readable partition kind name (logs / `[report]` values).
pub fn kind_name(kind: PartitionKind) -> &'static str {
    match kind {
        PartitionKind::Fat32 => "fat32",
        PartitionKind::BasicData => "basic-data",
        PartitionKind::Other => "other",
    }
}

/// Partition tables captured by the last `probe_all` scan, indexed by block
/// device index, so later users (the runtime filesystem) reuse the scan
/// instead of re-reading LBA 0 of every disk.
static PROBED: Mutex<Vec<Option<PartitionTable>>> = Mutex::new(Vec::new());

/// Cached partition table of block device `index` from the last `probe_all`
/// scan (`None` when the device had no table or was not scanned).
pub fn cached_table(index: usize) -> Option<PartitionTable> {
    PROBED.lock().get(index).and_then(|t| t.clone())
}

/// Probe every registered block device for a partition table (runs after the
/// storage drivers have registered their devices).
///
/// Every device gets a `[storage]` log line. Fixed `[report]` keys describe
/// device 0, which is the only data disk in the regression modes:
/// `partition.devices` (registered block devices), `partition.scheme`
/// (`mbr`/`gpt`/`none`/`error`), `partition.count`, and for the first
/// partition `partition.first.type`, `.start`, `.blocks`, `.name` (`-` when
/// unnamed). A device without an MBR signature is normal (not an error).
pub fn probe_all() -> Result<()> {
    let devices = block::count();
    crate::report!("partition.devices", "{}", devices);
    if devices == 0 {
        report_none("none");
    }
    let mut probed: Vec<Option<PartitionTable>> = Vec::with_capacity(devices);
    for index in 0..devices {
        let Some(id) = block::id_at(index) else {
            probed.push(None);
            continue;
        };
        let Some((name, block_size, num_blocks)) = block::info(id) else {
            probed.push(None);
            continue;
        };
        let result = block::with_device(id, |dev| probe(dev))
            .unwrap_or(Err(Error::missing("partition: device disappeared")));
        probed.push(match &result {
            Ok(t) => Some(t.clone()),
            Err(_) => None,
        });
        match &result {
            Ok(table) => {
                kprintln!(
                    "[storage] {}: {} block(s) x {} B, {} table, {} partition(s)",
                    name,
                    num_blocks,
                    block_size,
                    scheme_name(table.scheme),
                    table.partitions.len()
                );
                for p in &table.partitions {
                    kprintln!(
                        "[storage]   #{} {} start {} blocks {} name \"{}\"",
                        p.index,
                        kind_name(p.kind),
                        p.start_lba,
                        p.num_blocks,
                        if p.name.is_empty() { "-" } else { &p.name }
                    );
                }
            }
            Err(e) if e.kind() == crate::error::Kind::Missing => {
                kprintln!(
                    "[storage] {}: {} block(s) x {} B, no partition table",
                    name,
                    num_blocks,
                    block_size
                );
            }
            Err(e) => {
                kprintln!("[storage] {}: partition probe failed: {}", name, e);
            }
        }
        if index == 0 {
            match &result {
                Ok(table) => {
                    crate::report!("partition.scheme", "{}", scheme_name(table.scheme));
                    crate::report!("partition.count", "{}", table.partitions.len());
                    match table.partitions.first() {
                        Some(p) => {
                            crate::report!("partition.first.type", "{}", kind_name(p.kind));
                            crate::report!("partition.first.start", "{}", p.start_lba);
                            crate::report!("partition.first.blocks", "{}", p.num_blocks);
                            crate::report!(
                                "partition.first.name",
                                "{}",
                                if p.name.is_empty() { "-" } else { &p.name }
                            );
                        }
                        None => report_no_first(),
                    }
                }
                Err(e) if e.kind() == crate::error::Kind::Missing => report_none("none"),
                Err(_) => report_none("error"),
            }
        }
    }
    *PROBED.lock() = probed;
    Ok(())
}

fn report_no_first() {
    crate::report!("partition.first.type", "none");
    crate::report!("partition.first.start", "0");
    crate::report!("partition.first.blocks", "0");
    crate::report!("partition.first.name", "-");
}

fn report_none(scheme: &str) {
    crate::report!("partition.scheme", "{}", scheme);
    crate::report!("partition.count", "0");
    report_no_first();
}

// ---------------------------------------------------------------------------
// Self-test (synthetic MBR/GPT disks in memory)
// ---------------------------------------------------------------------------

#[cfg(feature = "selftest")]
mod selftest_impl {
    use super::*;
    use crate::error::Kind;

    pub(crate) struct MemDisk {
        data: Vec<u8>,
    }

    impl MemDisk {
        fn new(sectors: usize) -> Self {
            Self {
                data: vec![0u8; sectors * SECTOR_SIZE],
            }
        }

        fn sector_mut(&mut self, lba: usize) -> &mut [u8] {
            &mut self.data[lba * SECTOR_SIZE..(lba + 1) * SECTOR_SIZE]
        }

        pub(crate) fn sector(&self, lba: usize) -> &[u8] {
            &self.data[lba * SECTOR_SIZE..(lba + 1) * SECTOR_SIZE]
        }
    }

    impl BlockDevice for MemDisk {
        fn name(&self) -> &'static str {
            "memdisk"
        }

        fn block_size(&self) -> usize {
            SECTOR_SIZE
        }

        fn num_blocks(&self) -> u64 {
            (self.data.len() / SECTOR_SIZE) as u64
        }

        fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
            block::validate_range(SECTOR_SIZE, self.num_blocks(), lba, buf.len())?;
            let off = (lba as usize) * SECTOR_SIZE;
            buf.copy_from_slice(&self.data[off..off + buf.len()]);
            Ok(())
        }

        fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<()> {
            block::validate_range(SECTOR_SIZE, self.num_blocks(), lba, buf.len())?;
            let off = (lba as usize) * SECTOR_SIZE;
            self.data[off..off + buf.len()].copy_from_slice(buf);
            Ok(())
        }

        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn put_mbr_entry(mbr: &mut [u8], slot: usize, status: u8, ptype: u8, start: u32, count: u32) {
        let off = MBR_ENTRY_OFFSET + slot * MBR_ENTRY_SIZE;
        mbr[off] = status;
        mbr[off + 4] = ptype;
        mbr[off + 8..off + 12].copy_from_slice(&start.to_le_bytes());
        mbr[off + 12..off + 16].copy_from_slice(&count.to_le_bytes());
    }

    pub(crate) fn build_mbr_disk() -> MemDisk {
        let mut disk = MemDisk::new(16384);
        let mbr = disk.sector_mut(0);
        put_mbr_entry(mbr, 0, 0x80, MBR_TYPE_FAT32_LBA, 2048, 4096);
        put_mbr_entry(mbr, 1, 0x00, 0x83, 8192, 1024);
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        disk
    }

    pub(crate) fn build_gpt_disk() -> MemDisk {
        let mut disk = MemDisk::new(32768);
        let total = disk.num_blocks();
        // Protective MBR.
        let mbr = disk.sector_mut(0);
        put_mbr_entry(mbr, 0, 0x00, MBR_TYPE_GPT_PROTECTIVE, 1, (total - 1) as u32);
        mbr[510] = 0x55;
        mbr[511] = 0xAA;

        // Entry array: 4 entries x 128 bytes = one sector at LBA 2.
        let mut entries = [0u8; 512];
        {
            let e = &mut entries[0..128];
            e[0..16].copy_from_slice(&GPT_BASIC_DATA);
            e[16..32].copy_from_slice(&[0x11; 16]); // unique GUID
            e[32..40].copy_from_slice(&2048u64.to_le_bytes());
            e[40..48].copy_from_slice(&(2048u64 + 8192 - 1).to_le_bytes());
            let name = "SNAKEOS";
            for (i, ch) in name.encode_utf16().enumerate() {
                e[56 + i * 2..58 + i * 2].copy_from_slice(&ch.to_le_bytes());
            }
        }
        {
            // Second entry: non-basic type GUID.
            let e = &mut entries[128..256];
            e[0..16].copy_from_slice(&[0x22; 16]);
            e[32..40].copy_from_slice(&12288u64.to_le_bytes());
            e[40..48].copy_from_slice(&(12288u64 + 1024 - 1).to_le_bytes());
        }
        let entries_crc = crc32(&entries);
        disk.sector_mut(2).copy_from_slice(&entries);

        // Header at LBA 1.
        let mut hdr = [0u8; SECTOR_SIZE];
        hdr[0..8].copy_from_slice(b"EFI PART");
        hdr[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        hdr[12..16].copy_from_slice(&92u32.to_le_bytes());
        hdr[24..32].copy_from_slice(&1u64.to_le_bytes());
        hdr[32..40].copy_from_slice(&(total - 1).to_le_bytes());
        hdr[40..48].copy_from_slice(&34u64.to_le_bytes());
        hdr[48..56].copy_from_slice(&(total - 34).to_le_bytes());
        hdr[56..72].copy_from_slice(&[0xAA; 16]);
        hdr[72..80].copy_from_slice(&2u64.to_le_bytes());
        hdr[80..84].copy_from_slice(&4u32.to_le_bytes());
        hdr[84..88].copy_from_slice(&128u32.to_le_bytes());
        hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let header_crc = crc32(&hdr[..92]);
        hdr[16..20].copy_from_slice(&header_crc.to_le_bytes());
        disk.sector_mut(1).copy_from_slice(&hdr);
        disk
    }

    pub fn run() -> Result<()> {
        // CRC-32 known vector.
        if crc32(b"123456789") != 0xCBF4_3926 {
            return Err(Error::corrupt("partition selftest: crc32 vector mismatch"));
        }

        // ---- MBR ---------------------------------------------------------
        let mut disk = build_mbr_disk();
        let table = probe(&mut disk)?;
        if table.scheme != Scheme::Mbr || table.partitions.len() != 2 {
            return Err(Error::corrupt("partition selftest: MBR entry count wrong"));
        }
        let p1 = &table.partitions[0];
        if p1.index != 1
            || p1.kind != PartitionKind::Fat32
            || p1.mbr_type != MBR_TYPE_FAT32_LBA
            || !p1.bootable
            || p1.start_lba != 2048
            || p1.num_blocks != 4096
        {
            return Err(Error::corrupt("partition selftest: MBR FAT32 entry wrong"));
        }
        let p2 = &table.partitions[1];
        if p2.kind != PartitionKind::Other || p2.bootable || p2.start_lba != 8192 || p2.num_blocks != 1024 {
            return Err(Error::corrupt("partition selftest: MBR second entry wrong"));
        }

        // Partition slice: LBA translation + bounds.
        {
            let mut slice = PartitionSlice::new(&mut disk, p1)?;
            if slice.start_lba() != 2048 || slice.num_blocks() != 4096 || slice.block_size() != SECTOR_SIZE {
                return Err(Error::corrupt("partition selftest: slice geometry wrong"));
            }
            let mut out = [0u8; SECTOR_SIZE];
            for (i, b) in out.iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(17) ^ 0x3C;
            }
            slice.write_blocks(0, &out)?;
            let mut back = [0u8; SECTOR_SIZE];
            slice.read_blocks(0, &mut back)?;
            if back != out {
                return Err(Error::corrupt("partition selftest: slice readback mismatch"));
            }
            if slice.read_blocks(4096, &mut back).is_ok() {
                return Err(Error::corrupt("partition selftest: slice read past end accepted"));
            }
            if slice.write_blocks(4095, &[0u8; SECTOR_SIZE * 2]).is_ok() {
                return Err(Error::corrupt("partition selftest: slice write past end accepted"));
            }
        }
        // The write landed at parent LBA 2048 and nowhere else.
        if disk.sector_mut(2048)[0] != 0x3C || disk.sector_mut(2047)[0] != 0 {
            return Err(Error::corrupt("partition selftest: slice offset translation wrong"));
        }

        // Broken MBR cases: missing signature, entry past end.
        let mut bad = build_mbr_disk();
        bad.sector_mut(0)[510] = 0;
        match probe(&mut bad) {
            Err(e) if e.kind() == Kind::Missing => {}
            _ => return Err(Error::corrupt("partition selftest: missing signature not rejected")),
        }
        // Out-of-range entry: skipped with a log line, the remaining valid
        // entries still parse.
        let mut bad = build_mbr_disk();
        put_mbr_entry(bad.sector_mut(0), 0, 0x80, MBR_TYPE_FAT32_LBA, 16000, 4096);
        let table = probe(&mut bad)?;
        if table.partitions.len() != 1 || table.partitions[0].index != 2 {
            return Err(Error::corrupt(
                "partition selftest: out-of-range MBR entry not skipped",
            ));
        }

        // Extended partition with an EBR chain of two logical partitions:
        // #5 FAT32 at base+2048, #6 other at base+4096 (next EBR link).
        let mut ebr_disk = MemDisk::new(20000);
        {
            let s0 = ebr_disk.sector_mut(0);
            s0[510] = 0x55;
            s0[511] = 0xAA;
            put_mbr_entry(s0, 0, 0x00, 0x0F, 10000, 8000);
        }
        {
            let e = ebr_disk.sector_mut(10000);
            e[510] = 0x55;
            e[511] = 0xAA;
            put_mbr_entry(e, 0, 0x00, MBR_TYPE_FAT32_LBA, 2048, 1024);
            // Next EBR is relative to the extended base (10000): 10000+4096.
            put_mbr_entry(e, 1, 0x00, 0x05, 4096, 2048);
        }
        {
            let e = ebr_disk.sector_mut(14096);
            e[510] = 0x55;
            e[511] = 0xAA;
            put_mbr_entry(e, 0, 0x80, 0x83, 2048, 1024);
        }
        let table = probe(&mut ebr_disk)?;
        if table.partitions.len() != 2
            || table.partitions[0].index != 5
            || table.partitions[0].kind != PartitionKind::Fat32
            || table.partitions[0].start_lba != 12048
            || table.partitions[0].num_blocks != 1024
            || table.partitions[1].index != 6
            || table.partitions[1].start_lba != 16144
            || table.partitions[1].num_blocks != 1024
            || !table.partitions[1].bootable
        {
            return Err(Error::corrupt(
                "partition selftest: EBR logical partitions wrong",
            ));
        }

        // EBR chain that points at itself: bounded walk stops with the single
        // logical partition it saw first instead of looping forever.
        let mut loop_disk = MemDisk::new(20000);
        {
            let s0 = loop_disk.sector_mut(0);
            s0[510] = 0x55;
            s0[511] = 0xAA;
            put_mbr_entry(s0, 0, 0x00, 0x0F, 10000, 8000);
        }
        {
            let e = loop_disk.sector_mut(10000);
            e[510] = 0x55;
            e[511] = 0xAA;
            put_mbr_entry(e, 0, 0x00, MBR_TYPE_FAT32_LBA, 2048, 1024);
            put_mbr_entry(e, 1, 0x00, 0x05, 0, 2048);
        }
        let table = probe(&mut loop_disk)?;
        if table.partitions.len() != 1 {
            return Err(Error::corrupt(
                "partition selftest: looping EBR chain not stopped",
            ));
        }

        // ---- GPT ---------------------------------------------------------
        let mut gpt = build_gpt_disk();
        let table = probe(&mut gpt)?;
        if table.scheme != Scheme::Gpt || table.partitions.len() != 2 {
            return Err(Error::corrupt("partition selftest: GPT entry count wrong"));
        }
        if table.disk_guid != Some([0xAA; 16]) {
            return Err(Error::corrupt("partition selftest: GPT disk GUID wrong"));
        }
        let g1 = &table.partitions[0];
        if g1.index != 1
            || g1.kind != PartitionKind::BasicData
            || g1.start_lba != 2048
            || g1.num_blocks != 8192
            || g1.name != "SNAKEOS"
        {
            return Err(Error::corrupt("partition selftest: GPT basic-data entry wrong"));
        }
        let g2 = &table.partitions[1];
        if g2.kind != PartitionKind::Other || g2.start_lba != 12288 || g2.num_blocks != 1024 {
            return Err(Error::corrupt("partition selftest: GPT second entry wrong"));
        }
        // Slice over a GPT partition works the same way.
        {
            let mut slice = PartitionSlice::new(&mut gpt, g1)?;
            let mut out = [0u8; SECTOR_SIZE];
            out[0] = 0x5A;
            slice.write_blocks(7, &out)?;
            let mut back = [0u8; SECTOR_SIZE];
            slice.read_blocks(7, &mut back)?;
            if back != out {
                return Err(Error::corrupt("partition selftest: GPT slice readback mismatch"));
            }
        }
        if gpt.sector_mut(2048 + 7)[0] != 0x5A {
            return Err(Error::corrupt("partition selftest: GPT slice offset wrong"));
        }

        // CRC corruption in the header and in the entry array must fail.
        let mut bad = build_gpt_disk();
        bad.sector_mut(1)[16] ^= 0xFF;
        if probe(&mut bad).is_ok() {
            return Err(Error::corrupt("partition selftest: bad GPT header CRC accepted"));
        }
        let mut bad = build_gpt_disk();
        bad.sector_mut(2)[40] ^= 0x01;
        if probe(&mut bad).is_ok() {
            return Err(Error::corrupt("partition selftest: bad GPT entries CRC accepted"));
        }
        // Protective MBR without a valid GPT header.
        let mut bad = build_gpt_disk();
        bad.sector_mut(1)[0] = 0;
        if probe(&mut bad).is_ok() {
            return Err(Error::corrupt("partition selftest: missing GPT header accepted"));
        }

        kprintln!(
            "[kernel] partition: mbr/gpt ok (MBR 2 entries, GPT basic-data + CRC32 verified, slice read/write)"
        );
        crate::report!("partition.mbr", "ok");
        crate::report!("partition.gpt", "ok");
        crate::report!("partition.slice", "ok");
        crate::report!("partition.selftest", "ok");
        Ok(())
    }
}

/// Exercise MBR/GPT parsing, CRC validation and partition slices in memory.
#[cfg(feature = "selftest")]
pub fn selftest() -> Result<()> {
    selftest_impl::run()
}

/// Synthetic MBR/GPT disks shared with the VFS self-test (stage 6c).
#[cfg(feature = "selftest")]
pub(crate) use selftest_impl::{build_gpt_disk, build_mbr_disk};
