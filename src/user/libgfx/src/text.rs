use super::{Canvas, GLYPH_H, GLYPH_W};
use snake_font::{columns, offset, Glyph, BITMAP};

// Read only the required rows. ASCII draws never open the font file.
// One descriptor per string; no global state or heap allocation.
#[derive(Default)]
struct Reader(Option<i32>);
impl Reader {
    #[cfg(target_os = "none")]
    fn load(&mut self, ch: char) -> Option<[u8; BITMAP]> {
        use snake_user_libc::{
            lseek, open, read,
            types::{O_CLOEXEC, O_RDONLY, SEEK_SET},
        };
        let pos = offset(ch)?;
        if self.0.is_none() {
            self.0 = open(b"/share/fonts/SnakeCJK.bin", O_RDONLY | O_CLOEXEC).ok()
        }
        let fd = self.0?;
        lseek(fd, pos as i64, SEEK_SET).ok()?;
        let mut data = [0; BITMAP];
        let mut n = 0;
        while n < BITMAP {
            let read = read(fd, &mut data[n..]).ok()?;
            if read == 0 {
                return None;
            }
            n += read;
        }
        Some(data)
    }
    #[cfg(not(target_os = "none"))]
    fn load(&mut self, ch: char) -> Option<[u8; BITMAP]> {
        let _ = self.0;
        let i = offset(ch)?;
        include_bytes!("../../../../tools/fonts/SnakeCJK.bin")[i..i + BITMAP]
            .try_into()
            .ok()
    }
}
#[cfg(target_os = "none")]
impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(fd) = self.0.take() {
            let _ = snake_user_libc::close(fd);
        }
    }
}

impl Canvas<'_> {
    /// Paint a transparent 8x16 or 16x16 glyph at its top-left corner. Scale 0 means
    /// 1x. Missing bitmaps fall back to a question mark.
    pub fn draw_char(&mut self, x: i32, y: i32, ch: char, scale: u8, color: u32) {
        let wide = Reader::default().load(ch);
        self.paint_glyph(x, y, Glyph::new(ch, wide.as_ref()), scale, color);
    }
    fn paint_glyph(&mut self, x: i32, y: i32, glyph: Glyph<'_>, scale: u8, color: u32) {
        let s = i32::from(scale.max(1));
        glyph.runs(|col, row, len| {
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
        let mut reader = Reader::default();
        for ch in text.chars() {
            match ch {
                '\n' => {
                    cx = x;
                    cy = cy.saturating_add(GLYPH_H as i32 * s);
                }
                '\r' => cx = x,
                _ => {
                    let wide = reader.load(ch);
                    self.paint_glyph(cx, cy, Glyph::new(ch, wide.as_ref()), scale, color);
                    cx = cx.saturating_add((columns(ch) * GLYPH_W) as i32 * s);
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
    fn wide_ink_and_advance() {
        let mut buf = [0; 32 * 16];
        let mut c = Canvas::new(32, 16, &mut buf).unwrap();
        c.draw_text(0, 0, "A\u{4e2d}B", 1, 1);
        assert!(buf.chunks_exact(32).any(|row| row[16..24].contains(&1)));
        assert!(buf.chunks_exact(32).any(|row| row[24..].contains(&1)));
    }
    #[test]
    fn unicode_fallback_and_line_origins() {
        let mut buf = [0; 36 * 64];
        let mut want = buf;
        let mut c = Canvas::new(36, 64, &mut buf).unwrap();
        c.draw_text(2, 0, "A\u{1f40d}\r\n  \rZ", 2, 1);
        let mut expected = Canvas::new(36, 64, &mut want).unwrap();
        expected.draw_char(2, 0, 'A', 2, 1);
        expected.draw_char(18, 0, '?', 2, 1);
        expected.draw_char(2, 32, 'Z', 2, 1);
        assert_eq!(buf, want);
    }
}
