//! Software drawing for SnakeOS. A Canvas is the back buffer. Only Display
//! publishes it, either in full or one rectangle at a time.
#![no_std]

mod clock;
pub use clock::{Frame, FrameClock};
mod input;
mod text;
pub use input::{Input, Pointer};
pub use snake_font::{GLYPH_H, GLYPH_W};

use snake_user_libc::{
    self as sys,
    errno::{EINVAL, ENOTSUP},
    types::*,
    Errno,
};

/// Pixels are 0x00RRGGBB. The top byte is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

fn count(width: u32, height: u32) -> Result<usize, Errno> {
    let len = u64::from(width) * u64::from(height);
    if len == 0 || len > isize::MAX as u64 / 4 {
        return Err(EINVAL);
    }
    Ok(len as usize)
}

/// Caller-owned backing store, useful for fixed buffers and host tests.
pub struct Canvas<'a> {
    width: u32,
    height: u32,
    pixels: &'a mut [u32],
}

impl<'a> Canvas<'a> {
    pub fn new(width: u32, height: u32, pixels: &'a mut [u32]) -> Result<Self, Errno> {
        let len = count(width, height)?;
        Ok(Self {
            width,
            height,
            pixels: pixels.get_mut(..len).ok_or(EINVAL)?,
        })
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn pixels(&self) -> &[u32] {
        self.pixels
    }
    pub fn clear(&mut self, color: u32) {
        self.pixels.fill(color)
    }
    pub fn pixel(&mut self, x: i32, y: i32, color: u32) {
        if (x as u32) < self.width && (y as u32) < self.height {
            self.pixels[y as usize * self.width as usize + x as usize] = color;
        }
    }
    pub fn fill_rect(&mut self, x: i32, y: i32, w: u32, h: u32, color: u32) {
        let end = |a: i32, b: u32, limit: u32| {
            (i64::from(a) + i64::from(b)).clamp(0, i64::from(limit)) as usize
        };
        let left = x.max(0) as usize;
        let right = end(x, w, self.width);
        if left >= right {
            return;
        }
        for row in y.max(0) as usize..end(y, h, self.height) {
            let base = row * self.width as usize;
            self.pixels[base + left..base + right].fill(color);
        }
    }
    /// Walk only the visible major axis. Even extreme endpoints cost at
    /// most one canvas dimension. Reversing the endpoints gives the same line.
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        let steep = y1.abs_diff(y0) > x1.abs_diff(x0);
        let (mut a, mut b, mut c, mut d) = if steep {
            (y0, x0, y1, x1)
        } else {
            (x0, y0, x1, y1)
        };
        if a > c {
            core::mem::swap(&mut a, &mut c);
            core::mem::swap(&mut b, &mut d);
        }
        if a == c {
            self.pixel(x0, y0, color);
            return;
        }
        let span = i128::from(c) - i128::from(a);
        let limit = if steep { self.height } else { self.width };
        let last = c.min((limit - 1).min(i32::MAX as u32) as i32);
        for i in a.max(0)..=last {
            let p = i128::from(i) - i128::from(a);
            let j = ((i128::from(b) * (span - p) + i128::from(d) * p + span / 2).div_euclid(span))
                as i32;
            if steep {
                self.pixel(j, i, color)
            } else {
                self.pixel(i, j, color)
            }
        }
    }
}

/// Private anonymous memory. Use a smaller surface or tiles when a native
/// frame would exceed the process VM quota.
pub struct Surface {
    addr: u64,
    len: usize,
    width: u32,
    height: u32,
}
impl Surface {
    pub fn new(width: u32, height: u32) -> Result<Self, Errno> {
        let len = count(width, height)?;
        // SAFETY: no fixed replacement. A successful mapping is fresh,
        // page aligned, writable and zero initialized on first access.
        let addr =
            unsafe { sys::mmap(0, len as u64 * 4, PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS) }?;
        Ok(Self {
            addr,
            len,
            width,
            height,
        })
    }
    pub fn canvas(&mut self) -> Canvas<'_> {
        // SAFETY: the unique borrow prevents a second view and unmapping.
        let pixels = unsafe { core::slice::from_raw_parts_mut(self.addr as *mut u32, self.len) };
        Canvas {
            width: self.width,
            height: self.height,
            pixels,
        }
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: the mapping belongs to this surface and all views ended.
        let _ = unsafe { sys::munmap(self.addr, self.len as u64 * 4) };
    }
}

