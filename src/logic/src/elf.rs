//! Minimal, defensive ELF64 parser for the SnakeOS kernel.
//!
//! Design contract (enforced here, not assumed):
//! - The kernel must be a **fixed-address `ET_EXEC`** in the higher half:
//!   `p_vaddr == p_paddr + PHYS_MAP_BASE` with `p_paddr` starting at
//!   [`KERNEL_BASE`]. No PIE, no interpreter, no dynamic section, hence
//!   **no runtime relocations**.
//! - Every read is bounds-checked against the actual file length. Integer
//!   arithmetic uses checked/wrapping ops so a corrupt file can only produce
//!   an `Err`, never a panic or an out-of-bounds copy.
//! - Segments must not overlap and the entry point must land inside a
//!   `PT_LOAD` segment.
//!
//! Shared by the UEFI loader (which maps the segments) and the host tests.

use alloc::vec::Vec;
use boot_abi::{KERNEL_BASE, KERNEL_MAX_SIZE, PAGE_SIZE, PHYS_MAP_BASE};

const EI_CLASS: usize = 4;
const EI_DATA: usize = 5;
const EI_VERSION: usize = 6;
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT: u8 = 1;

const ET_EXEC: u16 = 2;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;

const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;
const MAX_PHNUM: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElfError {
    TooSmall,
    BadMagic,
    Not64Bit,
    NotLittleEndian,
    BadIdentVersion,
    NotExecutable,
    WrongMachine,
    BadVersion,
    BadHeaderSizes,
    BadProgramHeaders,
    TooManySegments,
    DynamicOrInterp,
    NoLoadSegments,
    BadSegment(&'static str),
    OverlappingSegments,
    EntryOutsideImage,
    TooLarge,
}

impl ElfError {
    /// Short human readable explanation for the loader's console output.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::TooSmall => "file is too small to be an ELF64 header",
            Self::BadMagic => "bad ELF magic",
            Self::Not64Bit => "not an ELF64 file",
            Self::NotLittleEndian => "not a little-endian ELF",
            Self::BadIdentVersion => "bad e_ident version",
            Self::NotExecutable => {
                "not ET_EXEC: link the kernel with a fixed-address linker script"
            }
            Self::WrongMachine => "not an x86-64 ELF",
            Self::BadVersion => "bad e_version",
            Self::BadHeaderSizes => "unexpected e_ehsize / e_phentsize",
            Self::BadProgramHeaders => "program header table is outside the file",
            Self::TooManySegments => "too many program headers",
            Self::DynamicOrInterp => "kernel must not be dynamic or use a PT_INTERP",
            Self::NoLoadSegments => "no PT_LOAD segments",
            Self::BadSegment(why) => why,
            Self::OverlappingSegments => "segments overlap",
            Self::EntryOutsideImage => "entry point is outside the PT_LOAD segments",
            Self::TooLarge => "kernel image exceeds KERNEL_BASE + KERNEL_MAX_SIZE",
        }
    }
}

/// One `PT_LOAD` segment: file bytes plus destination and zero-fill length.
#[derive(Debug)]
pub struct Segment<'a> {
    pub vaddr: u64,
    pub paddr: u64,
    pub data: &'a [u8],
    /// Total in-memory size; bytes beyond `data.len()` must be zeroed.
    pub memsz: u64,
    pub flags: u32,
}

/// Validated kernel image, still pointing into the file buffer.
#[derive(Debug)]
pub struct KernelImage<'a> {
    /// Virtual (higher-half) entry point from the ELF header.
    pub entry: u64,
    /// Physical entry point the loader jumps to (`entry - PHYS_MAP_BASE`).
    pub phys_entry: u64,
    /// First byte of the allocation range (always [`KERNEL_BASE`]).
    pub alloc_start: u64,
    /// Exclusive end of the allocation range, rounded up to a page.
    pub alloc_end: u64,
    pub segments: Vec<Segment<'a>>,
}

impl KernelImage<'_> {
    pub fn pages(&self) -> usize {
        ((self.alloc_end - self.alloc_start) / PAGE_SIZE) as usize
    }
}

