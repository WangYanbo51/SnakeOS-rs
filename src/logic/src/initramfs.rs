//! Uncompressed cpio `newc` (`070701`) initramfs archive parser.
//!
//! Pure, allocation-checked and byte-slice only: shared by host tests and the
//! kernel's read-only in-memory root filesystem. The whole archive is
//! validated before returning so a truncated or malicious entry can never
//! produce a partially mounted root. Only regular files and directories with
//! safe relative UTF-8 paths are accepted; `TRAILER!!!` must terminate the
//! archive and everything after its aligned data must be zero padding.

use alloc::vec::Vec;

use boot_abi::INITRD_MAX_SIZE;

pub const HEADER_SIZE: usize = 110;
pub const MAGIC: &[u8; 6] = b"070701";
pub const TRAILER: &str = "TRAILER!!!";
/// Fixture file placed at `/HELLO.TXT` by `tools/mkinitramfs.py`.
pub const INITRD_HELLO: &[u8] = b"Hello from initramfs root!\n";
/// Bound on entry count so duplicate/parent checks stay O(N * depth) cheap.
pub const MAX_ENTRIES: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryKind {
    File,
    Directory,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry<'a> {
    /// Relative UTF-8 path without leading or trailing `/` (e.g. `BIN/SH.ELF`).
    pub path: &'a str,
    pub kind: EntryKind,
    pub data: &'a [u8],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParseError {
    TooLarge,
    Truncated,
    BadMagic,
    BadHeader,
    BadName,
    BadPath,
    UnsupportedKind,
    TooManyEntries,
    DuplicatePath,
    FileWithChildren,
    TrailingData,
    NoMemory,
}

fn hex_u32(field: &[u8]) -> Result<u32, ParseError> {
    if field.len() != 8 {
        return Err(ParseError::BadHeader);
    }
    let mut value = 0u32;
    for &b in field {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return Err(ParseError::BadHeader),
        };
        value = value
            .checked_mul(16)
            .and_then(|v| v.checked_add(u32::from(digit)))
            .ok_or(ParseError::BadHeader)?;
    }
    Ok(value)
}

fn align4(value: usize) -> Option<usize> {
    value.checked_add(3).map(|v| v & !3)
}

fn valid_path(path: &str) -> bool {
    if path.len() >= crate::path::MAX_PATH_LEN
        || path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
    {
        return false;
    }
    path.split('/').all(|part| {
        part.len() <= crate::path::MAX_COMPONENT_LEN
            && !part.is_empty()
            && part != "."
            && part != ".."
    })
}