/// Holds the display until closed, exec, or process termination.
pub struct Display {
    fd: i32,
    info: FbInfo,
}
impl Display {
    pub fn open() -> Result<Self, Errno> {
        let fd = sys::open(b"/dev/fb0", O_WRONLY | O_CLOEXEC)?;
        let result = (|| {
            let info = sys::fb_info(fd)?;
            if info.format != FB_XRGB8888 || info.bytes_per_pixel != 4 {
                return Err(ENOTSUP);
            }
            sys::fb_acquire(fd)?;
            Ok(Self { fd, info })
        })();
        if result.is_err() {
            let _ = sys::close(fd);
        }
        result
    }
    pub fn as_raw_fd(&self) -> i32 {
        self.fd
    }

    pub fn info(&self) -> FbInfo {
        self.info
    }
    pub fn present(&self, canvas: &Canvas<'_>, x: u32, y: u32) -> Result<(), Errno> {
        self.present_region(
            canvas,
            Rect {
                x: 0,
                y: 0,
                width: canvas.width,
                height: canvas.height,
            },
            x,
            y,
        )
    }
    /// Copy src from the canvas to screen coordinates (x,y).
    pub fn present_region(
        &self,
        canvas: &Canvas<'_>,
        src: Rect,
        x: u32,
        y: u32,
    ) -> Result<(), Errno> {
        if src.width == 0
            || src.height == 0
            || src
                .x
                .checked_add(src.width)
                .is_none_or(|n| n > canvas.width)
            || src
                .y
                .checked_add(src.height)
                .is_none_or(|n| n > canvas.height)
        {
            return Err(EINVAL);
        }
        let offset = src.y as usize * canvas.width as usize + src.x as usize;
        sys::fb_present(
            self.fd,
            x,
            y,
            src.width,
            src.height,
            canvas.width,
            &canvas.pixels[offset..],
        )
    }
}
impl Drop for Display {
    fn drop(&mut self) {
        let _ = sys::close(self.fd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipped_rectangles_leave_guards_intact() {
        let mut buf = [7; 14];
        let mut c = Canvas::new(4, 3, &mut buf[1..]).unwrap();
        c.clear(0);
        c.fill_rect(-1, -1, 3, 3, 1);
        c.fill_rect(3, 2, u32::MAX, u32::MAX, 2);
        c.pixel(-1, 2, 3);
        c.pixel(4, 0, 3);
        assert_eq!(buf, [7, 1, 1, 0, 0, 1, 1, 0, 0, 0, 0, 0, 2, 7]);
    }
    #[test]
    fn line_endpoints_and_clipping() {
        let mut buf = [0; 16];
        let mut c = Canvas::new(4, 4, &mut buf).unwrap();
        c.line(i32::MAX, i32::MAX, i32::MIN, i32::MIN, 1);
        c.line(0, 3, 0, -5, 2);
        c.line(3, 0, 3, 0, 3);
        c.line(-2, 3, 5, 3, 4);
        assert_eq!(buf, [2, 0, 0, 3, 2, 1, 0, 0, 2, 0, 1, 0, 4, 4, 4, 4]);
    }
    #[test]
    fn reject_invalid_buffers() {
        assert!(Canvas::new(0, 2, &mut []).is_err());
        assert!(Canvas::new(u32::MAX, u32::MAX, &mut []).is_err());
        assert!(Canvas::new(2, 3, &mut [0; 5]).is_err());
    }
}
