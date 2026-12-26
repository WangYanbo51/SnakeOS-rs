//! Bounded incremental CSI decoder. Unknown or oversized sequences are discarded.
#[derive(Default)]
pub struct Decoder {
    state: u8,
    private: bool,
    index: usize,
    args: [u16; 4],
}
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Print(u8),
    Move(u8, usize),
    Position(usize, usize),
    EraseLine,
    Clear,
    Color(u8),
    Cursor(bool),
    Ignore,
}
impl Decoder {
    pub const fn new() -> Self {
        Self {
            state: 0,
            private: false,
            index: 0,
            args: [0; 4],
        }
    }
    pub fn feed(&mut self, b: u8) -> Action {
        use Action::*;
        if b == 27 {
            *self = Self::new();
            self.state = 1;
            return Ignore;
        }
        if self.state == 0 || b < 32 {
            self.state = 0;
            return Print(b);
        }
        if self.state == 1 {
            if b == b'[' {
                self.state = 2;
                return Ignore;
            }
            self.state = 0;
            return Print(b);
        }
        if !(0x40..=0x7e).contains(&b) {
            if self.state == 3 {
                return Ignore;
            }
            let n = &mut self.args[self.index];
            match b {
                b'?' if self.index == 0 && *n == 0 && !self.private => self.private = true,
                b'0'..=b'9' => *n = n.saturating_mul(10).saturating_add((b - b'0') as u16),
                b';' if self.index < 3 => self.index += 1,
                _ => self.state = 3,
            }
            return Ignore;
        }
        let valid = self.state == 2;
        self.state = 0;
        if !valid {
            return Ignore;
        }
        let a = self.args[0] as usize;
        if self.private {
            return match (a, b, self.index) {
                (25, b'h' | b'l', 0) => Cursor(b == b'h'),
                _ => Ignore,
            };
        }
        match b {
            b'A'..=b'D' => Move(b, a.max(1)),
            b'H' | b'f' => Position(
                a.saturating_sub(1),
                (self.args[1] as usize).saturating_sub(1),
            ),
            b'K' if a == 0 => EraseLine,
            b'J' if a == 2 => Clear,
            b'm' => self.args[..=self.index]
                .iter()
                .rev()
                .find_map(|&n| match n {
                    0 | 39 => Some(Color(0)),
                    30..=37 => Some(Color((n - 29) as u8)),
                    90..=97 => Some(Color((n - 81) as u8)),
                    _ => None,
                })
                .unwrap_or(Ignore),
            _ => Ignore,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{Action::*, Decoder};
    #[test]
    fn stream() {
        let mut d = Decoder::new();
        let mut seq = |s: &[u8]| s.iter().map(|&b| d.feed(b)).find(|a| *a != Ignore);
        assert_eq!(seq(b"\x1b[1;"), None);
        assert_eq!(seq(b"32m"), Some(Color(3)));
        assert_eq!(seq(b"\x1b[?25l"), Some(Cursor(false)));
        assert_eq!(seq(b"\x1b[999999999D"), Some(Move(b'D', 65535)));
        assert_eq!(seq(b"\x1b[1;2;3;4;5mX"), Some(Print(b'X')));
        assert_eq!(seq(b"\x1b[H"), Some(Position(0, 0)));
    }
}
