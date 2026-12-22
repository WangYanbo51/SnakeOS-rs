//! Framebuffer graphics: back buffer in RAM + full-frame present, filled
//! rectangles, 8x16 bitmap text and a `fmt::Write` adapter for printf-style
//! status lines.
//!
//! Colors are passed around as `0x00RRGGBB`; they are converted once to the
//! native pixel layout the firmware selected (BGRX or RGBX) before hitting the
//! back buffer.

use core::fmt;

use boot_abi::{PixelFormat, VideoConfig};

use crate::ui::font_data::{FIRST_CHAR, FONT, GLYPH_H, GLYPH_W};
use crate::mm::mem::PhysAllocator;
use crate::arch::paging::phys_to_virt;
use crate::error::{Error, Result};

const LAST_CHAR: u8 = 126;

pub struct Gfx {
    /// Framebuffer MMIO/RAM pointer, native u32 pixels.
    fb: *mut u32,
    stride: usize,
    width: usize,
    height: usize,
    /// true when we must swap R and B before storing (RGBX memory layout).
    swap_rb: bool,
    /// Back buffer, tight width x height, native u32 pixels.
    back: *mut u32,
    /// Physical address of the back buffer (from the memory map).
    back_phys: u64,
    back_pages: usize,
}

impl Gfx {
    /// Validate the video configuration and allocate the back buffer from
    /// conventional physical memory (never a giant static array).
    ///
    /// `fb` is the virtual framebuffer pointer (mapped WC via `vmem::map_mmio`
    /// by the caller); the back buffer is reached through the kernel direct
    /// map.
    pub fn new(video: &VideoConfig, fb: u64, phys: &mut PhysAllocator) -> Result<Self> {
        let format = PixelFormat::from_u32(video.format).ok_or(Error::unsupported("unknown pixel format value"))?;
        let swap_rb = match format {
            PixelFormat::Bgr => false,
            PixelFormat::Rgb => true,
            PixelFormat::Bitmask | PixelFormat::BltOnly => {
                return Err(Error::unsupported("framebuffer is not 32-bit linear RGB/BGR"))
            }
        };
        let w = video.width as usize;
        let h = video.height as usize;
        let stride = video.stride as usize;
        if w == 0 || h == 0 || w > 4096 || h > 4096 || stride < w || stride > 16384 {
            return Err(Error::invalid("invalid framebuffer geometry"));
        }
        if video.framebuffer == 0 {
            return Err(Error::invalid("framebuffer base is null"));
        }
        let needed = (stride as u64)
            .checked_mul(h as u64)
            .and_then(|v| v.checked_mul(4))
            .ok_or(Error::invalid("framebuffer size overflow"))?;
        if video.framebuffer_size < needed {
            return Err(Error::corrupt("framebuffer is smaller than stride * height * 4"));
        }
        let bytes = w
            .checked_mul(h)
            .and_then(|v| v.checked_mul(4))
            .ok_or(Error::invalid("back buffer size overflow"))?;
        let pages = bytes.div_ceil(0x1000);
        if fb == 0 {
            return Err(Error::missing("framebuffer virtual base is null"));
        }
        let back = phys
            .allocate(pages)
            .ok_or(Error::exhausted("not enough conventional memory for the back buffer"))?;

        Ok(Self {
            fb: fb as *mut u32,
            stride,
            width: w,
            height: h,
            swap_rb,
            back: phys_to_virt(back) as *mut u32,
            back_phys: back,
            back_pages: pages,
        })
    }

    #[inline]
    pub fn width(&self) -> usize {
        self.width
    }

    #[inline]
    pub fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub fn back_buffer_pages(&self) -> usize {
        self.back_pages
    }

    #[inline]
    pub fn back_buffer_addr(&self) -> u64 {
        self.back_phys
    }

    #[inline]
    fn native(&self, rgb: u32) -> u32 {
        let rgb = rgb & 0x00FF_FFFF;
        if self.swap_rb {
            // RGBX in memory: little-endian u32 is 0x00BBGGRR.
            (rgb & 0x0000_FF00) | ((rgb & 0x0000_00FF) << 16) | ((rgb >> 16) & 0xFF)
        } else {
            rgb
        }
    }

    #[inline]
    fn back_slice(&self) -> &mut [u32] {
        // SAFETY: `back` points to width*height u32s allocated by `new`, and
        // the kernel is single-threaded.
        unsafe { core::slice::from_raw_parts_mut(self.back, self.width * self.height) }
    }

    /// Clip a rectangle in i64 space against the screen; returns
    /// (x1, y1, x2, y2) exclusive bounds.
    #[inline]
    fn clip(&self, x: i32, y: i32, w: i32, h: i32) -> Option<(usize, usize, usize, usize)> {
        let x1 = (x as i64).clamp(0, self.width as i64);
        let y1 = (y as i64).clamp(0, self.height as i64);
        let x2 = (x as i64 + w as i64).clamp(0, self.width as i64);
        let y2 = (y as i64 + h as i64).clamp(0, self.height as i64);
        if x1 >= x2 || y1 >= y2 {
            None
        } else {
            Some((x1 as usize, y1 as usize, x2 as usize, y2 as usize))
        }
    }

