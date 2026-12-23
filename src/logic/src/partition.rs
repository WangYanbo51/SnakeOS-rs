//! MBR / GPT partition table parsing over raw sectors.
//!
//! The kernel's `fs::partition` layer performs the block I/O and EBR chain
//! walk; the sector decoding, GPT header/entry validation, CRC-32 and name
//! decoding live here so host tests can exercise them without a disk.

use alloc::string::String;
use alloc::vec::Vec;

/// Sector size required by the partition layer (bytes).
pub const SECTOR_SIZE: usize = 512;

pub const MBR_ENTRY_OFFSET: usize = 446;
pub const MBR_ENTRY_SIZE: usize = 16;
pub const MBR_SIGNATURE_OFFSET: usize = 510;
pub const MBR_SIGNATURE: u16 = 0xAA55;

/// MBR partition types.
pub const MBR_TYPE_FAT32: u8 = 0x0B;
pub const MBR_TYPE_FAT32_LBA: u8 = 0x0C;
pub const MBR_TYPE_GPT_PROTECTIVE: u8 = 0xEE;

/// Extended-partition container types (CHS/LBA/Linux).
pub const MBR_TYPE_EXTENDED: [u8; 3] = [0x05, 0x0F, 0x85];

/// GPT partition type GUID for "basic data". On-disk layout is mixed-endian
/// (first three fields little-endian).
pub const GPT_BASIC_DATA: [u8; 16] = [
    0xA2, 0xD0, 0xA0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

pub const GPT_HEADER_SIZE_MIN: usize = 92;
pub const GPT_ENTRY_SIZE_MIN: usize = 128;
pub const GPT_MAX_ENTRIES: u32 = 1024;
pub const GPT_MAX_TABLE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scheme {
    Mbr,
    Gpt,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PartitionKind {
    /// MBR type 0x0B/0x0C (FAT32).
    Fat32,
    /// GPT basic data partition GUID.
    BasicData,
    /// Any other non-empty partition.
    Other,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Partition {
    /// 1-based slot number in the table.
    pub index: usize,
    pub kind: PartitionKind,
    /// MBR type byte (0 for GPT entries).
    pub mbr_type: u8,
    /// MBR bootable flag.
    pub bootable: bool,
    pub start_lba: u64,
    pub num_blocks: u64,
    /// GPT partition name (empty for MBR).
    pub name: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PartitionTable {
    pub scheme: Scheme,
    pub partitions: Vec<Partition>,
    /// GPT disk GUID (None for MBR).
    pub disk_guid: Option<[u8; 16]>,
}

/// Why a partition table / entry was rejected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PartitionError {
    NoSignature,
    ShortSector,
    DiskTooSmall,
    BadHeaderSize,
    HeaderCrc,
    UnsupportedRevision,
    NotAtLba1,
    BadEntryCount,
    BadEntrySize,
    TableTooLarge,
    EntryArrayCrc,
    LastBeforeFirst,
    OutsideUsable,
}

impl PartitionError {
    pub fn describe(&self) -> &'static str {
        match self {
            Self::NoSignature => "partition: no MBR signature",
            Self::ShortSector => "partition: sector too small",
            Self::DiskTooSmall => "partition: disk too small for GPT",
            Self::BadHeaderSize => "partition: bad GPT header size",
            Self::HeaderCrc => "partition: GPT header CRC mismatch",
            Self::UnsupportedRevision => "partition: unsupported GPT revision",
            Self::NotAtLba1 => "partition: GPT header not at LBA 1",
            Self::BadEntryCount => "partition: bad GPT entry count",
            Self::BadEntrySize => "partition: bad GPT entry size",
            Self::TableTooLarge => "partition: GPT entry table too large",
            Self::EntryArrayCrc => "partition: GPT entry array CRC mismatch",
            Self::LastBeforeFirst => "partition: GPT entry has last < first",
            Self::OutsideUsable => "partition: GPT entry outside usable range",
        }
    }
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

/// Map an MBR partition type byte to a partition kind.
pub fn mbr_kind(ptype: u8) -> PartitionKind {
    match ptype {
        MBR_TYPE_FAT32 | MBR_TYPE_FAT32_LBA => PartitionKind::Fat32,
        _ => PartitionKind::Other,
    }
}

/// One decoded 16-byte MBR partition entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MbrEntry {
    pub status: u8,
    pub ptype: u8,
    pub start_lba: u64,
    pub num_blocks: u64,
}

impl MbrEntry {
    pub fn bootable(&self) -> bool {
        self.status & 0x80 != 0
    }

    pub fn is_empty(&self) -> bool {
        self.ptype == 0
    }

    pub fn is_extended(&self) -> bool {
        MBR_TYPE_EXTENDED.contains(&self.ptype)
    }

    pub fn kind(&self) -> PartitionKind {
        mbr_kind(self.ptype)
    }
}

/// True when the 512-byte sector carries the `0x55AA` MBR signature.
pub fn mbr_has_signature(sector: &[u8]) -> bool {
    sector.len() >= SECTOR_SIZE && rd_u16(sector, MBR_SIGNATURE_OFFSET) == MBR_SIGNATURE
}

/// Decode MBR partition entry `index` (0..=3) from a sector.
pub fn mbr_entry(sector: &[u8], index: usize) -> Option<MbrEntry> {
    if sector.len() < SECTOR_SIZE || index >= 4 {
        return None;
    }
    let off = MBR_ENTRY_OFFSET + index * MBR_ENTRY_SIZE;
    Some(MbrEntry {
        status: sector[off],
        ptype: sector[off + 4],
        start_lba: rd_u32(sector, off + 8) as u64,
        num_blocks: rd_u32(sector, off + 12) as u64,
    })
}

/// Decode all four primary MBR partition entries.
pub fn mbr_entries(sector: &[u8]) -> Option<[MbrEntry; 4]> {
    if sector.len() < SECTOR_SIZE {
        return None;
    }
    Some([
        mbr_entry(sector, 0)?,
        mbr_entry(sector, 1)?,
        mbr_entry(sector, 2)?,
        mbr_entry(sector, 3)?,
    ])
}

/// True when any primary MBR entry is the GPT protective type (0xEE).
pub fn mbr_is_protective(sector: &[u8]) -> bool {
    match mbr_entries(sector) {
        Some(entries) => entries.iter().any(|e| e.ptype == MBR_TYPE_GPT_PROTECTIVE),
        None => false,
    }
}

/// Decode a GPT partition name (UTF-16LE, NUL-terminated, printable ASCII
/// kept, anything else becomes `?`, trailing spaces trimmed).
pub fn gpt_name(bytes: &[u8]) -> String {
    let mut s = String::new();
    for chunk in bytes.as_chunks::<2>().0 {
        let u = u16::from_le_bytes(*chunk);
        if u == 0 {
            break;
        }
        s.push(if (0x20..0x7F).contains(&u) {
            u as u8 as char
        } else {
            '?'
        });
    }
    while s.ends_with(' ') {
        s.pop();
    }
    s
}

/// Validated GPT header fields (from LBA 1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GptHeader {
    pub revision: u32,
    pub header_size: usize,
    pub current_lba: u64,
    pub first_usable: u64,
    pub last_usable: u64,
    pub entry_lba: u64,
    pub num_entries: u32,
    pub entry_size: usize,
    pub entries_crc: u32,
    pub disk_guid: [u8; 16],
}

/// Parse and validate the GPT header sector (signature, header size, header
/// CRC-32, revision, entry geometry).
pub fn parse_gpt_header(sector: &[u8]) -> Result<GptHeader, PartitionError> {
    if sector.len() < SECTOR_SIZE {
        return Err(PartitionError::ShortSector);
    }
    if &sector[0..8] != b"EFI PART" {
        return Err(PartitionError::BadHeaderSize);
    }
    let revision = rd_u32(sector, 8);
    let header_size = rd_u32(sector, 12) as usize;
    let header_crc = rd_u32(sector, 16);
    if !(GPT_HEADER_SIZE_MIN..=SECTOR_SIZE).contains(&header_size) {
        return Err(PartitionError::BadHeaderSize);
    }
    let mut copy = [0u8; SECTOR_SIZE];
    copy[..header_size].copy_from_slice(&sector[..header_size]);
    copy[16..20].fill(0);
    if crc32(&copy[..header_size]) != header_crc {
        return Err(PartitionError::HeaderCrc);
    }
    if (revision >> 16) != 1 {
        return Err(PartitionError::UnsupportedRevision);
    }
    let current_lba = rd_u64(sector, 24);
    if current_lba != 1 {
        return Err(PartitionError::NotAtLba1);
    }
    let first_usable = rd_u64(sector, 40);
    let last_usable = rd_u64(sector, 48);
    let entry_lba = rd_u64(sector, 72);
    let num_entries = rd_u32(sector, 80);
    let entry_size = rd_u32(sector, 84) as usize;
    let entries_crc = rd_u32(sector, 88);
    if num_entries == 0 || num_entries > GPT_MAX_ENTRIES {
        return Err(PartitionError::BadEntryCount);
    }
    if !(GPT_ENTRY_SIZE_MIN..=SECTOR_SIZE).contains(&entry_size) || !entry_size.is_multiple_of(8) {
        return Err(PartitionError::BadEntrySize);
    }
    let bytes = (num_entries as usize)
        .checked_mul(entry_size)
        .ok_or(PartitionError::TableTooLarge)?;
    if bytes > GPT_MAX_TABLE_BYTES {
        return Err(PartitionError::TableTooLarge);
    }
    let mut disk_guid = [0u8; 16];
    disk_guid.copy_from_slice(&sector[56..72]);
    Ok(GptHeader {
        revision,
        header_size,
        current_lba,
        first_usable,
        last_usable,
        entry_lba,
        num_entries,
        entry_size,
        entries_crc,
        disk_guid,
    })
}

/// Byte size of the GPT entry array described by `hdr`.
pub fn gpt_entry_table_bytes(hdr: &GptHeader) -> Result<usize, PartitionError> {
    let bytes = (hdr.num_entries as usize)
        .checked_mul(hdr.entry_size)
        .ok_or(PartitionError::TableTooLarge)?;
    if bytes > GPT_MAX_TABLE_BYTES {
        return Err(PartitionError::TableTooLarge);
    }
    Ok(bytes)
}

/// Number of 512-byte sectors spanned by the GPT entry array.
pub fn gpt_entry_table_sectors(hdr: &GptHeader) -> Result<usize, PartitionError> {
    Ok(gpt_entry_table_bytes(hdr)?.div_ceil(SECTOR_SIZE))
}

/// Validate the entry-array CRC and decode every non-empty GPT entry.
pub fn parse_gpt_entries(
    raw: &[u8],
    hdr: &GptHeader,
    total_blocks: u64,
) -> Result<Vec<Partition>, PartitionError> {
    let bytes = gpt_entry_table_bytes(hdr)?;
    if raw.len() < bytes {
        return Err(PartitionError::TableTooLarge);
    }
    if crc32(&raw[..bytes]) != hdr.entries_crc {
        return Err(PartitionError::EntryArrayCrc);
    }
    let mut partitions = Vec::new();
    for i in 0..hdr.num_entries as usize {
        let e = &raw[i * hdr.entry_size..i * hdr.entry_size + GPT_ENTRY_SIZE_MIN];
        let type_guid = &e[0..16];
        if type_guid.iter().all(|&b| b == 0) {
            continue;
        }
        let first = rd_u64(e, 32);
        let last = rd_u64(e, 40);
        if last < first {
            return Err(PartitionError::LastBeforeFirst);
        }
        if first < hdr.first_usable || last > hdr.last_usable || last >= total_blocks {
            return Err(PartitionError::OutsideUsable);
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
    Ok(partitions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_mbr_entry(
        sector: &mut [u8],
        slot: usize,
        status: u8,
        ptype: u8,
        start: u32,
        count: u32,
    ) {
        let off = MBR_ENTRY_OFFSET + slot * MBR_ENTRY_SIZE;
        sector[off] = status;
        sector[off + 4] = ptype;
        sector[off + 8..off + 12].copy_from_slice(&start.to_le_bytes());
        sector[off + 12..off + 16].copy_from_slice(&count.to_le_bytes());
    }

    fn build_gpt(total_blocks: u64) -> (Vec<u8>, Vec<u8>) {
        let mut hdr = vec![0u8; SECTOR_SIZE];
        hdr[0..8].copy_from_slice(b"EFI PART");
        hdr[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        hdr[12..16].copy_from_slice(&92u32.to_le_bytes());
        hdr[24..32].copy_from_slice(&1u64.to_le_bytes());
        hdr[40..48].copy_from_slice(&34u64.to_le_bytes());
        hdr[48..56].copy_from_slice(&(total_blocks - 34).to_le_bytes());
        hdr[56..72].copy_from_slice(&[0xAA; 16]);
        hdr[72..80].copy_from_slice(&2u64.to_le_bytes());
        hdr[80..84].copy_from_slice(&128u32.to_le_bytes());
        hdr[84..88].copy_from_slice(&128u32.to_le_bytes());
        let mut entries = vec![0u8; 128 * 128];
        {
            let e = &mut entries[0..128];
            e[0..16].copy_from_slice(&GPT_BASIC_DATA);
            e[32..40].copy_from_slice(&2048u64.to_le_bytes());
            e[40..48].copy_from_slice(&(2048u64 + 8192 - 1).to_le_bytes());
            for (i, ch) in "SNAKEOS".encode_utf16().enumerate() {
                e[56 + i * 2..56 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
            }
        }
        {
            let e = &mut entries[128..256];
            e[0..16].copy_from_slice(&[0x11; 16]);
            e[32..40].copy_from_slice(&12288u64.to_le_bytes());
            e[40..48].copy_from_slice(&(12288u64 + 1024 - 1).to_le_bytes());
        }
        let entries_crc = crc32(&entries);
        hdr[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let header_crc = crc32(&hdr[..92]);
        hdr[16..20].copy_from_slice(&header_crc.to_le_bytes());
        (hdr, entries)
    }

    #[test]
    fn crc32_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn decodes_mbr_entries() {
        let mut mbr = [0u8; SECTOR_SIZE];
        put_mbr_entry(&mut mbr, 0, 0x80, MBR_TYPE_FAT32_LBA, 2048, 4096);
        put_mbr_entry(&mut mbr, 1, 0x00, 0x83, 6144, 1024);
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        assert!(mbr_has_signature(&mbr));
        assert!(!mbr_is_protective(&mbr));
        let entries = mbr_entries(&mbr).unwrap();
        assert_eq!(entries[0].start_lba, 2048);
        assert_eq!(entries[0].num_blocks, 4096);
        assert_eq!(entries[0].kind(), PartitionKind::Fat32);
        assert!(entries[0].bootable());
        assert!(!entries[1].bootable());
        assert_eq!(entries[1].kind(), PartitionKind::Other);
        assert!(entries[2].is_empty());
        assert!(!entries[2].is_extended());
        assert_eq!(mbr_entry(&mbr, 4), None);
        assert_eq!(mbr_entries(&mbr[..511]), None);
    }

    #[test]
    fn detects_extended_and_protective_entries() {
        let mut mbr = [0u8; SECTOR_SIZE];
        put_mbr_entry(&mut mbr, 0, 0, 0x05, 1000, 100);
        let entries = mbr_entries(&mbr).unwrap();
        assert!(entries[0].is_extended());
        assert_eq!(mbr_kind(MBR_TYPE_FAT32), PartitionKind::Fat32);
        assert_eq!(mbr_kind(MBR_TYPE_FAT32_LBA), PartitionKind::Fat32);
        assert_eq!(mbr_kind(0x83), PartitionKind::Other);

        let mut mbr = [0u8; SECTOR_SIZE];
        put_mbr_entry(&mut mbr, 0, 0, MBR_TYPE_GPT_PROTECTIVE, 1, 100);
        assert!(mbr_is_protective(&mbr));
    }

    #[test]
    fn parses_gpt_header_and_entries() {
        let (hdr_raw, entries) = build_gpt(100_000);
        let hdr = parse_gpt_header(&hdr_raw).unwrap();
        assert_eq!(hdr.revision, 0x0001_0000);
        assert_eq!(hdr.current_lba, 1);
        assert_eq!(hdr.first_usable, 34);
        assert_eq!(hdr.entry_lba, 2);
        assert_eq!(hdr.num_entries, 128);
        assert_eq!(hdr.entry_size, 128);
        assert_eq!(hdr.disk_guid, [0xAA; 16]);
        assert_eq!(gpt_entry_table_bytes(&hdr).unwrap(), 128 * 128);
        assert_eq!(gpt_entry_table_sectors(&hdr).unwrap(), 32);

        let parts = parse_gpt_entries(&entries, &hdr, 100_000).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].index, 1);
        assert_eq!(parts[0].kind, PartitionKind::BasicData);
        assert_eq!(parts[0].start_lba, 2048);
        assert_eq!(parts[0].num_blocks, 8192);
        assert_eq!(parts[0].name, "SNAKEOS");
        assert_eq!(parts[1].index, 2);
        assert_eq!(parts[1].kind, PartitionKind::Other);
        assert_eq!(parts[1].start_lba, 12288);
        assert_eq!(parts[1].num_blocks, 1024);
        assert_eq!(parts[1].name, "");
    }

    #[test]
    fn rejects_corrupt_gpt() {
        let (mut hdr_raw, _entries) = build_gpt(100_000);
        let mut bad = hdr_raw.clone();
        bad[16] ^= 0xFF;
        assert_eq!(parse_gpt_header(&bad), Err(PartitionError::HeaderCrc));

        hdr_raw[0] = 0;
        assert_eq!(
            parse_gpt_header(&hdr_raw),
            Err(PartitionError::BadHeaderSize)
        );

        let (hdr_raw, entries) = build_gpt(100_000);
        let hdr = parse_gpt_header(&hdr_raw).unwrap();
        let mut bad_entries = entries.clone();
        bad_entries[40] ^= 0x01;
        assert_eq!(
            parse_gpt_entries(&bad_entries, &hdr, 100_000),
            Err(PartitionError::EntryArrayCrc)
        );

        // Entry outside the usable range.
        let (hdr_raw, mut entries) = build_gpt(100_000);
        let hdr = parse_gpt_header(&hdr_raw).unwrap();
        entries[32..40].copy_from_slice(&(100_000u64).to_le_bytes());
        entries[40..48].copy_from_slice(&(100_010u64).to_le_bytes());
        let crc = crc32(&entries);
        let mut hdr2 = hdr;
        hdr2.entries_crc = crc;
        assert_eq!(
            parse_gpt_entries(&entries, &hdr2, 100_000),
            Err(PartitionError::OutsideUsable)
        );

        // last < first.
        let (hdr_raw, mut entries) = build_gpt(100_000);
        let hdr = parse_gpt_header(&hdr_raw).unwrap();
        entries[32..40].copy_from_slice(&(4096u64).to_le_bytes());
        entries[40..48].copy_from_slice(&(2048u64).to_le_bytes());
        let crc = crc32(&entries);
        let mut hdr2 = hdr;
        hdr2.entries_crc = crc;
        assert_eq!(
            parse_gpt_entries(&entries, &hdr2, 100_000),
            Err(PartitionError::LastBeforeFirst)
        );
    }

    #[test]
    fn decodes_gpt_names() {
        let mut raw = [0u8; 72];
        for (i, ch) in "EFI System".encode_utf16().enumerate() {
            raw[i * 2..i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
        }
        assert_eq!(gpt_name(&raw), "EFI System");
        raw[0] = 0x41;
        raw[1] = 0x00;
        raw[2] = 0x00;
        raw[3] = 0x00;
        assert_eq!(gpt_name(&raw), "A");
        let mut bad = [0u8; 8];
        bad[0] = 0x00;
        bad[1] = 0x04; // U+0400
        bad[2] = b'B';
        bad[3] = 0;
        assert_eq!(gpt_name(&bad), "?B");
    }
}
