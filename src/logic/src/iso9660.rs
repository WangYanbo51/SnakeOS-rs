//! Pure ISO-9660 parsing helpers: primary volume descriptor validation and
//! directory record iteration. The UEFI loader does the block I/O; these
//! functions only inspect the 2048-byte ISO blocks.

/// ISO-9660 logical block size (bytes).
pub const ISO_BLOCK: usize = 2048;
/// LBA of the primary volume descriptor.
pub const PVD_LBA: u64 = 16;
/// Upper bound for a directory extent (sanity check).
pub const MAX_DIR_BYTES: usize = 1024 * 1024;
/// Upper bound for `/KERNEL.ELF` (sanity check).
pub const MAX_KERNEL_BYTES: usize = 64 * 1024 * 1024;

/// Why an ISO block was rejected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IsoParseError {
    NotIso9660,
    BadStructure,
    TooLarge,
}

/// Root directory record extracted from the primary volume descriptor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pvd {
    pub root_extent: u64,
    pub root_size: usize,
}

fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Validate the PVD header (`CD001`, version 1, 2048-byte logical blocks) and
/// return the root directory extent.
pub fn parse_pvd(block: &[u8]) -> Result<Pvd, IsoParseError> {
    if block.len() < ISO_BLOCK {
        return Err(IsoParseError::BadStructure);
    }
    if block[0] != 1 || &block[1..6] != b"CD001" || block[6] != 1 {
        return Err(IsoParseError::NotIso9660);
    }
    if u16::from_le_bytes([block[128], block[129]]) != ISO_BLOCK as u16 {
        return Err(IsoParseError::NotIso9660);
    }
    // Root directory record: 34 bytes at offset 156 in the PVD.
    let root_len = block[156] as usize;
    if root_len < 34 {
        return Err(IsoParseError::BadStructure);
    }
    let root_extent = u64::from(le32(&block[158..162]));
    let root_size = le32(&block[166..170]) as usize;
    Ok(Pvd {
        root_extent,
        root_size,
    })
}

/// One directory record parsed from a directory block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DirRecord<'a> {
    pub extent: u64,
    pub size: usize,
    pub is_dir: bool,
    /// File identifier without the `;1` version suffix handling; `None` when
    /// the identifier length runs past the record.
    pub ident: Option<&'a [u8]>,
}

/// Parse the directory record starting at `off` in a 2048-byte directory
/// block. `Ok(None)` means the zero-length end padding was reached; the
/// returned offset is the start of the next record.
pub fn next_record<'a>(
    block: &'a [u8],
    off: usize,
) -> Result<Option<(DirRecord<'a>, usize)>, IsoParseError> {
    if off >= block.len() {
        return Ok(None);
    }
    let len = block[off] as usize;
    if len == 0 {
        return Ok(None);
    }
    if len < 34 || off + len > block.len() {
        return Err(IsoParseError::BadStructure);
    }
    let rec = &block[off..off + len];
    let ident_len = rec[32] as usize;
    let ident = if 33 + ident_len <= len {
        Some(&rec[33..33 + ident_len])
    } else {
        None
    };
    let record = DirRecord {
        extent: u64::from(le32(&rec[2..6])),
        size: le32(&rec[10..14]) as usize,
        is_dir: rec[25] & 0x02 != 0,
        ident,
    };
    Ok(Some((record, off + len)))
}

/// ISO-9660 identifiers are uppercase and carry a `;1` version suffix.
pub fn is_kernel_ident(ident: &[u8]) -> bool {
    let name = match ident.iter().position(|&b| b == b';') {
        Some(pos) => &ident[..pos],
        None => ident,
    };
    name.len() == 10 && name.eq_ignore_ascii_case(b"KERNEL.ELF")
}

