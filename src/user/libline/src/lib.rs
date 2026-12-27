//! Allocation-free UTF-8 line editing for byte-stream terminals.
#![no_std]
pub use snake_font::columns;
pub const LIMIT: usize = 256;
const DEPTH: usize = 16;
#[derive(Clone, Copy)]
pub struct Line {
    data: [u8; LIMIT],
    len: usize,
    pub pos: usize,
}
impl Line {
    pub const EMPTY: Self = Self {
        data: [0; LIMIT],
        len: 0,
        pos: 0,
    };
    pub fn bytes(&self) -> &[u8] {
        &self.data[..self.len]
    }
    pub fn text(&self) -> &str {
        core::str::from_utf8(self.bytes()).expect("line UTF-8 invariant")
    }
    pub fn visual(&self, prompt: usize, cols: usize, pos: usize) -> usize {
        let mut cells = 0;
        for (i, ch) in self.text().char_indices() {
            let w = columns(ch);
            if w == 2 && (prompt + cells) % cols == cols - 1 {
                cells += 1
            }
            if i == pos {
                break;
            }
            cells += w;
        }
        cells
    }
    pub fn insert(&mut self, s: &[u8]) {
        self.replace_before_cursor(0, s)
    }
    /// Replace whole UTF-8 characters atomically, preserving the cursor suffix.
    pub fn replace_before_cursor(&mut self, bytes: usize, s: &[u8]) {
        let Some(start) = self.pos.checked_sub(bytes) else {
            return;
        };
        if !self.text().is_char_boundary(start)
            || !self.text().is_char_boundary(self.pos)
            || s.len() > LIMIT - (self.len - bytes)
            || core::str::from_utf8(s).is_err()
        {
            return;
        }
        self.data.copy_within(self.pos..self.len, start + s.len());
        self.data[start..start + s.len()].copy_from_slice(s);
        self.pos = start + s.len();
        self.len = self.len - bytes + s.len();
    }
    fn cut(&mut self, start: usize, end: usize) {
        self.data.copy_within(end..self.len, start);
        self.len -= end - start;
        self.pos = start;
    }
}
pub struct History {
    entries: [Line; DEPTH],
    len: usize,
}
impl History {
    pub const EMPTY: Self = Self {
        entries: [Line::EMPTY; DEPTH],
        len: 0,
    };
    pub fn entries(&self) -> &[Line] {
        &self.entries[..self.len]
    }
    pub fn push(&mut self, mut line: Line) {
        if line.bytes().iter().all(u8::is_ascii_whitespace)
            || self
                .entries()
                .last()
                .is_some_and(|l| l.bytes() == line.bytes())
        {
            return;
        }
        if self.len == DEPTH {
            self.entries.rotate_left(1);
            self.len -= 1
        }
        line.pos = line.len;
        self.entries[self.len] = line;
        self.len += 1;
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// One printable ASCII byte was appended to the end of the line.
    Append(u8),
    Edit,
    Cancel,
    Accept,
    Eof,
    Complete(bool),
    Clear,
    Ignore,
}
pub struct Editor {
    pub line: Line,
    draft: Line,
    index: usize,
    escape: u8,
    tab: bool,
    utf8: snake_font::Utf8,
}
impl Editor {
    pub fn new(history: &History) -> Self {
        Self {
            line: Line::EMPTY,
            draft: Line::EMPTY,
            index: history.len,
            escape: 0,
            tab: false,
            utf8: snake_font::Utf8::new(),
        }
    }
    pub fn feed(&mut self, mut b: u8, h: &History) -> Event {
        use Event::*;
        let repeat = core::mem::replace(&mut self.tab, b == 9);
        let mut changed = false;
        self.utf8.feed(b, |ch| {
            if !ch.is_ascii() && !ch.is_control() {
                self.line.insert(ch.encode_utf8(&mut [0; 4]).as_bytes());
                changed = true
            }
        });
        if !b.is_ascii() {
            self.escape = 0;
            return if changed { Edit } else { Ignore };
        }
        if b == 27 {
            self.escape = 1;
            return Ignore;
        }
        match self.escape {
            1 if b == b'[' => {
                self.escape = 2;
                return Ignore;
            }
            2.. if b < 0x40 => {
                self.escape = if self.escape == 2 && b == b'3' { 3 } else { 4 };
                return Ignore;
            }
            2.. => {
                b = match (self.escape, b) {
                    (2, b'A') => 16,
                    (2, b'B') => 14,
                    (2, b'C') => 6,
                    (2, b'D') => 2,
                    (2, b'H') => 1,
                    (2, b'F') => 5,
                    (3, b'~') => 0,
                    _ => 255,
                };
            }
            _ => {}
        }
        self.escape = 0;
        let l = &mut self.line;
        match b {
            3 => return Cancel,
            4 if l.len == 0 => return Eof,
            10 | 13 => return Accept,
            9 => return Complete(repeat),
            12 => return Clear,
            1 => l.pos = 0,
            5 => l.pos = l.len,
            2 => l.pos = l.text().floor_char_boundary(l.pos.saturating_sub(1)),
            6 => l.pos = l.text().ceil_char_boundary(l.pos + 1),
            0 | 4 if l.pos < l.len => l.cut(l.pos, l.text().ceil_char_boundary(l.pos + 1)),
            8 | 127 if l.pos > 0 => l.cut(l.text().floor_char_boundary(l.pos - 1), l.pos),
            21 => l.cut(0, l.pos),
            11 => l.len = l.pos,
            23 => {
                let mut p = l.pos;
                while p > 0 && l.data[p - 1] == b' ' {
                    p -= 1
                }
                while p > 0 && l.data[p - 1] != b' ' {
                    p -= 1
                }
                l.cut(p, l.pos)
            }
            16 | 18 if self.index > 0 => {
                if self.index == h.len {
                    self.draft = *l
                }
                let q = self.draft.bytes();
                if let Some(i) = (0..self.index).rev().find(|&i| {
                    b == 16 || q.is_empty() || h.entries[i].bytes().windows(q.len()).any(|w| w == q)
                }) {
                    self.index = i;
                    *l = h.entries[i]
                }
            }
            14 if self.index < h.len => {
                self.index += 1;
                *l = if self.index == h.len {
                    self.draft
                } else {
                    h.entries[self.index]
                }
            }
            32..=126 => {
                let append = l.pos == l.len && l.len < LIMIT;
                l.insert(&[b]);
                if append && !changed {
                    return Append(b);
                }
            }
            _ => return Ignore,
        }
        Edit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn feed(e: &mut Editor, h: &History, s: &[u8]) {
        for &b in s {
            e.feed(b, h);
        }
    }
    #[test]
    fn replace_before_cursor_checks_both_utf8_boundaries() {
        let mut l = Line::EMPTY;
        l.insert("a\u{4e00}z".as_bytes());
        l.pos = 4;
        l.replace_before_cursor(1, b"x");
        l.replace_before_cursor(3, &[0xff]);
        assert_eq!(l.text(), "a\u{4e00}z");
        l.replace_before_cursor(3, b"X");
        assert_eq!((l.text(), l.pos), ("aXz", 2));
    }

    #[test]
    fn edit() {
        let h = History::EMPTY;
        let mut e = Editor::new(&h);
        feed(&mut e, &h, b"ac\x1b[Db\x1b[3~\x1b[H0\x1b[F!");
        assert_eq!(e.line.bytes(), b"0ab!");
        feed(&mut e, &h, b" xyz \x17\x01\x06\x0b");
        assert_eq!(e.line.bytes(), b"0");
    }
    #[test]
    fn history() {
        let mut h = History::EMPTY;
        for s in [b"echo".as_slice(), b"pwd", b"pwd"] {
            let mut l = Line::EMPTY;
            l.insert(s);
            h.push(l)
        }
        assert_eq!(h.entries().len(), 2);
        let mut e = Editor::new(&h);
        feed(&mut e, &h, b"ch\x12");
        assert_eq!(e.line.bytes(), b"echo");
        feed(&mut e, &h, b"\x1b[B\x1b[B");
        assert_eq!(e.line.bytes(), b"ch");
    }
    #[test]
    fn history_one_byte_longer_requires_repaint() {
        let mut h = History::EMPTY;
        for cmd in [b"echo xx".as_slice(), b"echo y", b"echo zz"] {
            let mut line = Line::EMPTY;
            line.insert(cmd);
            h.push(line);
        }
        let mut e = Editor::new(&h);
        for (key, expected) in [
            (b'A', b"echo zz".as_slice()),
            (b'A', b"echo y"),
            (b'A', b"echo xx"),
            (b'B', b"echo y"),
            (b'B', b"echo zz"),
        ] {
            feed(&mut e, &h, b"\x1b[");
            assert_eq!(e.feed(key, &h), Event::Edit);
            assert_eq!(e.line.bytes(), expected);
        }
        assert_eq!(e.feed(b'A', &h), Event::Append(b'A'));
        feed(&mut e, &h, b"\x1b[D");
        assert_eq!(e.feed(b'B', &h), Event::Edit);
    }

    #[test]
    fn edit_across_visual_rows() {
        let h = History::EMPTY;
        let mut e = Editor::new(&h);
        feed(&mut e, &h, &[b'a'; 190]);
        feed(&mut e, &h, b"\x01b\x05\x7f");
        assert_eq!(e.line.pos, 190);
        assert_eq!(e.line.bytes()[0], b'b');
        feed(&mut e, &h, b"\x01\x06\x15");
        assert_eq!(e.line.bytes(), [b'a'; 189]);
        assert_eq!(e.feed(9, &h), Event::Complete(false));
        assert_eq!(e.feed(9, &h), Event::Complete(true));
        assert_eq!(e.feed(3, &h), Event::Cancel);
    }
    #[test]
    fn wide_edit() {
        let h = History::EMPTY;
        let mut e = Editor::new(&h);
        feed(&mut e, &h, "a\u{4e2d}\u{6587}b".as_bytes());
        assert_eq!(e.line.visual(6, 8, 1), 2);
        assert_eq!(e.line.visual(6, 8, e.line.pos), 7);
        feed(&mut e, &h, b"\x1b[D\x7f\x1b[D\x1b[3~");
        assert_eq!(e.line.bytes(), b"ab");
        e.line.insert(&[0xe4]);
        assert_eq!(e.line.bytes(), b"ab");
    }
    #[test]
    fn bounded() {
        let mut l = Line::EMPTY;
        l.insert(&[b'a'; LIMIT]);
        l.pos = 0;
        l.insert(b"b");
        assert_eq!(l.bytes(), [b'a'; LIMIT]);
    }
}
