//! Framebuffer text console: mirrors every `kprint!`/`kprintln!`/`report!`
//! line onto the screen the way a Linux boot console does on tty0.
//!
//! The console keeps its own static character grid, so log lines produced
//! before the framebuffer is mapped (early boot) are buffered as raw bytes and
//! replayed as soon as `attach()` hands it the kernel `Gfx` surface. After
//! that each line is drawn incrementally into the back buffer and presented
//! once per line; scrolling moves the back buffer up and clears the bottom
//! text row. Rendering only happens while the console is visible: during the
//! demo the grid keeps accumulating lines and `show()` replays the whole
//! screen on demand (F1 in the demo toggles it).
//!
//! All entry points are safe to call with interrupts enabled or disabled; the
//! state is protected by the single-core `irq_save` critical section. Log
//! macros call it while already holding `SerialGuard` (IF=0).

use core::cell::UnsafeCell;
use core::fmt;

use crate::arch::cpu;
use crate::ui::gfx::Gfx;
use crate::ui::font_data::{GLYPH_H, GLYPH_W};

/// Largest supported text grid (covers 1920x1200 at scale 1 or 4K at scale 2).
const MAX_COLS: usize = 240;
const MAX_ROWS: usize = 80;
/// Raw log bytes kept before `attach()` (early boot logs are replayed).
const PRE_BUF: usize = 16 * 1024;

const BG: u32 = 0x000B0F14;
const FG: u32 = 0x00D8DEE9;
/// Software mouse pointer shown over the console grid so pointer input can be
/// verified on the boot screen (the demo draws its own cursor). 11 x 18
/// pixels at scale 1, one bit per column (bit 10 = leftmost).
const PTR_W: usize = 11;
const PTR_H: usize = 18;
const PTR_ROWS: [u16; PTR_H] = [
    0x400, 0x600, 0x500, 0x480, 0x440, 0x420, 0x410, 0x408, 0x404, 0x402, 0x41E, 0x490, 0x488,
    0x508, 0x608, 0x404, 0x004, 0x006,
];
const PTR_COLOR: u32 = 0x00FFFFFF;

struct Console {
    /// Kernel `Gfx` surface; null until `attach()`.
    gfx: *mut Gfx,
    cols: usize,
    rows: usize,
    scale: usize,
    cx: usize,
    cy: usize,
    cells: [[u8; MAX_COLS]; MAX_ROWS],
    pre: [u8; PRE_BUF],
    pre_len: usize,
    visible: bool,
    /// Software pointer state (pixels in the framebuffer).
    ptr_on: bool,
    ptr_x: i32,
    ptr_y: i32,
}

struct ConsoleCell(UnsafeCell<Console>);
// SAFETY: accessed only through entry points below; every access runs inside
// an `irq_save` critical section on this single-core kernel, and no console
// entry point calls another one re-entrantly (rendering never logs).
unsafe impl Sync for ConsoleCell {}

static CONSOLE: ConsoleCell = ConsoleCell(UnsafeCell::new(Console {
    gfx: core::ptr::null_mut(),
    cols: 0,
    rows: 0,
    scale: 1,
    cx: 0,
    cy: 0,
    cells: [[0u8; MAX_COLS]; MAX_ROWS],
    pre: [0u8; PRE_BUF],
    pre_len: 0,
    visible: false,
    ptr_on: false,
    ptr_x: 0,
    ptr_y: 0,
}));

#[inline]
fn cell_w() -> usize {
    GLYPH_W
}

impl Console {
    #[inline]
    fn line_h(&self) -> usize {
        GLYPH_H * self.scale
    }

    #[inline]
    fn char_w(&self) -> usize {
        cell_w() * self.scale
    }

    fn draw_cell(&mut self, x: usize, y: usize, ch: u8) {
        if !self.visible || self.gfx.is_null() {
            return;
        }
        // SAFETY: `gfx` is the live kernel `Gfx` installed by `attach()`; the
        // console is only ever touched from the single boot/demo thread or
        // with interrupts disabled.
        let g = unsafe { &mut *self.gfx };
        g.draw_char(
            (x * self.char_w()) as i32,
            (y * self.line_h()) as i32,
            ch,
            self.scale,
            FG,
        );
    }

    fn clear_row(&mut self, y: usize) {
        if !self.visible || self.gfx.is_null() {
            return;
        }
        let g = unsafe { &mut *self.gfx };
        g.fill_rect(
            0,
            (y * self.line_h()) as i32,
            (self.cols * self.char_w()) as i32,
            self.line_h() as i32,
            BG,
        );
    }

    fn newline(&mut self) {
        self.cx = 0;
        if self.cy + 1 < self.rows {
            self.cy += 1;
            self.cells[self.cy] = [0u8; MAX_COLS];
            self.clear_row(self.cy);
        } else {
            // Scroll one text row up.
            let rows = self.rows;
            for r in 1..rows {
                self.cells[r - 1] = self.cells[r];
            }
            self.cells[rows - 1] = [0u8; MAX_COLS];
            if self.visible && !self.gfx.is_null() {
                let g = unsafe { &mut *self.gfx };
                g.scroll_up(self.line_h(), BG);
            }
            self.cy = rows - 1;
        }
    }