/// Parse and validate an entire uncompressed cpio `newc` archive.
/// Entry order matches the archive; every `path` is unique and relative.
pub fn parse(bytes: &[u8]) -> Result<Vec<Entry<'_>>, ParseError> {
    if bytes.len() > INITRD_MAX_SIZE as usize {
        return Err(ParseError::TooLarge);
    }
    let mut out = Vec::new();
    let mut offset = 0usize;

    loop {
        let hdr_end = offset
            .checked_add(HEADER_SIZE)
            .ok_or(ParseError::Truncated)?;
        let header = bytes.get(offset..hdr_end).ok_or(ParseError::Truncated)?;
        if &header[0..6] != MAGIC {
            return Err(ParseError::BadMagic);
        }
        let mut fields = [0u32; 13];
        for (i, slot) in fields.iter_mut().enumerate() {
            *slot = hex_u32(&header[6 + i * 8..14 + i * 8])?;
        }
        let mode = fields[1];
        let filesize = fields[6] as usize;
        let namesize = fields[11] as usize;
        if fields[12] != 0 || namesize < 2 {
            return Err(ParseError::BadHeader);
        }

        let name_start = hdr_end;
        let name_end = name_start
            .checked_add(namesize)
            .ok_or(ParseError::Truncated)?;
        let raw_name = bytes
            .get(name_start..name_end)
            .ok_or(ParseError::Truncated)?;
        if raw_name[namesize - 1] != 0 || raw_name[..namesize - 1].contains(&0) {
            return Err(ParseError::BadName);
        }
        let name =
            core::str::from_utf8(&raw_name[..namesize - 1]).map_err(|_| ParseError::BadName)?;

        let data_start = align4(name_end).ok_or(ParseError::Truncated)?;
        let data_end = data_start
            .checked_add(filesize)
            .ok_or(ParseError::Truncated)?;
        let data = bytes
            .get(data_start..data_end)
            .ok_or(ParseError::Truncated)?;
        offset = align4(data_end).ok_or(ParseError::Truncated)?;
        if offset > bytes.len() {
            return Err(ParseError::Truncated);
        }

        if name == TRAILER {
            if bytes[offset..].iter().any(|&b| b != 0) {
                return Err(ParseError::TrailingData);
            }
            break;
        }

        if name.len() > snake_user_abi::layout::MAX_PATH || !valid_path(name) {
            return Err(ParseError::BadPath);
        }
        let kind = match mode & 0o170000 {
            0o040000 if filesize == 0 => EntryKind::Directory,
            0o100000 => EntryKind::File,
            _ => return Err(ParseError::UnsupportedKind),
        };
        if out.len() >= MAX_ENTRIES {
            return Err(ParseError::TooManyEntries);
        }
        if out.iter().any(|e: &Entry<'_>| e.path == name) {
            return Err(ParseError::DuplicatePath);
        }
        out.try_reserve(1).map_err(|_| ParseError::NoMemory)?;
        out.push(Entry {
            path: name,
            kind,
            data,
        });
    }

    // A regular file must never be an ancestor directory of another entry.
    for entry in &out {
        for (i, _) in entry.path.match_indices('/') {
            let prefix = &entry.path[..i];
            if let Some(parent) = out.iter().find(|p| p.path == prefix) {
                if parent.kind != EntryKind::Directory {
                    return Err(ParseError::FileWithChildren);
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    struct Builder {
        data: Vec<u8>,
    }

    impl Builder {
        fn new() -> Self {
            Self { data: Vec::new() }
        }

        fn hex8(out: &mut Vec<u8>, value: u32) {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            for shift in (0..8).rev() {
                out.push(HEX[((value >> (shift * 4)) & 0xf) as usize]);
            }
        }

        fn entry(&mut self, name: &str, mode: u32, body: &[u8]) {
            self.data.extend_from_slice(MAGIC);
            let values = [
                1u32,
                mode,
                0,
                0,
                2,
                0,
                body.len() as u32,
                0,
                0,
                0,
                0,
                name.len() as u32 + 1,
                0,
            ];
            for v in values {
                Self::hex8(&mut self.data, v);
            }
            self.data.extend_from_slice(name.as_bytes());
            self.data.push(0);
            while self.data.len() % 4 != 0 {
                self.data.push(0);
            }
            self.data.extend_from_slice(body);
            while self.data.len() % 4 != 0 {
                self.data.push(0);
            }
        }

        fn finish(mut self) -> Vec<u8> {
            self.entry(TRAILER, 0, b"");
            while self.data.len() % 512 != 0 {
                self.data.push(0);
            }
            self.data
        }
    }

    fn sample() -> Vec<u8> {
        let mut b = Builder::new();
        b.entry("BIN", 0o040755, b"");
        b.entry("BIN/SH.ELF", 0o100755, b"\x7fELFsh");
        b.entry("init", 0o100755, b"\x7fELFin");
        b.finish()
    }

    #[test]
    fn parses_files_and_dirs() {
        let bytes = sample();
        let entries = parse(&bytes).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, "BIN");
        assert_eq!(entries[0].kind, EntryKind::Directory);
        assert_eq!(entries[1].path, "BIN/SH.ELF");
        assert_eq!(entries[1].data, b"\x7fELFsh");
        assert_eq!(entries[2].path, "init");
        assert_eq!(entries[2].data, b"\x7fELFin");
    }

    #[test]
    fn rejects_bad_magic_hex_and_trailer() {
        let mut bytes = sample();
        bytes[0] = b'0' + 2;
        assert_eq!(parse(&bytes), Err(ParseError::BadMagic));

        let mut bytes = sample();
        bytes[20] = b'z';
        assert_eq!(parse(&bytes), Err(ParseError::BadHeader));

        // Archive with entries but no TRAILER!!! record must be rejected.
        let mut b = Builder::new();
        b.entry("init", 0o100755, b"abc");
        assert_eq!(parse(&b.data), Err(ParseError::Truncated));
    }

    #[test]
    fn rejects_truncation_and_size_overflow() {
        let bytes = sample();
        // Last MAGIC marks the TRAILER!!! header; cutting inside it or its
        // padding before the end of its data is always a truncation.
        let last_magic = bytes.windows(6).rposition(|w| w == MAGIC).unwrap();
        for cut in [10, 109, 120, last_magic + 50, last_magic + 115] {
            assert!(
                parse(&bytes[..cut]).is_err(),
                "cut {cut} unexpectedly parsed"
            );
        }
        // Cutting only zero padding after TRAILER!!! stays valid.
        let unpadded_end = last_magic + HEADER_SIZE;
        let trailer_end = unpadded_end + (TRAILER.len() + 1) + 3 & !3;
        assert!(parse(&bytes[..trailer_end]).is_ok());
        let mut huge = sample();
        // filesize field is header offset 54..62.
        huge[54..62].copy_from_slice(b"ffffffff");
        assert!(matches!(
            parse(&huge),
            Err(ParseError::Truncated | ParseError::UnsupportedKind)
        ));
        let oversized = vec![0u8; INITRD_MAX_SIZE as usize + 1];
        assert_eq!(parse(&oversized), Err(ParseError::TooLarge));
    }

    #[test]
    fn rejects_unsafe_paths_links_duplicates_and_file_parents() {
        for bad in ["../x", "a/../b", "/abs", "a//b", "./x", "a/."] {
            let mut b = Builder::new();
            b.entry(bad, 0o100755, b"x");
            assert_eq!(parse(&b.finish()), Err(ParseError::BadPath), "path {bad:?}");
        }
        let mut empty_name = Builder::new();
        empty_name.entry("", 0o100755, b"x");
        assert_eq!(parse(&empty_name.finish()), Err(ParseError::BadHeader));

        let mut link = Builder::new();
        link.entry("link", 0o120777, b"target");
        assert_eq!(parse(&link.finish()), Err(ParseError::UnsupportedKind));

        let mut dir_size = Builder::new();
        dir_size.entry("dir", 0o040755, b"no");
        assert_eq!(parse(&dir_size.finish()), Err(ParseError::UnsupportedKind));

        let mut dup = Builder::new();
        dup.entry("a", 0o100644, b"1");
        dup.entry("a", 0o100644, b"2");
        assert_eq!(parse(&dup.finish()), Err(ParseError::DuplicatePath));

        let mut fp = Builder::new();
        fp.entry("a", 0o100644, b"1");
        fp.entry("a/b", 0o100644, b"2");
        assert_eq!(parse(&fp.finish()), Err(ParseError::FileWithChildren));

        let mut non_zero_tail = sample();
        let last = non_zero_tail.len() - 1;
        non_zero_tail[last] = 1;
        assert_eq!(parse(&non_zero_tail), Err(ParseError::TrailingData));

        let mut non_utf8 = sample();
        // Name starts at byte 110; an invalid UTF-8 lead byte is rejected.
        non_utf8[110] = 0xff;
        assert_eq!(parse(&non_utf8), Err(ParseError::BadName));
    }

    #[test]
    fn allows_implicit_directories() {
        let mut c = Builder::new();
        c.entry("bin/init", 0o100755, b"ok");
        let bytes = c.finish();
        let entries = parse(&bytes).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "bin/init");
    }
}
