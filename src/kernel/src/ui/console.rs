//! Framebuffer text console: mirrors every `kprint!`/`kprintln!`/`report!`
//! line onto the screen the way a Linux boot console does on tty0.
//!
//! The console draws from the static log ring in `log` instead of keeping a
//! duplicate history buffer: log lines produced before the framebuffer is
//! mapped (early boot) or while the console is hidden stay in the ring, and
//! `attach()`/`show()` replay it into the character grid. While visible each
//! line is drawn incrementally into the back buffer and presented once per
//! line; scrolling moves the back buffer up and clears the bottom text row.
//! Rendering only happens while the console is visible: during the demo the
//! ring keeps accumulating lines and `show()` rebuilds the screen on demand
//! (F1 in the demo toggles it).
//!
//! The console never stores a pointer to the framebuffer: all drawing goes
//! through `ui::gfx::with_gfx`, which owns the single `Gfx` instance inside an
//! `irq_save` critical section. That keeps the console and the demo host from
//! aliasing one `&mut Gfx`.
//!
//! All entry points are safe to call with interrupts enabled or disabled; the
//! state is protected by the shared `arch::sync::IrqLock` critical section.
//! The log layer calls the registered `sink` while already holding its own
//! IF=0 critical section (nested `irq_save` is supported; the console cell is
//! never acquired recursively).

use crate::arch::sync::IrqLock;
use crate::ui::font_data::{GLYPH_H, GLYPH_W};
use crate::ui::gfx::{self, Gfx};

/// Largest supported text grid (covers 1920x1200 at scale 1 or 4K at scale 2).
const MAX_COLS: usize = 240;
const MAX_ROWS: usize = 80;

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
    /// True once `attach()` bound the grid to the installed `Gfx` surface.
    gfx_ready: bool,
    cols: usize,
    rows: usize,
    scale: usize,
    cx: usize,
    cy: usize,
    cells: [[u8; MAX_COLS]; MAX_ROWS],
    visible: bool,
    /// Dirty scanline range (pixel rows, `top == usize::MAX` means empty)
    /// accumulated since the last present, so each log line only copies the
    /// scanlines it actually touched to the framebuffer.
    dirty_top: usize,
    dirty_bottom: usize,
    /// Software pointer state (pixels in the framebuffer).
    ptr_on: bool,
    ptr_x: i32,
    ptr_y: i32,
}

