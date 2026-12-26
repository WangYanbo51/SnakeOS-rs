use super::{Canvas, GLYPH_H, GLYPH_W};
use snake_font::glyph_runs;

impl Canvas<'_> {
    /// Paint a transparent 8x16 cell at its top-left corner. Scale 0 means
    /// 1x. Characters outside printable ASCII use one question mark.
    pub fn draw_char(&mut self, x: i32, y: i32, ch: char, scale: u8, color: u32) {
        let s = i32::from(scale.max(1));
        glyph_runs(ch, |col, row, len| {
            self.fill_rect(
                x.saturating_add(col as i32 * s),
                y.saturating_add(row as i32 * s),
                len as u32 * s as u32,
                s as u32,
                color,
            );
        });
    }

    /// Transparent, clipped text without automatic wrapping. LF advances a
    /// line and returns to x. CR returns to x without advancing.
    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, scale: u8, color: u32) {
        let s = i32::from(scale.max(1));
        let (mut cx, mut cy) = (x, y);
        for ch in text.chars() {
            match ch {
                '\n' => {
                    cx = x;
                    cy = cy.saturating_add(GLYPH_H as i32 * s);
                }
                '\r' => cx = x,
                _ => {
                    self.draw_char(cx, cy, ch, scale, color);
                    cx = cx.saturating_add(GLYPH_W as i32 * s);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_scaled_ink() {
        let mut buf = [7; 16 * 32];
        let mut c = Canvas::new(16, 32, &mut buf).unwrap();
        c.draw_char(0, 0, 'E', 2, 9);
        c.draw_char(0, 0, ' ', 2, 0);
        for y in 0..32 {
            for x in 0..16 {
                let ink = match y / 2 {
                    2 | 11 => (2..14).contains(&x),
                    6 => x < 10,
                    3..=10 => x < 4,
                    _ => false,
                };
                assert_eq!(buf[y * 16 + x], if ink { 9 } else { 7 });
            }
        }
    }

    #[test]
    fn clipped_text_preserves_guards() {
        let mut buf = [0; 10];
        let mut c = Canvas::new(4, 2, &mut buf[1..9]).unwrap();
        c.draw_text(-1, -2, "E", 0, 1);
        c.draw_text(i32::MAX, i32::MAX, "X\nY", 255, 2);
        c.draw_text(i32::MIN, i32::MIN, "X\nY", 255, 2);
        assert_eq!(buf, [0, 1, 1, 1, 1, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn unicode_fallback_and_line_origins() {
        let mut buf = [0; 36 * 64];
        let mut want = buf;
        let mut c = Canvas::new(36, 64, &mut buf).unwrap();
        c.draw_text(2, 0, "A\u{86c7}\r\n  \rZ", 2, 1);
        let mut expected = Canvas::new(36, 64, &mut want).unwrap();
        expected.draw_char(2, 0, 'A', 2, 1);
        expected.draw_char(18, 0, '?', 2, 1);
        expected.draw_char(2, 32, 'Z', 2, 1);
        assert_eq!(buf, want);
    }
}