    fn put(&mut self, byte: u8) {
        match byte {
            b'\n' => self.newline(),
            b'\r' => self.cx = 0,
            b'\t' => {
                let target = (self.cx + 8) & !7;
                while self.cx < target && self.cx < self.cols {
                    self.cells[self.cy][self.cx] = b' ';
                    self.draw_cell(self.cx, self.cy, b' ');
                    self.cx += 1;
                }
            }
            _ => {
                let ch = if (0x20..0x7F).contains(&byte) {
                    byte
                } else {
                    b'?'
                };
                if self.cx >= self.cols {
                    self.newline();
                }
                self.cells[self.cy][self.cx] = ch;
                self.draw_cell(self.cx, self.cy, ch);
                self.cx += 1;
            }
        }
    }

    /// Repaint the entire grid from scratch (attach, or F1 toggling back).
    fn render_full(&mut self) {
        if self.gfx.is_null() || self.cols == 0 || self.rows == 0 {
            return;
        }
        {
            let g = unsafe { &mut *self.gfx };
            g.clear(BG);
            for y in 0..self.rows {
                for x in 0..self.cols {
                    let ch = self.cells[y][x];
                    if ch != 0 {
                        g.draw_char(
                            (x * self.char_w()) as i32,
                            (y * self.line_h()) as i32,
                            ch,
                            self.scale,
                            FG,
                        );
                    }
                }
            }
        }
        self.draw_pointer();
        let g = unsafe { &mut *self.gfx };
        g.present();
    }

    /// Repaint the character cells under the software pointer (erases it from
    /// the back buffer without presenting).
    fn erase_pointer(&mut self) {
        if !self.ptr_on || self.gfx.is_null() || !self.visible || self.cols == 0 || self.rows == 0
        {
            return;
        }
        let s = self.scale as i32;
        let cw = self.char_w();
        let lh = self.line_h();
        let x0 = self.ptr_x.max(0) as usize;
        let y0 = self.ptr_y.max(0) as usize;
        let x1 = (self.ptr_x + PTR_W as i32 * s).max(0) as usize;
        let y1 = (self.ptr_y + PTR_H as i32 * s).max(0) as usize;
        let cx0 = (x0 / cw).min(self.cols - 1);
        let cx1 = ((x1 + cw - 1) / cw).min(self.cols);
        let cy0 = (y0 / lh).min(self.rows - 1);
        let cy1 = ((y1 + lh - 1) / lh).min(self.rows);
        let g = unsafe { &mut *self.gfx };
        for cy in cy0..cy1 {
            for cx in cx0..cx1 {
                let px = (cx * cw) as i32;
                let py = (cy * lh) as i32;
                g.fill_rect(px, py, cw as i32, lh as i32, BG);
                let ch = self.cells[cy][cx];
                if ch != 0 {
                    g.draw_char(px, py, ch, self.scale, FG);
                }
            }
        }
    }

    /// Draw the software pointer into the back buffer (caller presents).
    fn draw_pointer(&mut self) {
        if !self.ptr_on || self.gfx.is_null() || !self.visible {
            return;
        }
        let s = self.scale as i32;
        let g = unsafe { &mut *self.gfx };
        for row in 0..PTR_H {
            let bits = PTR_ROWS[row];
            let mut col = 0usize;
            while col < PTR_W {
                if bits & (1 << (PTR_W - 1 - col)) != 0 {
                    let start = col;
                    while col < PTR_W && bits & (1 << (PTR_W - 1 - col)) != 0 {
                        col += 1;
                    }
                    g.fill_rect(
                        self.ptr_x + start as i32 * s,
                        self.ptr_y + row as i32 * s,
                        (col - start) as i32 * s,
                        s,
                        PTR_COLOR,
                    );
                } else {
                    col += 1;
                }
            }
        }
    }

    fn clamp_pointer(&mut self) {
        if self.gfx.is_null() {
            return;
        }
        let g = unsafe { &*self.gfx };
        let s = self.scale as i32;
        let max_x = (g.width() as i32 - PTR_W as i32 * s).max(0);
        let max_y = (g.height() as i32 - PTR_H as i32 * s).max(0);
        self.ptr_x = self.ptr_x.clamp(0, max_x);
        self.ptr_y = self.ptr_y.clamp(0, max_y);
    }

    fn pre_push(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.pre_len >= PRE_BUF {
                // Drop the oldest half; the screen will show the newer logs.
                self.pre.copy_within(PRE_BUF / 2..PRE_BUF, 0);
                self.pre_len = PRE_BUF / 2;
            }
            self.pre[self.pre_len] = b;
            self.pre_len += 1;
        }
    }
}

