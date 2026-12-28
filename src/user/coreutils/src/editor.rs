//! UTF-8 byte offsets always point between scalars and never inside CRLF.
use snake_font::columns;
use snake_user_libc::{
    errno::{EFBIG, EINVAL},
    Errno,
};

pub struct Document<'a> {
    data: &'a mut [u8],
    len: usize,
    pos: usize,
    crlf: bool,
    pub dirty: bool,
}
pub fn display(c: char) -> char {
    if c.is_control() {
        ' '
    } else {
        c
    }
}
pub fn width(c: char) -> usize {
    if c == '\t' {
        4
    } else {
        columns(display(c))
    }
}
fn cells(s: &str) -> usize {
    s.chars().map(width).sum()
}
impl<'a> Document<'a> {
    pub fn new(data: &'a mut [u8], len: usize) -> Result<Self, Errno> {
        let s = core::str::from_utf8(data.get(..len).ok_or(EFBIG)?).map_err(|_| EINVAL)?;
        if s.contains('\0') {
            return Err(EINVAL);
        }
        let crlf = s.contains("\r\n");
        Ok(Self {
            data,
            len,
            pos: 0,
            crlf,
            dirty: false,
        })
    }
    pub fn text(&self) -> &str {
        // SAFETY: new validates the initial bytes. replace only splices valid
        // strings at scalar boundaries and the storage is exclusively borrowed.
        unsafe { core::str::from_utf8_unchecked(&self.data[..self.len]) }
    }
    fn start(&self) -> usize {
        self.text()[..self.pos].rfind('\n').map_or(0, |i| i + 1)
    }
    fn end(&self) -> usize {
        let tail = &self.text()[self.pos..];
        self.pos
            + tail
                .find('\n')
                .map_or(tail.len(), |i| i - usize::from(tail[..i].ends_with('\r')))
    }
    pub fn cursor(&self) -> (usize, usize) {
        (
            self.text().as_bytes()[..self.pos]
                .iter()
                .filter(|&&b| b == b'\n')
                .count(),
            cells(&self.text()[self.start()..self.pos]),
        )
    }
    fn prev(&self) -> usize {
        let s = &self.text()[..self.pos];
        if s.ends_with("\r\n") {
            self.pos - 2
        } else {
            s.char_indices().next_back().map_or(0, |p| p.0)
        }
    }
    fn next(&self) -> usize {
        let s = &self.text()[self.pos..];
        self.pos
            + if s.starts_with("\r\n") {
                2
            } else {
                s.chars().next().map_or(0, char::len_utf8)
            }
    }
    fn vertical(&mut self, down: bool) {
        let col = cells(&self.text()[self.start()..self.pos]);
        if down {
            let end = self.end();
            if end == self.len {
                return;
            }
            self.pos = end;
            self.pos = self.next();
        } else {
            let start = self.start();
            if start == 0 {
                return;
            }
            self.pos = start;
            self.pos = self.prev();
            self.pos = self.start();
        }
        let mut remaining = col;
        let n = self.text()[self.pos..self.end()]
            .chars()
            .take_while(|&ch| {
                if width(ch) > remaining {
                    return false;
                }
                remaining -= width(ch);
                true
            })
            .map(char::len_utf8)
            .sum::<usize>();
        self.pos += n;
    }
    fn replace(&mut self, a: usize, b: usize, s: &str) -> Result<(), Errno> {
        let len = self.len - (b - a) + s.len();
        if len > self.data.len() {
            return Err(EFBIG);
        }
        if a == b && s.is_empty() {
            return Ok(());
        }
        self.pos = a + s.len();
        self.data.copy_within(b..self.len, self.pos);
        self.data[a..self.pos].copy_from_slice(s.as_bytes());
        self.len = len;
        self.dirty = true;
        // Deleting the last character between CR and LF can form a new pair.
        if self.text()[..self.pos].ends_with('\r') && self.text()[self.pos..].starts_with('\n') {
            self.pos += 1
        }
        Ok(())
    }
    pub fn key(&mut self, key: Key) -> Result<(), Errno> {
        match key {
            Key::Left => self.pos = self.prev(),
            Key::Right => self.pos = self.next(),
            Key::Home => self.pos = self.start(),
            Key::End => self.pos = self.end(),
            Key::Up => self.vertical(false),
            Key::Down => self.vertical(true),
            Key::Delete => self.replace(self.pos, self.next(), "")?,
            Key::Back => self.replace(self.prev(), self.pos, "")?,
            Key::Char('\n') => {
                self.replace(self.pos, self.pos, if self.crlf { "\r\n" } else { "\n" })?
            }
            Key::Char(c) => self.replace(self.pos, self.pos, c.encode_utf8(&mut [0; 4]))?,
            _ => (),
        }
        Ok(())
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Delete,
    Back,
    Save,
    Quit,
}
#[derive(Default)]
pub struct Keys {
    state: u8,
    utf: snake_font::Utf8,
}
impl Keys {
    pub fn feed(&mut self, b: u8) -> Option<Key> {
        use Key::*;
        if b == 27 {
            self.state = 1;
            return None;
        }
        match core::mem::take(&mut self.state) {
            1 if b == b'[' => {
                self.state = 2;
                None
            }
            2 => match b {
                b'A' => Some(Up),
                b'B' => Some(Down),
                b'C' => Some(Right),
                b'D' => Some(Left),
                b'H' => Some(Home),
                b'F' => Some(End),
                b'3' => {
                    self.state = 3;
                    None
                }
                0x20..=0x3f => {
                    self.state = 4;
                    None
                }
                _ => None,
            },
            3 if b == b'~' => Some(Delete),
            3 | 4 if b < 0x40 => {
                self.state = 4;
                None
            }
            0 => match b {
                17 => Some(Quit),
                19 => Some(Save),
                8 | 127 => Some(Back),
                10 | 13 => Some(Char('\n')),
                9 => Some(Char('\t')),
                0..=31 => None,
                _ => {
                    let mut k = None;
                    self.utf.feed(b, |c| k = Some(Char(c)));
                    k
                }
            },
            _ => None,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_and_crlf() {
        let mut buf = [0; 32];
        let s = "中x\r\nabc";
        buf[..s.len()].copy_from_slice(s.as_bytes());
        let mut d = Document::new(&mut buf, s.len()).unwrap();
        let mut keys = Keys::default();
        for &b in "\x1b[C\x1b[B\x1b[3~好".as_bytes() {
            if let Some(k) = keys.feed(b) {
                d.key(k).unwrap()
            }
        }
        assert_eq!(d.text(), "中x\r\nab好");
        assert_eq!(d.cursor(), (1, 4));
        d.key(Key::Home).unwrap();
        d.key(Key::Back).unwrap();
        assert_eq!(d.text(), "中xab好");
        d.key(Key::Char('\n')).unwrap();
        assert_eq!(d.text(), "中x\r\nab好");
    }
    #[test]
    fn invalid_or_full() {
        assert!(Document::new(&mut [255], 1).is_err());
        let mut b = *b"xy";
        let mut d = Document::new(&mut b, 2).unwrap();
        assert_eq!(d.key(Key::Char('中')), Err(EFBIG));
        assert_eq!(d.text(), "xy");
        assert!(!d.dirty);
    }
}
