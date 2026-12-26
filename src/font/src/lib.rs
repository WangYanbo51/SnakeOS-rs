//! Shared 8x16 Spleen font. Rendering targets decide how to paint each run.
#![no_std]

mod font_data;
use font_data::{FIRST_CHAR, FONT};
pub use font_data::{GLYPH_H, GLYPH_W};

/// Emit (column, row, length) for each horizontal run of ink.
pub fn glyph_runs(ch: char, mut paint: impl FnMut(usize, usize, usize)) {
    let ch = if (' '..='~').contains(&ch) {
        ch as u8
    } else {
        b'?'
    };
    let start = usize::from(ch - FIRST_CHAR) * GLYPH_H;
    for (row, &bits) in FONT[start..start + GLYPH_H].iter().enumerate() {
        let mut col = 0;
        while col < GLYPH_W {
            if bits & (0x80 >> col) == 0 {
                col += 1;
                continue;
            }
            let left = col;
            while col < GLYPH_W && bits & (0x80 >> col) != 0 {
                col += 1;
            }
            paint(left, row, col - left);
        }
    }
}