/// `/INITRD.IMG` directory identifier (with or without `;1`).
pub fn is_initrd_ident(ident: &[u8]) -> bool {
    let name = match ident.iter().position(|&b| b == b';') {
        Some(pos) => &ident[..pos],
        None => ident,
    };
    name.len() == 10 && name.eq_ignore_ascii_case(b"INITRD.IMG")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pvd_block() -> [u8; ISO_BLOCK] {
        let mut b = [0u8; ISO_BLOCK];
        b[0] = 1;
        b[1..6].copy_from_slice(b"CD001");
        b[6] = 1;
        b[128..130].copy_from_slice(&(ISO_BLOCK as u16).to_le_bytes());
        b[156] = 34;
        b[158..162].copy_from_slice(&16u32.to_le_bytes());
        b[166..170].copy_from_slice(&2048u32.to_le_bytes());
        b
    }

    fn push_record(
        block: &mut [u8],
        off: usize,
        ident: &[u8],
        extent: u32,
        size: u32,
        is_dir: bool,
    ) -> usize {
        let len = 33 + ident.len() + (1 - ident.len() % 2);
        let rec = &mut block[off..off + len];
        rec[0] = len as u8;
        rec[2..6].copy_from_slice(&extent.to_le_bytes());
        rec[10..14].copy_from_slice(&size.to_le_bytes());
        rec[25] = if is_dir { 0x02 } else { 0 };
        rec[32] = ident.len() as u8;
        rec[33..33 + ident.len()].copy_from_slice(ident);
        len
    }

    #[test]
    fn parses_pvd() {
        let b = pvd_block();
        assert_eq!(
            parse_pvd(&b),
            Ok(Pvd {
                root_extent: 16,
                root_size: 2048
            })
        );
    }

    #[test]
    fn rejects_bad_pvd() {
        let mut b = pvd_block();
        b[0] = 2;
        assert_eq!(parse_pvd(&b), Err(IsoParseError::NotIso9660));
        let mut b = pvd_block();
        b[1] = b'X';
        assert_eq!(parse_pvd(&b), Err(IsoParseError::NotIso9660));
        let mut b = pvd_block();
        b[128] = 0;
        b[129] = 0;
        assert_eq!(parse_pvd(&b), Err(IsoParseError::NotIso9660));
        let mut b = pvd_block();
        b[156] = 10;
        assert_eq!(parse_pvd(&b), Err(IsoParseError::BadStructure));
        assert_eq!(parse_pvd(&[0u8; 100]), Err(IsoParseError::BadStructure));
    }

    #[test]
    fn walks_directory_records() {
        let mut b = [0u8; ISO_BLOCK];
        let mut off = 0usize;
        off += push_record(&mut b, off, b"\0", 16, 2048, true);
        off += push_record(&mut b, off, b"\x01", 16, 2048, true);
        off += push_record(&mut b, off, b"DOCS", 20, 512, true);
        let _ = push_record(&mut b, off, b"KERNEL.ELF;1", 42, 1000, false);

        let (r0, next0) = next_record(&b, 0).unwrap().unwrap();
        assert!(r0.is_dir);
        assert_eq!(r0.ident, Some(&b"\0"[..]));
        let (r1, next1) = next_record(&b, next0).unwrap().unwrap();
        assert!(r1.is_dir);
        let (r2, next2) = next_record(&b, next1).unwrap().unwrap();
        assert_eq!(r2.ident, Some(&b"DOCS"[..]));
        let (r3, next3) = next_record(&b, next2).unwrap().unwrap();
        assert!(!r3.is_dir);
        assert_eq!(r3.extent, 42);
        assert_eq!(r3.size, 1000);
        assert!(is_kernel_ident(r3.ident.unwrap()));
        assert_eq!(next_record(&b, next3).unwrap(), None);
        assert_eq!(next_record(&b, ISO_BLOCK).unwrap(), None);
    }

    #[test]
    fn rejects_malformed_records() {
        let mut b = [0u8; ISO_BLOCK];
        b[0] = 10; // shorter than the 34-byte minimum
        assert_eq!(next_record(&b, 0), Err(IsoParseError::BadStructure));
        let mut b = [0u8; ISO_BLOCK];
        let off = ISO_BLOCK - 100;
        b[off] = 200; // runs past the block
        assert_eq!(next_record(&b, off), Err(IsoParseError::BadStructure));
        let mut b = [0u8; ISO_BLOCK];
        b[0] = 34;
        b[32] = 200; // identifier runs past the record
        let (rec, _) = next_record(&b, 0).unwrap().unwrap();
        assert_eq!(rec.ident, None);
    }

    #[test]
    fn matches_kernel_identifier() {
        assert!(is_kernel_ident(b"KERNEL.ELF;1"));
        assert!(is_kernel_ident(b"kernel.elf"));
        assert!(is_kernel_ident(b"KERNEL.ELF"));
        assert!(!is_kernel_ident(b"KERNEL.ELF2;1"));
        assert!(!is_kernel_ident(b"KERNEL;1"));
        assert!(!is_kernel_ident(b"EFI/BOOT/BOOTX64.EFI;1"));
        assert!(!is_kernel_ident(b""));
        assert!(is_initrd_ident(b"INITRD.IMG;1"));
        assert!(is_initrd_ident(b"initrd.img"));
        assert!(!is_initrd_ident(b"INITRD.IMG2;1"));
        assert!(!is_initrd_ident(b"KERNEL.ELF;1"));
    }
}
