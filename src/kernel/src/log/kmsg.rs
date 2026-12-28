//! Absolute byte offsets let independent readers share bounded history.
//! Access is serialized by the parent log guard. No FD or user memory here.
use core::fmt::{self, Write};

pub(super) struct History<const N: usize> {
    bytes: [u8; N],
    start: u64,
    end: u64,
    skipping: bool,
}

impl<const N: usize> History<N> {
    pub(super) const fn new() -> Self {
        Self {
            bytes: [0; N],
            start: 0,
            end: 0,
            skipping: false,
        }
    }

    pub(super) fn bounds(&self) -> (u64, u64) {
        (self.start, self.end)
    }

    fn push(&mut self, b: u8) {
        if self.skipping {
            return;
        }
        if self.end - self.start == N as u64 {
            // Evict complete lines, never expose a torn prefix at open.
            loop {
                let old = self.bytes[self.start as usize % N];
                self.start += 1;
                if old == b'\n' {
                    break;
                }
                if self.start == self.end {
                    // Even the current record does not fit.
                    self.skipping = true;
                    return;
                }
            }
        }
        self.bytes[self.end as usize % N] = b;
        self.end += 1;
    }

    pub(super) fn finish(&mut self) {
        self.push(b'\n');
        self.skipping = false;
    }

    /// On overrun return a new, line-aligned cursor. A snapshot never
    /// crosses its original high water mark, even after a complete wrap.
    pub(super) fn read(&self, offset: u64, limit: u64, out: &mut [u8]) -> Result<usize, u64> {
        let end = self.end.min(limit);
        if offset >= end {
            return Ok(0);
        }
        if offset < self.start {
            return Err(self.start.min(end));
        }
        let n = out.len().min((end - offset) as usize);
        let i = offset as usize % N;
        let first = n.min(N - i);
        out[..first].copy_from_slice(&self.bytes[i..i + first]);
        out[first..n].copy_from_slice(&self.bytes[..n - first]);
        Ok(n)
    }
}

impl<const N: usize> Write for History<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            // One record per log call. Never replay terminal escape bytes.
            self.push(if b.is_ascii_control() { b' ' } else { b });
        }
        Ok(())
    }
}

#[cfg(feature = "selftest")]
pub(super) fn selftest() {
    let mut h = History::<12>::new();
    let mut out = [0; 16];
    for s in ["abc", "def", "ghi", "jkl"] {
        h.write_str(s).unwrap();
        h.finish();
    }
    assert_eq!(h.bounds(), (4, 16));
    assert_eq!(h.read(0, 12, &mut out), Err(4));
    assert_eq!(h.read(4, 12, &mut out), Ok(8));
    assert_eq!(&out[..8], b"def\nghi\n");
    assert_eq!(h.read(10, u64::MAX, &mut out), Ok(6));
    assert_eq!(&out[..6], b"i\njkl\n");
    h.write_str("this entry will not fit").unwrap();
    h.finish();
    assert_eq!(h.read(4, 12, &mut out), Err(12));
    h.write_str("x\x1by").unwrap();
    h.finish();
    let (start, end) = h.bounds();
    assert_eq!(h.read(start, end, &mut out), Ok(4));
    assert_eq!(&out[..4], b"x y\n");
}