/// Bind the console to the kernel framebuffer and replay early logs.
/// Call once after `Gfx::new`.
pub fn attach(gfx: &mut Gfx) {
    let was = cpu::irq_save();
    // SAFETY: single-core critical section.
    let c = unsafe { &mut *CONSOLE.0.get() };
    let w = gfx.width();
    let h = gfx.height();
    // Use double-size glyphs on high-resolution panels so 4K/1440p remains
    // readable (240 cols max, 67 rows at 4K).
    let scale = if w > 1920 || h > 1200 { 2 } else { 1 };
    let cw = GLYPH_W * scale;
    let lh = GLYPH_H * scale;
    c.scale = scale;
    c.cols = (w / cw).clamp(1, MAX_COLS);
    c.rows = (h / lh).clamp(1, MAX_ROWS);
    c.cx = 0;
    c.cy = 0;
    c.cells = [[0u8; MAX_COLS]; MAX_ROWS];
    c.gfx = gfx as *mut Gfx;
    c.visible = true;
    c.ptr_on = false;
    c.ptr_x = 0;
    c.ptr_y = 0;

    // Replay early logs into the grid without drawing, then paint once.
    let len = c.pre_len;
    c.visible = false;
    for i in 0..len {
        let b = c.pre[i];
        c.put(b);
    }
    c.pre_len = 0;
    c.visible = true;
    c.render_full();
    cpu::irq_restore(was);
}

/// Append text to the console (called by the logging macros).
pub fn write_str(s: &str) {
    let was = cpu::irq_save();
    // SAFETY: single-core critical section.
    let c = unsafe { &mut *CONSOLE.0.get() };
    if c.gfx.is_null() {
        c.pre_push(s.as_bytes());
        cpu::irq_restore(was);
        return;
    }
    // Lift the software pointer off the back buffer before new text lands on
    // top of it, then put it back after the characters were drawn.
    c.erase_pointer();
    let mut newline = false;
    for &b in s.as_bytes() {
        if b == b'\n' {
            newline = true;
        }
        c.put(b);
    }
    if c.visible && !c.gfx.is_null() {
        c.draw_pointer();
        if newline {
            let g = unsafe { &mut *c.gfx };
            g.present();
        }
    }
    cpu::irq_restore(was);
}

/// Move the console's software mouse pointer by a relative delta (framebuffer
/// pixels). The pointer starts at the screen centre on first use and is
/// clamped to the screen. Only drawn while the console is visible.
pub fn pointer_move(dx: i32, dy: i32) {
    let was = cpu::irq_save();
    // SAFETY: single-core critical section.
    let c = unsafe { &mut *CONSOLE.0.get() };
    if c.visible && !c.gfx.is_null() && c.cols > 0 && c.rows > 0 {
        if !c.ptr_on {
            let g = unsafe { &*c.gfx };
            c.ptr_x = g.width() as i32 / 2;
            c.ptr_y = g.height() as i32 / 2;
            c.ptr_on = true;
        } else {
            c.erase_pointer();
        }
        c.ptr_x += dx;
        c.ptr_y += dy;
        c.clamp_pointer();
        c.draw_pointer();
        let g = unsafe { &*c.gfx };
        g.present();
    }
    cpu::irq_restore(was);
}

/// Place the console's software mouse pointer from an absolute pointer report
/// (e.g. tablet / VMware virtual mouse): `x`/`y` in `0..=x_max`/`0..=y_max`.
pub fn pointer_abs(x: i32, y: i32, x_max: i32, y_max: i32) {
    let was = cpu::irq_save();
    // SAFETY: single-core critical section.
    let c = unsafe { &mut *CONSOLE.0.get() };
    if c.visible && !c.gfx.is_null() && c.cols > 0 && c.rows > 0 {
        if c.ptr_on {
            c.erase_pointer();
        }
        let s = c.scale as i32;
        let (w, h) = {
            let g = unsafe { &*c.gfx };
            (g.width() as i32, g.height() as i32)
        };
        let sw = (w - PTR_W as i32 * s).max(0) as i64;
        let sh = (h - PTR_H as i32 * s).max(0) as i64;
        let xm = x_max.max(1) as i64;
        let ym = y_max.max(1) as i64;
        c.ptr_x = ((x.clamp(0, x_max.max(1)) as i64 * sw) / xm) as i32;
        c.ptr_y = ((y.clamp(0, y_max.max(1)) as i64 * sh) / ym) as i32;
        c.ptr_on = true;
        c.clamp_pointer();
        c.draw_pointer();
        let g = unsafe { &*c.gfx };
        g.present();
    }
    cpu::irq_restore(was);
}

/// Show the console (redraws the whole grid and presents it).
pub fn show() {
    let was = cpu::irq_save();
    unsafe {
        let c = &mut *CONSOLE.0.get();
        c.visible = true;
        c.render_full();
    }
    cpu::irq_restore(was);
}

/// Hide the console: logs keep entering the grid, but nothing is drawn until
/// `show()` is called again.
pub fn hide() {
    let was = cpu::irq_save();
    unsafe {
        (*CONSOLE.0.get()).visible = false;
    }
    cpu::irq_restore(was);
}

/// `fmt::Write` adapter used by `kprint!`/`kprintln!`/`report!`.
pub struct ConsoleWriter;

impl fmt::Write for ConsoleWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_str(s);
        Ok(())
    }
}
