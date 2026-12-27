//! VFAT directory records. A long name belongs only to the immediately
//! following short entry with matching checksum and complete ordinal sequence.
use super::{rd16, valid_83_char, wr16, ATTR_LFN};
use crate::path::MAX_COMPONENT_LEN;
use alloc::string::String;

const POS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
pub const MAX_SLOTS: usize = 20;

pub fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_COMPONENT_LEN
        && !name.ends_with([' ', '.'])
        && !name
            .chars()
            .any(|c| c.is_control() || "\"*/:<>?\\|".contains(c) || c == '\u{ffff}')
}

// One-to-one Unicode uppercase, without normalization or multi-scalar expansion.
pub fn same_name(a: &str, b: &str) -> bool {
    fn fold(c: char) -> char {
        let mut upper = c.to_uppercase();
        let first = upper.next().unwrap_or(c);
        if upper.next().is_none() {
            first
        } else {
            c
        }
    }
    a.chars().map(fold).eq(b.chars().map(fold))
}

pub fn checksum(short: &[u8; 32]) -> u8 {
    short[..11]
        .iter()
        .fold(0u8, |sum, b| sum.rotate_right(1).wrapping_add(*b))
}

pub struct Records {
    units: [u16; MAX_SLOTS * 13],
    count: usize,
    next: usize,
    sum: u8,
}

impl Records {
    pub const EMPTY: Self = Self {
        units: [0; MAX_SLOTS * 13],
        count: 0,
        next: 0,
        sum: 0,
    };

    pub fn encode(name: &str, short: &[u8; 32]) -> Option<Self> {
        if !valid(name) {
            return None;
        }
        let mut s = Self::EMPTY;
        let mut len = 0;
        for unit in name.encode_utf16() {
            s.units[len] = unit;
            len += 1;
        }
        s.count = len.div_ceil(13);
        s.units[len + 1..].fill(0xffff);
        s.sum = checksum(short);
        Some(s)
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn records(&self) -> impl Iterator<Item = [u8; 32]> + '_ {
        (1..=self.count).rev().map(|n| {
            let mut e = [0; 32];
            e[0] = n as u8 | if n == self.count { 0x40 } else { 0 };
            e[11] = ATTR_LFN;
            e[13] = self.sum;
            for (i, pos) in POS.iter().enumerate() {
                wr16(&mut e, *pos, self.units[(n - 1) * 13 + i]);
            }
            e
        })
    }

    pub fn push(&mut self, e: &[u8; 32]) {
        let n = (e[0] & 0x3f) as usize;
        if e[0] & 0x40 != 0 {
            self.count = n;
            self.next = n;
            self.sum = e[13];
        }
        if n == 0
            || n > MAX_SLOTS
            || n != self.next
            || e[0] & 0x80 != 0
            || e[11] != ATTR_LFN
            || e[12] != 0
            || e[13] != self.sum
            || rd16(e, 26) != 0
        {
            self.count = 0;
            self.next = 0;
            return;
        }
        self.next -= 1;
        for (i, pos) in POS.iter().enumerate() {
            self.units[(n - 1) * 13 + i] = rd16(e, *pos);
        }
    }

    pub fn take(&mut self, short: &[u8; 32]) -> Option<String> {
        let count = core::mem::take(&mut self.count);
        let missing = core::mem::take(&mut self.next);
        if count == 0 || missing != 0 || checksum(short) != self.sum {
            return None;
        }
        let data = &self.units[..count * 13];
        let len = data.iter().position(|&v| v == 0).unwrap_or(data.len());
        if len > 255 || len <= (count - 1) * 13 || data.iter().skip(len + 1).any(|&u| u != 0xffff) {
            return None;
        }
        let name = String::from_utf16(&data[..len]).ok()?;
        valid(&name).then_some(name)
    }
}

/// Build an ASCII ~n alias. The caller checks uniqueness against both namespaces.
pub fn alias(name: &str, mut number: usize) -> [u8; 11] {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let mut out = [b' '; 11];
    let mut digits = [0; 6];
    let mut n = 0;
    while number != 0 && n < digits.len() {
        digits[n] = b'0' + (number % 10) as u8;
        number /= 10;
        n += 1;
    }
    let clean = |c: char| {
        if c.is_ascii() && valid_83_char(c as u8) {
            c.to_ascii_uppercase() as u8
        } else {
            b'_'
        }
    };
    let mut at = 0;
    for c in stem.chars().filter(|c| !matches!(c, ' ' | '.')).take(7 - n) {
        out[at] = clean(c);
        at += 1;
    }
    if at == 0 {
        out[0] = b'_';
        at = 1;
    }
    out[at] = b'~';
    for (i, d) in digits[..n].iter().rev().enumerate() {
        out[at + 1 + i] = *d;
    }
    for (i, c) in ext.chars().take(3).enumerate() {
        out[8 + i] = clean(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    #[test]
    fn round_trip_and_boundaries() {
        let short = [0; 32];
        for name in [
            "abcdefghijklm",
            "abcdefghijkl\u{1f40d}.rs",
            "a b.c",
            "\u{4e2d}\u{6587}.txt",
            &"x".repeat(255),
        ] {
            let mut reader = Records::EMPTY;
            for e in Records::encode(name, &short).unwrap().records() {
                reader.push(&e)
            }
            assert_eq!(reader.take(&short).as_deref(), Some(name));
            assert!(reader.take(&short).is_none());
        }
        for bad in ["", "a/b", "a.", "a?", "b ", &"x".repeat(256)] {
            assert!(Records::encode(bad, &short).is_none());
        }
    }
    #[test]
    fn invalid_chains_do_not_attach() {
        let short = [0; 32];
        let records: Vec<_> = Records::encode("long enough for two", &short)
            .unwrap()
            .records()
            .collect();
        for (idx, field, value) in [
            (0, 0, 0x55),
            (0, 0, 2),
            (1, 0, 2),
            (1, 13, 3),
            (1, 26, 1),
            (0, 30, 0),
            (1, 2, 0xd8),
        ] {
            let mut bad = records.clone();
            bad[idx][field] = value;
            let mut r = Records::EMPTY;
            for e in bad {
                r.push(&e)
            }
            assert!(r.take(&short).is_none());
        }
    }
    #[test]
    fn aliases_and_case() {
        assert_eq!(&alias("Long file name.txt", 12), b"LONGF~12TXT");
        assert!(same_name("Herr\u{e9}.txt", "HERR\u{c9}.TXT"));
        assert!(!same_name("ss", "\u{df}"));
        assert!(!same_name("\u{e9}", "e\u{301}"));
    }
}