fn u16_at(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(data: &[u8], off: usize) -> Option<u64> {
    let b = data.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn align_up(value: u64, align: u64) -> Option<u64> {
    let rem = value % align;
    if rem == 0 {
        Some(value)
    } else {
        value.checked_add(align - rem)
    }
}

pub mod user;

fn header(data: &[u8]) -> Result<(u64, usize, usize), ElfError> {
    if data.len() < EHDR_SIZE {
        return Err(ElfError::TooSmall);
    }
    if data[0..4] != [0x7F, b'E', b'L', b'F'] {
        return Err(ElfError::BadMagic);
    }
    if data[EI_CLASS] != ELFCLASS64 {
        return Err(ElfError::Not64Bit);
    }
    if data[EI_DATA] != ELFDATA2LSB {
        return Err(ElfError::NotLittleEndian);
    }
    if data[EI_VERSION] != EV_CURRENT {
        return Err(ElfError::BadIdentVersion);
    }

    let e_type = u16_at(data, 16).ok_or(ElfError::TooSmall)?;
    let e_machine = u16_at(data, 18).ok_or(ElfError::TooSmall)?;
    let e_version = u32_at(data, 20).ok_or(ElfError::TooSmall)?;
    let e_entry = u64_at(data, 24).ok_or(ElfError::TooSmall)?;
    let e_phoff = u64_at(data, 32).ok_or(ElfError::TooSmall)?;
    let e_ehsize = u16_at(data, 52).ok_or(ElfError::TooSmall)?;
    let e_phentsize = u16_at(data, 54).ok_or(ElfError::TooSmall)?;
    let e_phnum = u16_at(data, 56).ok_or(ElfError::TooSmall)?;

    if e_type != ET_EXEC {
        return Err(ElfError::NotExecutable);
    }
    if e_machine != EM_X86_64 {
        return Err(ElfError::WrongMachine);
    }
    if e_version != 1 {
        return Err(ElfError::BadVersion);
    }
    if usize::from(e_ehsize) != EHDR_SIZE || usize::from(e_phentsize) != PHDR_SIZE {
        return Err(ElfError::BadHeaderSizes);
    }
    let phnum = usize::from(e_phnum);
    if phnum == 0 {
        return Err(ElfError::NoLoadSegments);
    }
    if phnum > MAX_PHNUM {
        return Err(ElfError::TooManySegments);
    }
    let phoff = usize::try_from(e_phoff).map_err(|_| ElfError::BadProgramHeaders)?;
    let phtab_len = phnum
        .checked_mul(PHDR_SIZE)
        .ok_or(ElfError::BadProgramHeaders)?;
    let ph_end = phoff
        .checked_add(phtab_len)
        .ok_or(ElfError::BadProgramHeaders)?;
    if ph_end > data.len() {
        return Err(ElfError::BadProgramHeaders);
    }

    Ok((e_entry, phoff, phnum))
}

/// Parse and validate `data`, producing load instructions.
pub fn parse<'a>(data: &'a [u8]) -> Result<KernelImage<'a>, ElfError> {
    let (e_entry, phoff, phnum) = header(data)?;
    let limit = KERNEL_BASE
        .checked_add(KERNEL_MAX_SIZE)
        .ok_or(ElfError::TooLarge)?;
    let mut segments: Vec<Segment<'a>> = Vec::new();

    for i in 0..phnum {
        let ph = phoff + i * PHDR_SIZE;
        let p_type = u32_at(data, ph).ok_or(ElfError::BadProgramHeaders)?;
        match p_type {
            PT_DYNAMIC | PT_INTERP => return Err(ElfError::DynamicOrInterp),
            PT_LOAD => {}
            _ => continue,
        }
        let p_flags = u32_at(data, ph + 4).ok_or(ElfError::BadProgramHeaders)?;
        let p_offset = u64_at(data, ph + 8).ok_or(ElfError::BadProgramHeaders)?;
        let p_vaddr = u64_at(data, ph + 16).ok_or(ElfError::BadProgramHeaders)?;
        let p_paddr = u64_at(data, ph + 24).ok_or(ElfError::BadProgramHeaders)?;
        let p_filesz = u64_at(data, ph + 32).ok_or(ElfError::BadProgramHeaders)?;
        let p_memsz = u64_at(data, ph + 40).ok_or(ElfError::BadProgramHeaders)?;
        let p_align = u64_at(data, ph + 48).ok_or(ElfError::BadProgramHeaders)?;

        if p_filesz > p_memsz {
            return Err(ElfError::BadSegment("p_filesz > p_memsz"));
        }
        if p_align > 1 && !p_align.is_power_of_two() {
            return Err(ElfError::BadSegment("p_align is not a power of two"));
        }
        if p_align > PAGE_SIZE && p_vaddr % p_align != p_offset % p_align {
            return Err(ElfError::BadSegment("p_vaddr and p_offset not congruent"));
        }
        if p_vaddr != p_paddr.checked_add(PHYS_MAP_BASE).unwrap_or(0) {
            return Err(ElfError::BadSegment(
                "kernel segments must satisfy p_vaddr == p_paddr + PHYS_MAP_BASE",
            ));
        }
        let file_start =
            usize::try_from(p_offset).map_err(|_| ElfError::BadSegment("p_offset out of range"))?;
        let file_len =
            usize::try_from(p_filesz).map_err(|_| ElfError::BadSegment("p_filesz out of range"))?;
        let file_end = file_start
            .checked_add(file_len)
            .ok_or(ElfError::BadSegment("p_offset + p_filesz overflows"))?;
        let file = data
            .get(file_start..file_end)
            .ok_or(ElfError::BadSegment("segment data outside the file"))?;

        if p_memsz == 0 {
            // Empty segment: nothing to map.
            continue;
        }
        if p_paddr < KERNEL_BASE {
            return Err(ElfError::BadSegment("segment starts below KERNEL_BASE"));
        }
        let seg_end = p_paddr
            .checked_add(p_memsz)
            .ok_or(ElfError::BadSegment("segment end overflows"))?;
        if seg_end > limit {
            return Err(ElfError::TooLarge);
        }
        segments.push(Segment {
            vaddr: p_vaddr,
            paddr: p_paddr,
            data: file,
            memsz: p_memsz,
            flags: p_flags,
        });
    }

    if segments.is_empty() {
        return Err(ElfError::NoLoadSegments);
    }

    // Reject overlapping segments (O(n^2), n <= 64).
    for i in 0..segments.len() {
        for j in (i + 1)..segments.len() {
            let a_start = segments[i].paddr;
            let a_end = a_start.wrapping_add(segments[i].memsz);
            let b_start = segments[j].paddr;
            let b_end = b_start.wrapping_add(segments[j].memsz);
            if a_start < b_end && b_start < a_end {
                return Err(ElfError::OverlappingSegments);
            }
        }
    }

    let mut max_end = KERNEL_BASE;
    let mut entry_ok = false;
    for seg in &segments {
        let end = seg.paddr.wrapping_add(seg.memsz);
        if end > max_end {
            max_end = end;
        }
        let vend = seg.vaddr.wrapping_add(seg.memsz);
        if e_entry >= seg.vaddr && e_entry < vend {
            entry_ok = true;
        }
    }
    if !entry_ok {
        return Err(ElfError::EntryOutsideImage);
    }
    let phys_entry = e_entry
        .checked_sub(PHYS_MAP_BASE)
        .ok_or(ElfError::EntryOutsideImage)?;

    let alloc_end = align_up(max_end, PAGE_SIZE).ok_or(ElfError::TooLarge)?;
    if alloc_end > limit {
        return Err(ElfError::TooLarge);
    }

    Ok(KernelImage {
        entry: e_entry,
        phys_entry,
        alloc_start: KERNEL_BASE,
        alloc_end,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn le16(v: &mut [u8], off: usize, x: u16) {
        v[off..off + 2].copy_from_slice(&x.to_le_bytes());
    }
    fn le32(v: &mut [u8], off: usize, x: u32) {
        v[off..off + 4].copy_from_slice(&x.to_le_bytes());
    }
    fn le64(v: &mut [u8], off: usize, x: u64) {
        v[off..off + 8].copy_from_slice(&x.to_le_bytes());
    }

    /// Build a minimal ELF64 image with one PT_LOAD segment.
    fn minimal_elf() -> Vec<u8> {
        let phoff = 64usize;
        let seg_off = 128usize;
        let seg_len = 64usize;
        let mut img = vec![0u8; seg_off + seg_len];
        img[0..4].copy_from_slice(&[0x7F, b'E', b'L', b'F']);
        img[4] = 2; // ELFCLASS64
        img[5] = 1; // ELFDATA2LSB
        img[6] = 1; // EV_CURRENT
        le16(&mut img, 16, 2); // ET_EXEC
        le16(&mut img, 18, 62); // EM_X86_64
        le32(&mut img, 20, 1); // e_version
        le64(&mut img, 24, KERNEL_BASE + PHYS_MAP_BASE + 16); // e_entry
        le64(&mut img, 32, phoff as u64);
        le16(&mut img, 52, 64); // e_ehsize
        le16(&mut img, 54, 56); // e_phentsize
        le16(&mut img, 56, 1); // e_phnum
        le32(&mut img, phoff, 1); // PT_LOAD
        le32(&mut img, phoff + 4, 5); // PF_R | PF_X
        le64(&mut img, phoff + 8, seg_off as u64);
        le64(&mut img, phoff + 16, KERNEL_BASE + PHYS_MAP_BASE); // p_vaddr
        le64(&mut img, phoff + 24, KERNEL_BASE); // p_paddr
        le64(&mut img, phoff + 32, seg_len as u64); // p_filesz
        le64(&mut img, phoff + 40, seg_len as u64); // p_memsz
        le64(&mut img, phoff + 48, PAGE_SIZE); // p_align
        img
    }

    #[test]
    fn parses_minimal_image() {
        let img = minimal_elf();
        let parsed = parse(&img).unwrap();
        assert_eq!(parsed.entry, KERNEL_BASE + PHYS_MAP_BASE + 16);
        assert_eq!(parsed.phys_entry, KERNEL_BASE + 16);
        assert_eq!(parsed.alloc_start, KERNEL_BASE);
        assert_eq!(parsed.alloc_end, KERNEL_BASE + PAGE_SIZE);
        assert_eq!(parsed.segments.len(), 1);
        assert_eq!(parsed.segments[0].vaddr, KERNEL_BASE + PHYS_MAP_BASE);
        assert_eq!(parsed.segments[0].paddr, KERNEL_BASE);
        assert_eq!(parsed.segments[0].data.len(), 64);
        assert_eq!(parsed.segments[0].memsz, 64);
        assert_eq!(parsed.pages(), 1);
    }

    #[test]
    fn rejects_bad_headers() {
        assert_eq!(parse(&[0u8; 16]).unwrap_err(), ElfError::TooSmall);
        let mut img = minimal_elf();
        img[0] = 0;
        assert_eq!(parse(&img).unwrap_err(), ElfError::BadMagic);
        let mut img = minimal_elf();
        img[4] = 1;
        assert_eq!(parse(&img).unwrap_err(), ElfError::Not64Bit);
        let mut img = minimal_elf();
        img[5] = 2;
        assert_eq!(parse(&img).unwrap_err(), ElfError::NotLittleEndian);
        let mut img = minimal_elf();
        le16(&mut img, 16, 3); // ET_DYN
        assert_eq!(parse(&img).unwrap_err(), ElfError::NotExecutable);
        let mut img = minimal_elf();
        le16(&mut img, 18, 3);
        assert_eq!(parse(&img).unwrap_err(), ElfError::WrongMachine);
        let mut img = minimal_elf();
        le16(&mut img, 56, 0);
        assert_eq!(parse(&img).unwrap_err(), ElfError::NoLoadSegments);
        let mut img = minimal_elf();
        le16(&mut img, 56, (MAX_PHNUM + 1) as u16);
        assert_eq!(parse(&img).unwrap_err(), ElfError::TooManySegments);
    }

    #[test]
    fn rejects_bad_segments() {
        // Dynamic segment is refused.
        let mut img = minimal_elf();
        le32(&mut img, 64, 2); // PT_DYNAMIC
        assert_eq!(parse(&img).unwrap_err(), ElfError::DynamicOrInterp);
        // p_vaddr != p_paddr + PHYS_MAP_BASE
        let mut img = minimal_elf();
        le64(&mut img, 64 + 16, KERNEL_BASE + PHYS_MAP_BASE + PAGE_SIZE);
        assert!(matches!(parse(&img).unwrap_err(), ElfError::BadSegment(_)));
        // Segment below KERNEL_BASE
        let mut img = minimal_elf();
        le64(&mut img, 64 + 24, KERNEL_BASE - PAGE_SIZE);
        le64(&mut img, 64 + 16, KERNEL_BASE - PAGE_SIZE + PHYS_MAP_BASE);
        assert!(matches!(parse(&img).unwrap_err(), ElfError::BadSegment(_)));
        // Entry outside the segment
        let mut img = minimal_elf();
        le64(&mut img, 24, KERNEL_BASE + PHYS_MAP_BASE + PAGE_SIZE * 4);
        assert_eq!(parse(&img).unwrap_err(), ElfError::EntryOutsideImage);
        // Segment data outside the file
        let mut img = minimal_elf();
        le64(&mut img, 64 + 8, 4096);
        assert!(matches!(parse(&img).unwrap_err(), ElfError::BadSegment(_)));
        // p_filesz > p_memsz
        let mut img = minimal_elf();
        le64(&mut img, 64 + 32, 128);
        assert!(matches!(parse(&img).unwrap_err(), ElfError::BadSegment(_)));
    }

    #[test]
    fn rejects_overlapping_segments() {
        let mut img = minimal_elf();
        // Two PT_LOAD entries: the second overlaps the first.
        let phoff = 64usize;
        le16(&mut img, 56, 2);
        img.resize(phoff + 2 * 56 + 64, 0);
        let seg_off = img.len() - 64;
        le64(&mut img, 24, KERNEL_BASE + PHYS_MAP_BASE + 16);
        le32(&mut img, phoff, 1);
        le64(&mut img, phoff + 8, seg_off as u64);
        le64(&mut img, phoff + 16, KERNEL_BASE + PHYS_MAP_BASE);
        le64(&mut img, phoff + 24, KERNEL_BASE);
        le64(&mut img, phoff + 32, 64);
        le64(&mut img, phoff + 40, 128);
        le64(&mut img, phoff + 48, PAGE_SIZE);
        let ph2 = phoff + 56;
        le32(&mut img, ph2, 1);
        le64(&mut img, ph2 + 8, seg_off as u64);
        le64(&mut img, ph2 + 16, KERNEL_BASE + PHYS_MAP_BASE + 64);
        le64(&mut img, ph2 + 24, KERNEL_BASE + 64);
        le64(&mut img, ph2 + 32, 64);
        le64(&mut img, ph2 + 40, 64);
        le64(&mut img, ph2 + 48, PAGE_SIZE);
        assert_eq!(parse(&img).unwrap_err(), ElfError::OverlappingSegments);
    }

    fn user_image() -> Vec<u8> {
        use snake_user_abi::{
            layout::{ABI_NOTE_NAME, ABI_NOTE_TYPE, USER_BASE},
            USER_ABI_VERSION,
        };
        let mut img = minimal_elf();
        img.resize(4097, 0);
        le64(&mut img, 24, USER_BASE);
        le16(&mut img, 56, 2);
        le32(&mut img, 68, 5);
        le64(&mut img, 72, 4096);
        le64(&mut img, 80, USER_BASE);
        le64(&mut img, 96, 1);
        le64(&mut img, 104, 4096);
        le64(&mut img, 112, 4096);
        img[120..176].fill(0);
        le32(&mut img, 120, 4);
        le64(&mut img, 128, 256);
        le64(&mut img, 152, 24);
        le32(&mut img, 256, 8);
        le32(&mut img, 260, 4);
        le32(&mut img, 264, ABI_NOTE_TYPE);
        img[268..276].copy_from_slice(&ABI_NOTE_NAME);
        le32(&mut img, 276, USER_ABI_VERSION);
        img
    }

    #[test]
    fn user_entry_note_and_load_bounds() {
        let img = user_image();
        let parsed = user::parse(&img).unwrap();
        assert_eq!(parsed.loads[0].data.len(), 1);
        assert_eq!(parsed.loads[0].memsz, 4096);
        for (offset, value) in [(68, 7), (68, 6), (120, 2), (276, 99), (268, 0)] {
            let mut bad = img.clone();
            le32(&mut bad, offset, value);
            assert!(user::parse(&bad).is_err());
        }
        for (offset, value) in [
            (24, parsed.entry + 1),
            (72, u64::MAX),
            (104, u64::MAX),
            (104, 4096 * 2049),
            (80, 0),
        ] {
            let mut bad = img.clone();
            le64(&mut bad, offset, value);
            assert!(user::parse(&bad).is_err());
        }
        assert!(user::parse(&img[..4096]).is_err());
    }

    #[test]
    fn notes_span_headers_and_share_a_segment() {
        let mut img = user_image();
        le16(&mut img, 56, 3);
        img.copy_within(120..176, 176);
        le64(&mut img, 184, 280);
        le64(&mut img, 208, 16);
        // An unrelated record with four name bytes and no descriptor.
        le32(&mut img, 280, 4);
        img[292..296].copy_from_slice(b"GNU\0");
        assert!(user::parse(&img).is_ok());
        le16(&mut img, 56, 2);
        le64(&mut img, 152, 40);
        assert!(user::parse(&img).is_ok());
        le64(&mut img, 168, 16);
        assert!(user::parse(&img).is_err());
        le64(&mut img, 168, 4);
        le64(&mut img, 152, 39);
        assert!(user::parse(&img).is_err());
    }

    #[test]
    fn page_congruence_shared_permissions_and_budget() {
        let mut img = user_image();
        let base = snake_user_abi::layout::USER_BASE;
        img.resize(8193, 0);
        le16(&mut img, 56, 3);
        le64(&mut img, 104, 1);
        img.copy_within(64..120, 176);
        le32(&mut img, 180, 4);
        le64(&mut img, 184, 8191);
        le64(&mut img, 192, base + 4095);
        le64(&mut img, 208, 2);
        le64(&mut img, 216, 2);
        let parsed = user::parse(&img).unwrap();
        assert_eq!(parsed.pages.len(), 2);
        assert_eq!(parsed.pages[0].prot, parsed.loads[0].prot);
        assert_eq!(parsed.pages[1].prot, parsed.loads[1].prot);
        le32(&mut img, 180, 6);
        assert!(user::parse(&img).is_err());
        le32(&mut img, 180, 4);
        le64(&mut img, 184, 8190);
        assert!(user::parse(&img).is_err());
        le64(&mut img, 184, 8191);
        le64(&mut img, 216, 2047 * 4096);
        assert!(user::parse(&img).is_err());
    }

    #[test]
    fn static_metadata_only() {
        let mut img = user_image();
        le16(&mut img, 56, 3);
        img[176..232].fill(0);
        for kind in [0, 6, 0x6474e550, 0x6474e551, 0x6474e552, 0x6474e553] {
            le32(&mut img, 176, kind);
            assert!(user::parse(&img).is_ok());
        }
        le32(&mut img, 180, 1);
        for kind in [2, 3, 7, 0x6474e551, 99] {
            le32(&mut img, 176, kind);
            assert!(user::parse(&img).is_err());
        }
    }

    #[test]
    fn user_rejects_duplicate_notes_and_overlapping_loads() {
        for source in [64, 120] {
            let mut img = user_image();
            le16(&mut img, 56, 3);
            img.copy_within(source..source + 56, 176);
            assert!(user::parse(&img).is_err());
        }
    }
}
