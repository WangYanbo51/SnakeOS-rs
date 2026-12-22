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
        g.present();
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
    let mut newline = false;
    for &b in s.as_bytes() {
        if b == b'\n' {
            newline = true;
        }
        c.put(b);
    }
    if newline && c.visible && !c.gfx.is_null() {
        let g = unsafe { &mut *c.gfx };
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
