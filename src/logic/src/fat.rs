//! Pure FAT32 helpers: 8.3 short-name encoding/decoding, directory entry
//! field access and end-of-chain classification.
//!
//! The kernel's `fs::fat32` driver owns all block I/O and allocation; these
//! functions operate on the 32-byte directory entry / BPB byte slices so the
//! same code can be exercised by host tests.

pub mod lfn;
use alloc::string::String;

pub const FAT_EOC: u32 = 0x0FFF_FFFF;
pub const FAT_EOC_MIN: u32 = 0x0FFF_FFF8;
pub const FAT_BAD: u32 = 0x0FFF_FFF7;
pub const ATTR_READ_ONLY: u8 = 0x01;
pub const ATTR_VOLUME_ID: u8 = 0x08;
pub const ATTR_DIRECTORY: u8 = 0x10;
pub const ATTR_ARCHIVE: u8 = 0x20;
pub const ATTR_LFN: u8 = 0x0F;

/// Read a little-endian 16-bit field (caller guarantees bounds).
pub fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

/// Read a little-endian 32-bit field (caller guarantees bounds).
pub fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Write a little-endian 16-bit field (caller guarantees bounds).
pub fn wr16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

/// Write a little-endian 32-bit field (caller guarantees bounds).
pub fn wr32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// First cluster of a directory entry (high word at 20, low word at 26).
pub fn entry_cluster(e: &[u8; 32]) -> u32 {
    ((rd16(e, 20) as u32) << 16) | rd16(e, 26) as u32
}

/// File size of a directory entry (32-bit, FAT32 limit 4 GiB - 1).
pub fn entry_size(e: &[u8; 32]) -> u32 {
    rd32(e, 28)
}

/// Store the first cluster into a directory entry.
pub fn set_entry_cluster(e: &mut [u8; 32], cluster: u32) {
    wr16(e, 20, (cluster >> 16) as u16);
    wr16(e, 26, (cluster & 0xFFFF) as u16);
}

/// Store the file size into a directory entry.
pub fn set_entry_size(e: &mut [u8; 32], size: u32) {
    wr32(e, 28, size);
}

/// True when `v` is an end-of-chain FAT marker.
pub fn is_eoc(v: u32) -> bool {
    v >= FAT_EOC_MIN
}

/// Characters allowed in an 8.3 short name (FAT32 spec, uppercase only).
pub fn valid_83_char(b: u8) -> bool {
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

/// Encode an 8.3 name into padded uppercase `(base[8], ext[3])`; `None` when
/// the name is not a valid 8.3 short name.
pub fn parse_83(name: &str) -> Option<([u8; 8], [u8; 3])> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || name == "." || name == ".." {
        return None;
    }
    let mut base = [b' '; 8];
    let mut ext = [b' '; 3];
    let (base_part, ext_part) = match bytes.iter().position(|&b| b == b'.') {
        Some(i) => {
            let rest = &bytes[i + 1..];
            if rest.is_empty() || rest.contains(&b'.') {
                return None;
            }
            (&bytes[..i], rest)
        }
        None => (bytes, &b""[..]),
    };
    if base_part.is_empty() || base_part.len() > 8 || ext_part.len() > 3 {
        return None;
    }
    for (i, &b) in base_part.iter().enumerate() {
        if !valid_83_char(b) {
            return None;
        }
        base[i] = b.to_ascii_uppercase();
    }
    for (i, &b) in ext_part.iter().enumerate() {
        if !valid_83_char(b) {
            return None;
        }
        ext[i] = b.to_ascii_uppercase();
    }
    Some((base, ext))
}

/// True for the "." and ".." directory self-entries (hidden from readdir).
pub fn is_dot_entry(e: &[u8; 32]) -> bool {
    if e[0] != b'.' {
        return false;
    }
    let dots = if e[1] == b'.' { 2 } else { 1 };
    e[dots..8].iter().all(|&b| b == b' ')
}