    pub fn clear(&mut self, rgb: u32) {
        let c = self.native(rgb);
        self.back_slice().fill(c);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        let c = self.native(rgb);
        self.fill_native(x, y, w, h, c);
    }

    fn fill_native(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let Some((x1, y1, x2, y2)) = self.clip(x, y, w, h) else {
            return;
        };
        let slice = self.back_slice();
        for row in y1..y2 {
            let base = row * self.width;
            slice[base + x1..base + x2].fill(color);
        }
    }

    pub fn frame_rect(&mut self, x: i32, y: i32, w: i32, h: i32, t: i32, rgb: u32) {
        self.fill_rect(x, y, w, t, rgb);
        self.fill_rect(x, y + h - t, w, t, rgb);
        self.fill_rect(x, y + t, t, h - 2 * t, rgb);
        self.fill_rect(x + w - t, y + t, t, h - 2 * t, rgb);
    }

    /// Draw one glyph, `scale` pixels per font pixel.
    pub fn draw_char(&mut self, x: i32, y: i32, ch: u8, scale: usize, rgb: u32) {
        let ch = if (FIRST_CHAR..=LAST_CHAR).contains(&ch) {
            ch
        } else {
            b'?'
        };
        let idx = usize::from(ch - FIRST_CHAR) * GLYPH_H;
        let color = self.native(rgb);
        let s = scale.max(1) as i32;
        for row in 0..GLYPH_H {
            let bits = FONT[idx + row];
            if bits == 0 {
                continue;
            }
            let py = y + row as i32 * s;
            let mut col = 0usize;
            while col < GLYPH_W {
                if bits & (0x80 >> col) != 0 {
                    let start = col;
                    while col < GLYPH_W && bits & (0x80 >> col) != 0 {
                        col += 1;
                    }
                    let run = (col - start) as i32;
                    self.fill_native(x + start as i32 * s, py, run * s, s, color);
                } else {
                    col += 1;
                }
            }
        }
    }

    pub fn draw_text(&mut self, x: usize, y: usize, scale: usize, rgb: u32, text: &str) {
        let mut cx = x;
        for &b in text.as_bytes() {
            self.draw_char(cx as i32, y as i32, b, scale, rgb);
            cx += GLYPH_W * scale;
        }
    }

    /// Scroll the back buffer up by `pixel_rows` scanlines and fill the newly
    /// exposed rows at the bottom with `rgb` (used by the text console).
    pub fn scroll_up(&mut self, pixel_rows: usize, rgb: u32) {
        if pixel_rows == 0 || pixel_rows >= self.height {
            return;
        }
        let color = self.native(rgb);
        let shift = pixel_rows * self.width;
        let total = self.width * self.height;
        // SAFETY: both ranges lie inside the width*height back buffer (`back`);
        // `copy` handles overlap like memmove.
        unsafe {
            core::ptr::copy(self.back.add(shift), self.back, total - shift);
            core::slice::from_raw_parts_mut(self.back.add(total - shift), shift).fill(color);
        }
    }

    /// Copy the back buffer to the real framebuffer, row by row, honouring the
    /// firmware stride. Uses `rep movsl` per row: fast in TCG and safe for
    /// linear framebuffers.
    pub fn present(&self) {
        for row in 0..self.height {
            // SAFETY: row < height, and both buffers are valid for width u32s
            // per row (back: tight, fb: stride >= width).
            unsafe {
                let src = self.back.add(row * self.width);
                let dst = self.fb.add(row * self.stride);
                copy_row(dst, src, self.width);
            }
        }
    }
}

#[inline]
unsafe fn copy_row(dst: *mut u32, src: *const u32, words: usize) {
    core::arch::asm!(
        "cld",
        "rep movsd",
        inout("rdi") dst => _,
        inout("rsi") src => _,
        inout("rcx") words => _,
        options(nostack, preserves_flags),
    );
}

/// `fmt::Write` adapter: formats straight into the back buffer at a cursor.
/// Not used by the kernel itself anymore (the demo formats through its own
/// `Canvas`), kept as a small helper for in-kernel diagnostics.
#[allow(dead_code)]
pub struct TextWriter<'a> {
    gfx: &'a mut Gfx,
    x: usize,
    y: usize,
    scale: usize,
    rgb: u32,
}

#[allow(dead_code)]
impl<'a> TextWriter<'a> {
    pub fn new(gfx: &'a mut Gfx, x: usize, y: usize, scale: usize, rgb: u32) -> Self {
        Self {
            gfx,
            x,
            y,
            scale,
            rgb,
        }
    }
}

impl fmt::Write for TextWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for ch in s.chars() {
            let code = ch as u32;
            let b = if (0x20..0x7F).contains(&code) {
                code as u8
            } else {
                b'?'
            };
            self.gfx
                .draw_char(self.x as i32, self.y as i32, b, self.scale, self.rgb);
            self.x += GLYPH_W * self.scale;
        }
        Ok(())
    }
}
