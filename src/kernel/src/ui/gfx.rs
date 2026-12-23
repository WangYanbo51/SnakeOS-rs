//! Framebuffer graphics: back buffer in RAM + full-frame present, filled
//! rectangles, 8x16 bitmap text and a `fmt::Write` adapter for printf-style
//! status lines.
//!
//! Colors are passed around as `0x00RRGGBB`; they are converted once to the
//! native pixel layout the firmware selected (BGRX or RGBX) before hitting the
//! back buffer.

use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use boot_abi::{PixelFormat, VideoConfig};

use crate::ui::font_data::{FIRST_CHAR, FONT, GLYPH_H, GLYPH_W};
use crate::mm::mem::PhysAllocator;
use crate::arch::cpu;
use crate::arch::paging::phys_to_virt;
use crate::error::{Error, Result};

const LAST_CHAR: u8 = 126;

/// Maximum number of physical chunks the back buffer may be split into when
/// no single contiguous run is large enough. Each chunk is page-aligned and
/// at least one page.
const MAX_BACK_SEGMENTS: usize = 16;

#[derive(Clone, Copy)]
struct BackSegment {
    /// First pixel index (tight row-major, `width * height`) covered.
    start_pixel: usize,
    /// Number of pixels in this segment.
    len_pixels: usize,
    /// Virtual pointer to the segment's pixels (direct map).
    ptr: *mut u32,
    /// Physical base address of the segment.
    phys: u64,
    /// Pages allocated for this segment.
    pages: usize,
}

const EMPTY_SEGMENT: BackSegment = BackSegment {
    start_pixel: 0,
    len_pixels: 0,
    ptr: core::ptr::null_mut(),
    phys: 0,
    pages: 0,
};

pub struct Gfx {
    /// Framebuffer MMIO/RAM pointer, native u32 pixels.
    fb: *mut u32,
    stride: usize,
    width: usize,
    height: usize,
    /// true when we must swap R and B before storing (RGBX memory layout).
    swap_rb: bool,
    /// Back buffer, tight width x height, native u32 pixels. Normally a
    /// single contiguous physical run; if the allocator cannot satisfy the
    /// whole size it is split into page-aligned chunks (see
    /// `MAX_BACK_SEGMENTS`) and all accesses go through the pixel helpers
    /// below, so fragmentation cannot fail boot.
    segments: [BackSegment; MAX_BACK_SEGMENTS],
    segment_count: usize,
    total_pixels: usize,
    /// Total number of pages backing the back buffer.
    back_pages: usize,
    /// Physical address of the first segment (reported to the boot log).
    back_phys: u64,
}

impl Gfx {
    /// Validate the video configuration and allocate the back buffer from
    /// conventional physical memory (never a giant static array).
    ///
    /// `fb` is the virtual framebuffer pointer (mapped WC via `vmem::map_mmio`
    /// by the caller); the back buffer is reached through the kernel direct
    /// map. A contiguous run is preferred; when memory is fragmented the
    /// buffer falls back to several smaller contiguous chunks.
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
        let total_pixels = w * h;
        let mut segments = [EMPTY_SEGMENT; MAX_BACK_SEGMENTS];
        let mut segment_count = 0usize;
        let mut remaining = pages;
        let mut first_phys = 0u64;
        let mut allocated_pixels = 0usize;
        while remaining > 0 {
            if segment_count == MAX_BACK_SEGMENTS {
                for seg in &segments[..segment_count] {
                    phys.deallocate(seg.phys, seg.pages);
                }
                return Err(Error::exhausted("back buffer needs too many fragmented chunks"));
            }
            // Try the whole remainder first, then progressively smaller runs
            // so a single free block still serves as much as possible.
            let mut chunk = remaining;
            let mut got = None;
            while chunk > 0 {
                if let Some(addr) = phys.allocate_zeroed(chunk) {
                    got = Some((addr, chunk));
                    break;
                }
                chunk /= 2;
            }
            let Some((addr, got_pages)) = got else {
                for seg in &segments[..segment_count] {
                    phys.deallocate(seg.phys, seg.pages);
                }
                return Err(Error::exhausted("not enough conventional memory for the back buffer"));
            };
            if segment_count == 0 {
                first_phys = addr;
            }
            let capacity = got_pages * 0x1000 / 4;
            let len_pixels = capacity.min(total_pixels - allocated_pixels);
            segments[segment_count] = BackSegment {
                start_pixel: allocated_pixels,
                len_pixels,
                ptr: phys_to_virt(addr) as *mut u32,
                phys: addr,
                pages: got_pages,
            };
            segment_count += 1;
            allocated_pixels += len_pixels;
            remaining -= got_pages;
        }

