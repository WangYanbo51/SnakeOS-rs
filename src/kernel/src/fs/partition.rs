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

use snake_logic::partition::{
    gpt_entry_table_sectors, mbr_entries, mbr_entry, mbr_has_signature, mbr_is_protective,
    parse_gpt_entries, parse_gpt_header, PartitionError,
};

use crate::block::{self, BlockDevice};
use crate::error::{Error, Result};
use crate::kprintln;
use crate::task::sync::Mutex;

#[cfg(feature = "selftest")]
pub use snake_logic::partition::{
    crc32, GPT_BASIC_DATA, MBR_ENTRY_OFFSET, MBR_ENTRY_SIZE, MBR_TYPE_FAT32_LBA,
    MBR_TYPE_GPT_PROTECTIVE,
};
pub use snake_logic::partition::{Partition, PartitionKind, PartitionTable, Scheme, SECTOR_SIZE};

/// Maximum EBR chain depth walked for logical partitions.
const MAX_EBR_CHAIN: usize = 32;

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
    if !mbr_has_signature(&mbr) {
        return Err(Error::missing("partition: no MBR signature"));
    }
    if mbr_is_protective(&mbr) {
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
    let entries = mbr_entries(mbr).ok_or(Error::corrupt("partition: sector too small"))?;
    for (i, e) in entries.iter().enumerate() {
        if e.is_empty() {
            continue;
        }
        if e.is_extended() {
            if e.start_lba == 0 || e.start_lba >= total {
                kprintln!(
                    "[storage] partition: extended container #{} outside disk, skipped",
                    i + 1
                );
                continue;
            }
            let base = e.start_lba;
            let mut ebr_lba = base;
            let mut seen = [0u64; MAX_EBR_CHAIN];
            let mut seen_len = 0usize;
            while seen_len < MAX_EBR_CHAIN {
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
                if dev.read_blocks(ebr_lba, &mut ebr).is_err() || !mbr_has_signature(&ebr) {
                    break;
                }
                let logical =
                    mbr_entry(&ebr, 0).ok_or(Error::corrupt("partition: sector too small"))?;
                if logical.ptype != 0 && logical.num_blocks != 0 {
                    // The first EBR entry's start is relative to the EBR
                    // itself; the second entry's start is relative to the
                    // extended container base (handled below).
                    let lstart = ebr_lba.checked_add(logical.start_lba);
                    let lend = lstart.and_then(|s| s.checked_add(logical.num_blocks));
                    match (lstart, lend) {
                        (Some(s), Some(end)) if s != 0 && end <= total => {
                            partitions.push(Partition {
                                index: next_logical_index,
                                kind: logical.kind(),
                                mbr_type: logical.ptype,
                                bootable: logical.bootable(),
                                start_lba: s,
                                num_blocks: logical.num_blocks,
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
                let next =
                    mbr_entry(&ebr, 1).ok_or(Error::corrupt("partition: sector too small"))?;
                if next.ptype == 0 || next.start_lba == 0 {
                    break;
                }
                match base.checked_add(next.start_lba) {
                    Some(n) if n < total => ebr_lba = n,
                    _ => {
                        kprintln!("[storage] partition: next EBR outside disk, stopped");
                        break;
                    }
                }
            }
            continue;
        }
        if e.num_blocks == 0 {
            continue;
        }
        let end = e.start_lba.checked_add(e.num_blocks);
        match end {
            Some(x) if e.start_lba != 0 && x <= total => {}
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
            kind: e.kind(),
            mbr_type: e.ptype,
            bootable: e.bootable(),
            start_lba: e.start_lba,
            num_blocks: e.num_blocks,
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
    let header = parse_gpt_header(&hdr).map_err(gpt_error)?;
    let sectors = gpt_entry_table_sectors(&header).map_err(gpt_error)?;
    let mut raw = vec![0u8; sectors * SECTOR_SIZE];
    dev.read_blocks(header.entry_lba, &mut raw)?;
    let partitions = parse_gpt_entries(&raw, &header, total).map_err(gpt_error)?;
    Ok(PartitionTable {
        scheme: Scheme::Gpt,
        partitions,
        disk_guid: Some(header.disk_guid),
    })
}

/// Map a pure-logic partition rejection to a kernel error: unsupported
/// revisions are `Unsupported`, every other structural problem is `Corrupt`.
fn gpt_error(e: PartitionError) -> Error {
    if e == PartitionError::UnsupportedRevision {
        Error::unsupported(e.describe())
    } else {
        Error::corrupt(e.describe())
    }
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

/// Partition tables captured by the last `probe_all` scan, keyed by the
/// stable `block::DeviceId` handle (slot + generation) so a reused slot never
/// aliases a cached table from an older device. Later users (the runtime
/// filesystem) reuse the scan instead of re-reading LBA 0 of every disk.
static PROBED: Mutex<Vec<(block::DeviceId, Option<PartitionTable>)>> = Mutex::new(Vec::new());

/// Cached partition table of block device `id` from the last `probe_all`
/// scan (`None` when the device had no table, is stale or was not scanned).
pub fn cached_table(id: block::DeviceId) -> Option<PartitionTable> {
    let list = PROBED.lock();
    list.iter()
        .find(|(key, _)| *key == id)
        .and_then(|(_, table)| table.clone())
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
    let mut probed: Vec<(block::DeviceId, Option<PartitionTable>)> = Vec::with_capacity(devices);
    for index in 0..devices {
        let Some(id) = block::id_at(index) else {
            continue;
        };
        let Some((name, block_size, num_blocks)) = block::info(id) else {
            probed.push((id, None));
            continue;
        };
        let result = match block::with_device(id, |dev| probe(dev)) {
            Some(result) => result,
            None => Err(Error::missing("partition: device disappeared")
                .context(core::format_args!("device {}", id))),
        };
        probed.push((id, result.as_ref().ok().cloned()));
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
                kprintln!(Error; "[storage] {}: partition probe failed: {}", name, e);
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
        if p2.kind != PartitionKind::Other
            || p2.bootable
            || p2.start_lba != 8192
            || p2.num_blocks != 1024
        {
            return Err(Error::corrupt("partition selftest: MBR second entry wrong"));
        }

        // Partition slice: LBA translation + bounds.
        {
            let mut slice = PartitionSlice::new(&mut disk, p1)?;
            if slice.start_lba() != 2048
                || slice.num_blocks() != 4096
                || slice.block_size() != SECTOR_SIZE
            {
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
                return Err(Error::corrupt(
                    "partition selftest: slice readback mismatch",
                ));
            }
            if slice.read_blocks(4096, &mut back).is_ok() {
                return Err(Error::corrupt(
                    "partition selftest: slice read past end accepted",
                ));
            }
            if slice.write_blocks(4095, &[0u8; SECTOR_SIZE * 2]).is_ok() {
                return Err(Error::corrupt(
                    "partition selftest: slice write past end accepted",
                ));
            }
        }
        // The write landed at parent LBA 2048 and nowhere else.
        if disk.sector_mut(2048)[0] != 0x3C || disk.sector_mut(2047)[0] != 0 {
            return Err(Error::corrupt(
                "partition selftest: slice offset translation wrong",
            ));
        }

        // Broken MBR cases: missing signature, entry past end.
        let mut bad = build_mbr_disk();
        bad.sector_mut(0)[510] = 0;
        match probe(&mut bad) {
            Err(e) if e.kind() == Kind::Missing => {}
            _ => {
                return Err(Error::corrupt(
                    "partition selftest: missing signature not rejected",
                ))
            }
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
            return Err(Error::corrupt(
                "partition selftest: GPT basic-data entry wrong",
            ));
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
                return Err(Error::corrupt(
                    "partition selftest: GPT slice readback mismatch",
                ));
            }
        }
        if gpt.sector_mut(2048 + 7)[0] != 0x5A {
            return Err(Error::corrupt("partition selftest: GPT slice offset wrong"));
        }

        // CRC corruption in the header and in the entry array must fail.
        let mut bad = build_gpt_disk();
        bad.sector_mut(1)[16] ^= 0xFF;
        if probe(&mut bad).is_ok() {
            return Err(Error::corrupt(
                "partition selftest: bad GPT header CRC accepted",
            ));
        }
        let mut bad = build_gpt_disk();
        bad.sector_mut(2)[40] ^= 0x01;
        if probe(&mut bad).is_ok() {
            return Err(Error::corrupt(
                "partition selftest: bad GPT entries CRC accepted",
            ));
        }
        // Protective MBR without a valid GPT header.
        let mut bad = build_gpt_disk();
        bad.sector_mut(1)[0] = 0;
        if probe(&mut bad).is_ok() {
            return Err(Error::corrupt(
                "partition selftest: missing GPT header accepted",
            ));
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
