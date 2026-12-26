//! Shared Spleen and optional Snake CJK bitmaps. Rendering targets decide how to paint each run.
#![no_std]

mod font_data;
use font_data::{FIRST_CHAR, FONT};
pub use font_data::{GLYPH_H, GLYPH_W};

mod utf8;
pub use utf8::Utf8;

// Same fixed-stride, big-endian rows as tools/gen_cjk.py.
pub const BITMAP: usize = 32;
pub const FONT_BYTES: usize = (0x7000 + 96 + 7) * BITMAP;
pub fn offset(ch: char) -> Option<usize> {
    let n = ch as usize;
    Some(
        BITMAP
            * match n {
                0x3000..=0x9fff => n - 0x3000,
                0xff01..=0xff60 => 0x7000 + n - 0xff01,
                0xffe0..=0xffe6 => 0x7060 + n - 0xffe0,
                _ => return None,
            },
    )
}
/// Fixed terminal policy. Uncovered scalars render as one question mark.
pub fn columns(ch: char) -> usize {
    1 + usize::from(offset(ch).is_some())
}

#[derive(Clone, Copy)]
pub struct Glyph<'a> {
    ch: char,
    wide: Option<&'a [u8; BITMAP]>,
}
impl<'a> Glyph<'a> {
    pub fn new(ch: char, wide: Option<&'a [u8; BITMAP]>) -> Self {
        Self { ch, wide }
    }
    pub fn lookup(ch: char, font: &'a [u8]) -> Self {
        Self::new(
            ch,
            offset(ch).and_then(|i| font.get(i..i + BITMAP)?.try_into().ok()),
        )
    }
    pub fn runs(self, mut paint: impl FnMut(usize, usize, usize)) {
        let ascii = if (' '..='~').contains(&self.ch) {
            self.ch as u8
        } else {
            b'?'
        };
        let start = usize::from(ascii - FIRST_CHAR) * GLYPH_H;
        for row in 0..GLYPH_H {
            let bits = match self.wide {
                Some(bitmap) => u16::from_be_bytes([bitmap[row * 2], bitmap[row * 2 + 1]]),
                None => u16::from(FONT[start + row]) << 8,
            };
            let mut col = 0;
            while col < 16 {
                if bits & (0x8000 >> col) == 0 {
                    col += 1;
                    continue;
                }
                let left = col;
                while col < 16 && bits & (0x8000 >> col) != 0 {
                    col += 1
                }
                paint(left, row, col - left)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn glyph_table() {
        let font = include_bytes!("../../../tools/fonts/SnakeCJK.bin");
        assert_eq!(font.len(), FONT_BYTES);
        for ch in ['\u{4e2d}', '\u{ff0c}', '\u{9fff}', '\u{ffe6}'] {
            assert_eq!(columns(ch), 2);
            let mut ink = 0;
            Glyph::lookup(ch, font).runs(|x, y, n| {
                assert!(x + n <= 16 && y < 16);
                ink += n
            });
            assert!(ink > 0);
        }
        assert_eq!(columns('a'), 1);
        assert!(Glyph::lookup('\u{4e2d}', &font[..10]).wide.is_none());
    }
}