        Ok(Self {
            fb: fb as *mut u32,
            stride,
            width: w,
            height: h,
            swap_rb,
            segments,
            segment_count,
            total_pixels,
            back_pages: pages,
            back_phys: first_phys,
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
    pub fn back_buffer_segments(&self) -> usize {
        self.segment_count
    }

    #[inline]
    fn segment_of(&self, pixel: usize) -> usize {
        let mut i = 0;
        while i + 1 < self.segment_count && pixel >= self.segments[i + 1].start_pixel {
            i += 1;
        }
        i
    }

    /// Fill `len` pixels starting at tight-buffer index `start` with `color`,
    /// transparently crossing segment boundaries.
    fn fill_pixels(&mut self, start: usize, len: usize, color: u32) {
        let mut pos = start;
        let mut left = len;
        while left > 0 {
            let si = self.segment_of(pos);
            let seg = self.segments[si];
            let off = pos - seg.start_pixel;
            let take = left.min(seg.len_pixels - off);
            // SAFETY: `off + take <= seg.len_pixels`; segment pixels are live
            // conventional RAM owned by this Gfx.
            unsafe {
                core::slice::from_raw_parts_mut(seg.ptr.add(off), take).fill(color);
            }
            pos += take;
            left -= take;
        }
    }

    /// Read `out.len()` pixels starting at tight-buffer index `start`.
    fn read_pixels(&self, start: usize, out: &mut [u32]) {
        let mut pos = start;
        let mut done = 0usize;
        while done < out.len() {
            let si = self.segment_of(pos);
            let seg = self.segments[si];
            let off = pos - seg.start_pixel;
            let take = (out.len() - done).min(seg.len_pixels - off);
            // SAFETY: `off + take <= seg.len_pixels`; source is live RAM.
            let src = unsafe { core::slice::from_raw_parts(seg.ptr.add(off), take) };
            out[done..done + take].copy_from_slice(src);
            pos += take;
            done += take;
        }
    }

    /// Write `data` at tight-buffer index `start`.
    fn write_pixels(&mut self, start: usize, data: &[u32]) {
        let mut pos = start;
        let mut done = 0usize;
        while done < data.len() {
            let si = self.segment_of(pos);
            let seg = self.segments[si];
            let off = pos - seg.start_pixel;
            let take = (data.len() - done).min(seg.len_pixels - off);
            // SAFETY: `off + take <= seg.len_pixels`; destination is live RAM.
            unsafe {
                core::slice::from_raw_parts_mut(seg.ptr.add(off), take)
                    .copy_from_slice(&data[done..done + take]);
            }
            pos += take;
            done += take;
        }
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
        self.fill_pixels(0, self.total_pixels, c);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        let c = self.native(rgb);
        self.fill_native(x, y, w, h, c);
    }

    fn fill_native(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let Some((x1, y1, x2, y2)) = self.clip(x, y, w, h) else {
            return;
        };
        for row in y1..y2 {
            self.fill_pixels(row * self.width + x1, x2 - x1, color);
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
        let mut buf = [0u32; 256];
        for row in 0..(self.height - pixel_rows) {
            let src_row = (row + pixel_rows) * self.width;
            let dst_row = row * self.width;
            let mut col = 0usize;
            while col < self.width {
                let n = (self.width - col).min(buf.len());
                self.read_pixels(src_row + col, &mut buf[..n]);
                self.write_pixels(dst_row + col, &buf[..n]);
                col += n;
            }
        }
        self.fill_pixels(self.total_pixels - shift, shift, color);
    }

    /// Copy the back buffer to the real framebuffer, row by row, honouring the
    /// firmware stride. Uses `rep movsl` per row segment: fast in TCG and safe
    /// for linear framebuffers.
    pub fn present(&self) {
        self.present_rows(0, self.height);
    }

    /// Copy only scanlines `y0..y1` of the back buffer to the framebuffer
    /// (used by the text console to avoid a full-frame copy per log line).
    pub fn present_rows(&self, y0: usize, y1: usize) {
        let y0 = y0.min(self.height);
        let y1 = y1.min(self.height);
        for row in y0..y1 {
            let row_start = row * self.width;
            let row_end = row_start + self.width;
            let mut pos = row_start;
            while pos < row_end {
                let si = self.segment_of(pos);
                let seg = self.segments[si];
                let off = pos - seg.start_pixel;
                let take = (row_end - pos).min(seg.len_pixels - off);
                // SAFETY: row < height; source has `take` valid pixels and
                // destination has stride >= width pixels per row.
                unsafe {
                    let src = seg.ptr.add(off);
                    let dst = self.fb.add(row * self.stride + (pos - row_start));
                    copy_row(dst, src, take);
                }
                pos += take;
            }
        }
    }
}

/// Single owner of the kernel `Gfx` surface after boot. The console, the demo
/// host proxy and the boot code all reach it through [`with_gfx`], which runs
/// a closure inside an `irq_save` critical section; no `&mut Gfx` ever
/// escapes, so there is no raw-pointer aliasing between the console and the
/// demo host.
struct GfxCell {
    inner: UnsafeCell<Option<Gfx>>,
    busy: AtomicBool,
}

// SAFETY: single-core kernel; every access goes through `with_gfx` (IF=0) and
// the `busy` flag.
unsafe impl Sync for GfxCell {}

static GFX: GfxCell = GfxCell {
    inner: UnsafeCell::new(None),
    busy: AtomicBool::new(false),
};

/// Install the kernel `Gfx` surface as the global render target.
pub fn install(gfx: Gfx) {
    let was = cpu::irq_save();
    // SAFETY: boot-time single-threaded installation; IF=0.
    let slot = unsafe { &mut *GFX.inner.get() };
    *slot = Some(gfx);
    cpu::irq_restore(was);
}

/// Run `f` with exclusive access to the installed surface (interrupts
/// disabled). Returns `None` before [`install`] or when called re-entrantly
/// (a closure that triggers another `with_gfx`, e.g. through logging).
pub fn with_gfx<R>(f: impl FnOnce(&mut Gfx) -> R) -> Option<R> {
    let was = cpu::irq_save();
    if GFX.busy.swap(true, Ordering::Acquire) {
        cpu::irq_restore(was);
        return None;
    }
    // SAFETY: `busy` gives exclusive access on this single-core kernel.
    let slot = unsafe { &mut *GFX.inner.get() };
    let out = slot.as_mut().map(f);
    GFX.busy.store(false, Ordering::Release);
    cpu::irq_restore(was);
    out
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
