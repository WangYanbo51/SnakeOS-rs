//! Bounded canonical input. A completed line stays available until the
//! reader commits the bytes actually copied to user space.
pub struct Line {
    bytes: [u8; 256],
    start: usize,
    end: usize,
    complete: bool,
}
impl Default for Line {
    fn default() -> Self {
        Self {
            bytes: [0; 256],
            start: 0,
            end: 0,
            complete: false,
        }
    }
}
impl Line {
    pub fn ready(&self) -> bool {
        self.complete
    }
    pub fn remaining(&self) -> &[u8] {
        &self.bytes[self.start..self.end]
    }
    pub fn consume(&mut self, n: usize) {
        assert!(self.complete && n <= self.end - self.start);
        self.start += n;
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
            self.complete = false;
        }
    }
    pub fn push(&mut self, b: u8, mut echo: impl FnMut(&[u8])) {
        assert!(!self.complete);
        match b {
            4 => self.complete = true,
            8 | 127 | 21 => {
                while self.end != 0 {
                    self.end -= 1;
                    echo(b"\x08 \x08");
                    if b != 21 {
                        break;
                    }
                }
            }
            b'\n' | b'\r' => {
                self.bytes[self.end] = b'\n';
                self.end += 1;
                self.complete = true;
                echo(b"\n");
            }
            b' '..=b'~' | b'\t' if self.end < self.bytes.len() - 1 => {
                self.bytes[self.end] = b;
                self.end += 1;
                echo(&[b]);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_short_read_and_eof() {
        let mut l = Line::default();
        for &b in b"ab\x08c" {
            l.push(b, |_| {});
        }
        assert!(!l.ready());
        l.push(4, |_| {});
        assert!(l.ready());
        assert_eq!(l.remaining(), b"ac");
        l.consume(1);
        assert_eq!(l.remaining(), b"c");
        l.consume(1);
        assert!(!l.ready());
        l.push(4, |_| {});
        assert!(l.ready() && l.remaining().is_empty());
        l.consume(0);
        assert!(!l.ready());
    }
    #[test]
    fn erase_and_reserve_newline() {
        let mut l = Line::default();
        let mut erased = 0;
        for &b in b"\x08abc\x15" {
            l.push(b, |s| {
                if s == b"\x08 \x08" {
                    erased += 1
                }
            });
        }
        assert_eq!(erased, 3);
        for _ in 0..300 {
            l.push(b'a', |_| {});
        }
        l.push(b'\n', |_| {});
        assert_eq!(l.remaining().len(), 256);
        assert_eq!(l.remaining().last(), Some(&b'\n'));
    }
}