/// Decode an 8.3 entry name for display (honouring the NT lowercase flags in
/// `NTRes`; non-printable bytes become `?`).
pub fn decode_display(e: &[u8; 32]) -> String {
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
        if b == 0xE5 || !(0x20..0x7F).contains(&b) {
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
            if !(0x20..0x7F).contains(&b) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_83_names() {
        assert_eq!(parse_83("HELLO.TXT").unwrap().0, *b"HELLO   ");
        assert_eq!(parse_83("HELLO.TXT").unwrap().1, *b"TXT");
        assert_eq!(parse_83("readme").unwrap().0, *b"README  ");
        assert_eq!(parse_83("readme").unwrap().1, *b"   ");
        assert_eq!(parse_83("a.b").unwrap().0, *b"A       ");
        assert_eq!(parse_83("a.b").unwrap().1, *b"B  ");
        assert_eq!(parse_83("12345678.123").unwrap().0, *b"12345678");
        assert_eq!(parse_83("12345678.123").unwrap().1, *b"123");
    }

    #[test]
    fn rejects_invalid_83_names() {
        assert!(parse_83("").is_none());
        assert!(parse_83(".").is_none());
        assert!(parse_83("..").is_none());
        assert!(parse_83("123456789").is_none());
        assert!(parse_83("name.toolong").is_none());
        assert!(parse_83("name.").is_none());
        assert!(parse_83("a.b.c").is_none());
        assert!(parse_83(".ext").is_none());
        assert!(parse_83("has space.txt").is_none());
        assert!(parse_83("na/me.txt").is_none());
        assert!(parse_83("caf\u{e9}.txt").is_none());
        assert!(valid_83_char(b'~'));
        assert!(!valid_83_char(b'*'));
    }

    #[test]
    fn entry_fields_round_trip() {
        let mut e = [0u8; 32];
        set_entry_cluster(&mut e, 0x0001_2345);
        assert_eq!(entry_cluster(&e), 0x0001_2345);
        set_entry_cluster(&mut e, 0xFFFF_FFFF);
        assert_eq!(entry_cluster(&e), 0xFFFF_FFFF);
        set_entry_size(&mut e, 0xDEAD_BEEF);
        assert_eq!(entry_size(&e), 0xDEAD_BEEF);
        assert_eq!(rd16(&e, 26), 0xFFFF);
        assert_eq!(rd32(&e, 28), 0xDEAD_BEEF);
    }

    #[test]
    fn eoc_and_bad_markers() {
        assert!(!is_eoc(0));
        assert!(!is_eoc(2));
        assert!(!is_eoc(0x0FFF_FFF6));
        assert!(!is_eoc(FAT_BAD));
        assert!(is_eoc(FAT_EOC_MIN));
        assert!(is_eoc(FAT_EOC));
    }

    #[test]
    fn decodes_display_names() {
        let mut e = [b' '; 32];
        e[0..5].copy_from_slice(b"HELLO");
        e[8..11].copy_from_slice(b"TXT");
        assert_eq!(decode_display(&e), "HELLO.TXT");
        e[12] = 0x08;
        assert_eq!(decode_display(&e), "hello.TXT");
        e[12] = 0x10;
        assert_eq!(decode_display(&e), "HELLO.txt");
        e[12] = 0x18;
        assert_eq!(decode_display(&e), "hello.txt");
        let mut noext = [b' '; 32];
        noext[0..4].copy_from_slice(b"DOCS");
        assert_eq!(decode_display(&noext), "DOCS");
        let mut special = [b' '; 32];
        special[0] = 0x05;
        special[1] = b'A';
        assert_eq!(decode_display(&special), "?A");
        let mut bad = [b' '; 32];
        bad[0] = 0xE5;
        bad[1] = 0x01;
        bad[2] = 0x7F;
        assert_eq!(decode_display(&bad), "???");
    }

    #[test]
    fn detects_dot_entries() {
        let mut e = [b' '; 32];
        e[0] = b'.';
        assert!(is_dot_entry(&e));
        e[1] = b'.';
        assert!(is_dot_entry(&e));
        e[2] = b'X';
        assert!(!is_dot_entry(&e));
        let mut f = [b' '; 32];
        f[0] = b'A';
        assert!(!is_dot_entry(&f));
    }
}