/// Console state, guarded by the shared IRQ-safe cell. No entry point calls
/// another console entry point (rendering never logs), so the cell is never
/// acquired recursively.
static CONSOLE: IrqLock<Console> = IrqLock::new(Console {
    gfx_ready: false,
    cols: 0,
    rows: 0,
    scale: 1,
    cx: 0,
    cy: 0,
    cells: [[0u8; MAX_COLS]; MAX_ROWS],
    visible: false,
    dirty_top: usize::MAX,
    dirty_bottom: 0,
    ptr_on: false,
    ptr_x: 0,
    ptr_y: 0,
});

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

    #[inline]
    fn mark_dirty(&mut self, y0: usize, y1: usize) {
        if y0 >= y1 {
            return;
        }
        if y0 < self.dirty_top {
            self.dirty_top = y0;
        }
        if y1 > self.dirty_bottom {
            self.dirty_bottom = y1;
        }
    }

    /// Present the accumulated dirty scanlines and reset the range.
    fn present_dirty(&mut self, g: &mut Gfx) {
        if self.dirty_top < self.dirty_bottom {
            g.present_rows(self.dirty_top, self.dirty_bottom);
            self.dirty_top = usize::MAX;
            self.dirty_bottom = 0;
        }
    }

    fn draw_cell(&mut self, x: usize, y: usize, g: Option<&mut Gfx>) {
        if !self.visible {
            return;
        }
        let Some(g) = g else {
            return;
        };
        // draw_char only paints foreground pixels. Replace the entire cell
        // so spaces and narrower glyphs also erase the previous contents.
        let (w, h) = (self.char_w(), self.line_h());
        let (px, py) = ((x * w) as i32, (y * h) as i32);
        g.fill_rect(px, py, w as i32, h as i32, BG);
        let ch = self.cells[y][x];
        if ch != 0 && ch != b' ' {
            g.draw_char(px, py, ch, self.scale, FG);
        }
        self.mark_dirty(y * h, (y + 1) * h);
    }

    fn clear_row(&mut self, y: usize, g: Option<&mut Gfx>) {
        if !self.visible {
            return;
        }
        let Some(g) = g else {
            return;
        };
        g.fill_rect(
            0,
            (y * self.line_h()) as i32,
            (self.cols * self.char_w()) as i32,
            self.line_h() as i32,
            BG,
        );
        let y0 = y * self.line_h();
        self.mark_dirty(y0, y0 + self.line_h());
    }

    fn newline(&mut self, g: Option<&mut Gfx>) {
        self.cx = 0;
        if self.cy + 1 < self.rows {
            self.cy += 1;
            self.cells[self.cy] = [0u8; MAX_COLS];
            self.clear_row(self.cy, g);
        } else {
            // Scroll one text row up.
            let rows = self.rows;
            for r in 1..rows {
                self.cells[r - 1] = self.cells[r];
            }
            self.cells[rows - 1] = [0u8; MAX_COLS];
            if self.visible {
                if let Some(g) = g {
                    g.scroll_up(self.line_h(), BG);
                    let full = rows * self.line_h();
                    self.mark_dirty(0, full);
                }
            }
            self.cy = rows - 1;
        }
    }

    fn put(&mut self, byte: u8, mut g: Option<&mut Gfx>) {
        match byte {
            b'\n' => self.newline(g),
            b'\r' => self.cx = 0,
            8 | 127 => {
                if self.cx != 0 {
                    self.cx -= 1;
                    self.cells[self.cy][self.cx] = b' ';
                    self.draw_cell(self.cx, self.cy, g);
                }
            }
            b'\t' => {
                let target = (self.cx + 8) & !7;
                while self.cx < target && self.cx < self.cols {
                    self.cells[self.cy][self.cx] = b' ';
                    self.draw_cell(self.cx, self.cy, g.as_deref_mut());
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
                    self.newline(g.as_deref_mut());
                }
                self.cells[self.cy][self.cx] = ch;
                self.draw_cell(self.cx, self.cy, g);
                self.cx += 1;
            }
        }
    }

    /// Repaint the entire grid from scratch (attach, or F1 toggling back).
    fn render_full(&mut self, g: &mut Gfx) {
        if self.cols == 0 || self.rows == 0 {
            return;
        }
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
        self.draw_pointer(g);
        g.present();
        self.dirty_top = usize::MAX;
        self.dirty_bottom = 0;
    }

    /// Repaint the character cells under the software pointer (erases it from
    /// the back buffer without presenting).
    fn erase_pointer(&mut self, g: &mut Gfx) {
        if !self.ptr_on || !self.visible || self.cols == 0 || self.rows == 0 {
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
        let cx1 = x1.div_ceil(cw).min(self.cols);
        let cy0 = (y0 / lh).min(self.rows - 1);
        let cy1 = y1.div_ceil(lh).min(self.rows);
        for cy in cy0..cy1 {
            for cx in cx0..cx1 {
                self.draw_cell(cx, cy, Some(g));
            }
        }
    }

    /// Draw the software pointer into the back buffer (caller presents).
    fn draw_pointer(&mut self, g: &mut Gfx) {
        if !self.ptr_on || !self.visible {
            return;
        }
        let s = self.scale as i32;
        for (row, &bits) in PTR_ROWS.iter().enumerate() {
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
        let s = self.scale;
        let y0 = self.ptr_y.max(0) as usize;
        let y1 = (self.ptr_y + (PTR_H * s) as i32).max(0) as usize;
        self.mark_dirty(y0, y1);
    }

    fn clamp_pointer(&mut self, w: i32, h: i32) {
        let s = self.scale as i32;
        let max_x = (w - PTR_W as i32 * s).max(0);
        let max_y = (h - PTR_H as i32 * s).max(0);
        self.ptr_x = self.ptr_x.clamp(0, max_x);
        self.ptr_y = self.ptr_y.clamp(0, max_y);
    }

    /// Replay the log ring into the character grid without drawing. Caller
    /// holds the console cell; `log::replay` runs under the log critical
    /// section, so the grid is rebuilt atomically with respect to new lines.
    fn replay_ring(&mut self) {
        crate::log::replay(|chunk| {
            for &b in chunk {
                self.put(b, None);
            }
        });
    }
}

/// Bind the console to the supplied framebuffer surface and replay the log
/// ring. Called by the boot orchestration with the render target it just
/// installed, so the console does not look up the global surface implicitly.
pub fn attach(g: &mut Gfx) {
    let mut c = CONSOLE.lock();
    let (w, h) = (g.width(), g.height());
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
    c.gfx_ready = true;
    c.visible = false;
    c.ptr_on = false;
    c.ptr_x = 0;
    c.ptr_y = 0;

    // Replay the log ring into the grid without drawing, then paint once.
    c.replay_ring();
    c.visible = true;
    c.render_full(g);
}

/// Append text to the console (called by the logging macros). Lines emitted
/// before `attach()` or while the console is hidden are kept by the log ring
/// only and replayed by `attach()`/`show()`.
pub fn write_str(s: &str) {
    let mut c = CONSOLE.lock();
    if !c.gfx_ready || !c.visible {
        return;
    }
    // Lift the software pointer off the back buffer before new text lands on
    // top of it, then put it back after the characters were drawn. If the
    // surface is busy (re-entrant call) only the grid is updated; the next
    // full render repaints it.
    let drew = gfx::with_gfx(|g| {
        c.erase_pointer(g);
        for &b in s.as_bytes() {
            c.put(b, Some(&mut *g));
        }
        if c.visible {
            c.draw_pointer(g);
            c.present_dirty(g);
        }
    })
    .is_some();
    if !drew {
        for &b in s.as_bytes() {
            c.put(b, None);
        }
    }
}

/// Move the console's software mouse pointer by a relative delta (framebuffer
/// pixels). The pointer starts at the screen centre on first use and is
/// clamped to the screen. Only drawn while the console is visible.
pub fn pointer_move(dx: i32, dy: i32) {
    let mut c = CONSOLE.lock();
    if c.visible && c.gfx_ready && c.cols > 0 && c.rows > 0 {
        gfx::with_gfx(|g| {
            let (w, h) = (g.width() as i32, g.height() as i32);
            if !c.ptr_on {
                c.ptr_x = w / 2;
                c.ptr_y = h / 2;
                c.ptr_on = true;
            } else {
                c.erase_pointer(g);
            }
            c.ptr_x += dx;
            c.ptr_y += dy;
            c.clamp_pointer(w, h);
            c.draw_pointer(g);
            c.present_dirty(g);
        });
    }
}

/// Place the console's software mouse pointer from an absolute pointer report
/// (e.g. tablet / VMware virtual mouse): `x`/`y` in `0..=x_max`/`0..=y_max`.
pub fn pointer_abs(x: i32, y: i32, x_max: i32, y_max: i32) {
    let mut c = CONSOLE.lock();
    if c.visible && c.gfx_ready && c.cols > 0 && c.rows > 0 {
        gfx::with_gfx(|g| {
            if c.ptr_on {
                c.erase_pointer(g);
            }
            let s = c.scale as i32;
            let (w, h) = (g.width() as i32, g.height() as i32);
            let sw = (w - PTR_W as i32 * s).max(0) as i64;
            let sh = (h - PTR_H as i32 * s).max(0) as i64;
            let xm = x_max.max(1) as i64;
            let ym = y_max.max(1) as i64;
            c.ptr_x = ((x.clamp(0, x_max.max(1)) as i64 * sw) / xm) as i32;
            c.ptr_y = ((y.clamp(0, y_max.max(1)) as i64 * sh) / ym) as i32;
            c.ptr_on = true;
            c.clamp_pointer(w, h);
            c.draw_pointer(g);
            c.present_dirty(g);
        });
    }
}

/// Show the console: rebuild the grid from the log ring and present it.
pub fn show() {
    let mut c = CONSOLE.lock();
    c.visible = true;
    if !c.gfx_ready {
        return;
    }
    // Rebuild the screen from the ring so the hidden console keeps no
    // duplicate history.
    c.cx = 0;
    c.cy = 0;
    c.cells = [[0u8; MAX_COLS]; MAX_ROWS];
    c.visible = false;
    c.replay_ring();
    c.visible = true;
    gfx::with_gfx(|g| c.render_full(g));
}

/// Restore the live TTY grid (including user output absent from the log ring).
pub(crate) fn resume_tty() {
    let mut c = CONSOLE.lock();
    c.visible = true;
    gfx::with_gfx(|g| c.render_full(g));
}

/// Suspend console drawing without discarding the live grid.
pub fn hide() {
    CONSOLE.lock().visible = false;
}

/// `log` sink: mirror one formatted log piece onto the framebuffer console.
pub fn sink(s: &str) {
    write_str(s);
}

/// Hold on the boot log console (Linux-tty style) until the user presses
/// Enter. Enter can come from PS/2 or USB HID; `drivers::poll()` drains xHCI
/// event rings so USB keyboards work even without a working MSI/MSI-X
/// interrupt. PS/2 is also polled here: if the 8042 raises OBF but IRQ1 never
/// reaches the CPU, the scancode is still read, decoded and reported. Mouse
/// events move a software pointer over the console so pointer input can be
/// checked without entering the demo.
pub fn run_boot_screen_until_enter() {
    let mut mouse_seen = false;
    let mut abs_seen = false;
    loop {
        crate::drivers::poll();
        // One-shot boot-console diagnostics (selftest builds): show PS/2
        // bytes arriving on IRQ1 or only via polling, so a machine whose
        // built-in keyboard fails can be diagnosed from the boot screen alone.
        #[cfg(feature = "selftest")]
        crate::diag::watch_ps2();
        #[cfg(feature = "selftest")]
        crate::diag::poll();
        while let Some(ev) = crate::input::pop() {
            match ev {
                crate::input::InputEvent::Key(k) => {
                    if k.pressed && k.key == crate::input::Key::Enter {
                        // Forward nothing: Enter just dismisses the console.
                        // Swallow the matching release too by draining later.
                        return;
                    }
                }
                crate::input::InputEvent::Mouse(m) => {
                    if !mouse_seen {
                        mouse_seen = true;
                        crate::kprintln!(
                            "[input] mouse: dx {} dy {} buttons {} ({})",
                            m.dx,
                            m.dy,
                            m.buttons,
                            m.source.as_str()
                        );
                    }
                    pointer_move(m.dx as i32, m.dy as i32);
                }
                crate::input::InputEvent::PointerAbs(a) => {
                    if !abs_seen {
                        abs_seen = true;
                        crate::kprintln!(
                            "[input] pointer: x {} y {} buttons {} ({})",
                            a.x,
                            a.y,
                            a.buttons,
                            a.source.as_str()
                        );
                    }
                    pointer_abs(a.x, a.y, a.x_max, a.y_max);
                }
            }
        }
        crate::task::thread::sleep_ms(10);
    }
}

pub(crate) fn geometry() -> (u16, u16) {
    let c = CONSOLE.lock();
    (c.rows as u16, c.cols as u16)
}
