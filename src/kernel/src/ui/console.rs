//! Framebuffer virtual terminals. Kernel diagnostics target the boot terminal.
//!
//! The boot terminal replays the static log ring. Each virtual terminal keeps
//! its own live grid and bounded scrollback. Logs before the framebuffer is
//! mapped (early boot) or while the console is hidden stay in the ring, and
//! `attach()`/`show()` replay it into the character grid. While visible each
//! line is drawn incrementally into the back buffer and presented once per
//! line; scrolling moves the back buffer up and clears the bottom text row.
//! User framebuffer access suspends drawing until the lease is released.
//! All drawing goes through ui::gfx::with_gfx, which serializes Gfx access.
//!
//! All entry points are safe to call with interrupts enabled or disabled; the
//! state is protected by the shared `arch::sync::IrqLock` critical section.
//! The log layer calls the registered `sink` while already holding its own
//! IF=0 critical section (nested `irq_save` is supported; the console cell is
//! never acquired recursively).

use crate::arch::sync::IrqLock;
use crate::ui::gfx::{self, Gfx};
use snake_font::{columns, Glyph, GLYPH_H, GLYPH_W};

/// Largest supported text grid (covers 1920x1200 at scale 1 or 4K at scale 2).
const MAX_COLS: usize = 240;
const MAX_ROWS: usize = 80;

const BG: u32 = 0x000B0F14;
const FG: u32 = 0x00D8DEE9;
/// Software mouse pointer shown over the console grid so pointer input can be
/// verified on the boot screen. 11 x 18
/// pixels at scale 1, one bit per column (bit 10 = leftmost).
const PTR_W: usize = 11;
const PTR_H: usize = 18;
const PTR_ROWS: [u16; PTR_H] = [
    0x400, 0x600, 0x500, 0x480, 0x440, 0x420, 0x410, 0x408, 0x404, 0x402, 0x41E, 0x490, 0x488,
    0x508, 0x608, 0x404, 0x004, 0x006,
];
const PTR_COLOR: u32 = 0x00FFFFFF;

use snake_logic::console::{
    csi::{Action, Decoder},
    viewport::{History, Row, View},
};
use snake_user_abi::types::TTY_COUNT;
const SCROLL_ROWS: usize = 128;
const COLORS: [u32; 17] = [
    FG, 0x161b22, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf, 0x707b8c,
    0xff8585, 0xb5ed96, 0xffdc93, 0x85caff, 0xe196ff, 0x78e6eb, 0xffffff,
];
const TAIL: char = '\x01';
pub(crate) fn install_font(font: &'static [u8]) {
    for c in &mut BANK.lock().screens {
        c.font = Some(font);
    }
}
struct Console {
    font: Option<&'static [u8]>,
    decoder: Decoder,
    cursor: bool,
    fg: u8,
    colors: [[u8; MAX_COLS]; MAX_ROWS],
    history: History<SCROLL_ROWS>,
    past: [[char; MAX_COLS]; SCROLL_ROWS],
    past_colors: [[u8; MAX_COLS]; SCROLL_ROWS],
    /// True once `attach()` bound the grid to the installed `Gfx` surface.
    gfx_ready: bool,
    cols: usize,
    rows: usize,
    scale: usize,
    cx: usize,
    cy: usize,
    cells: [[char; MAX_COLS]; MAX_ROWS],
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
struct Bank {
    active: usize,
    screens: [Console; TTY_COUNT],
}
impl Bank {
    fn current(&mut self) -> &mut Console {
        &mut self.screens[self.active]
    }
}

static BANK: IrqLock<Bank> = IrqLock::new(Bank {
    active: 0,
    screens: [const {
        Console {
            history: History::EMPTY,
            past: [['\0'; MAX_COLS]; SCROLL_ROWS],
            past_colors: [[0; MAX_COLS]; SCROLL_ROWS],
            font: None,
            decoder: Decoder::new(),
            cursor: false,
            fg: 0,
            colors: [[0; MAX_COLS]; MAX_ROWS],
            gfx_ready: false,
            cols: 0,
            rows: 0,
            scale: 0,
            cx: 0,
            cy: 0,
            cells: [['\0'; MAX_COLS]; MAX_ROWS],
            visible: false,
            dirty_top: 0,
            dirty_bottom: 0,
            ptr_on: false,
            ptr_x: 0,
            ptr_y: 0,
        }
    }; TTY_COUNT],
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
        let x = if self.cells[y][x] == TAIL {
            x.saturating_sub(1)
        } else {
            x
        };
        let ch = self.cells[y][x];
        let (w, h) = (self.char_w(), self.line_h());
        let (px, py) = ((x * w) as i32, (y * h) as i32);
        g.fill_rect(px, py, (columns(ch) * w) as i32, h as i32, BG);
        if ch != '\0' && ch != ' ' {
            g.draw_char(
                px,
                py,
                Glyph::lookup(ch, self.font.unwrap_or_default()),
                self.scale,
                COLORS[self.colors[y][x] as usize],
            );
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
            self.cells[self.cy] = ['\0'; MAX_COLS];
            self.clear_row(self.cy, g);
        } else {
            // Preserve the evicted row, including wide glyph tails and colors.
            let slot = self.history.push();
            self.past[slot] = self.cells[0];
            self.past_colors[slot] = self.colors[0];
            let rows = self.rows;
            for r in 1..rows {
                self.cells[r - 1] = self.cells[r];
                self.colors[r - 1] = self.colors[r];
            }
            self.cells[rows - 1] = ['\0'; MAX_COLS];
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

    fn draw_cursor(&mut self, g: &mut Gfx) {
        if !self.cursor || !self.visible || !self.history.live() {
            return;
        }
        let h = self.line_h();
        let end = (self.cy + 1) * h;
        g.fill_rect(
            (self.cx.min(self.cols - 1) * self.char_w()) as i32,
            (end - 2 * self.scale) as i32,
            self.char_w() as i32,
            (2 * self.scale) as i32,
            FG,
        );
        self.mark_dirty(end - 2 * self.scale, end);
    }
    fn output(&mut self, b: char, mut g: Option<&mut Gfx>, user: bool) {
        if !user {
            let fg = self.fg;
            self.fg = 0;
            self.put(b, g);
            self.fg = fg;
            return;
        }
        if !b.is_ascii() {
            self.decoder = Decoder::new();
            self.put(b, g);
            return;
        }
        match self.decoder.feed(b as u8) {
            Action::Print(ch) => self.put(char::from(ch), g),
            Action::Color(index) => self.fg = index,
            Action::Cursor(on) => self.cursor = on,
            Action::Move(dir, n) => match dir {
                b'A' => self.cy = self.cy.saturating_sub(n),
                b'B' => self.cy = (self.cy + n).min(self.rows - 1),
                b'C' => self.cx = (self.cx + n).min(self.cols - 1),
                _ => self.cx = self.cx.saturating_sub(n),
            },
            Action::Position(y, x) => {
                self.cx = x.min(self.cols - 1);
                self.cy = y.min(self.rows - 1);
            }
            Action::EraseLine => {
                let from = self.lead(self.cx);
                for x in from..self.cols {
                    self.cells[self.cy][x] = '\0';
                    self.draw_cell(x, self.cy, g.as_deref_mut());
                }
            }
            Action::Clear => {
                for y in 0..self.rows {
                    self.cells[y].fill('\0');
                    self.clear_row(y, g.as_deref_mut());
                }
            }
            Action::Ignore => {}
        }
    }
    fn lead(&self, x: usize) -> usize {
        if x < self.cols && self.cells[self.cy][x] == TAIL {
            x.saturating_sub(1)
        } else {
            x
        }
    }
    // Editing either half must remove both cells before drawing its replacement.
    fn erase_wide(&mut self, x: usize, mut g: Option<&mut Gfx>) {
        let start = self.lead(x);
        if columns(self.cells[self.cy][start]) == 2 {
            for i in start..start + 2 {
                self.cells[self.cy][i] = '\0';
                self.draw_cell(i, self.cy, g.as_deref_mut());
            }
        }
    }
    fn put(&mut self, ch: char, mut g: Option<&mut Gfx>) {
        match ch {
            '\n' => self.newline(g),
            '\r' => self.cx = 0,
            '\x08' | '\x7f' => {
                if self.cx != 0 {
                    self.cx = self.lead(self.cx - 1);
                    self.erase_wide(self.cx, g.as_deref_mut());
                    self.cells[self.cy][self.cx] = ' ';
                    self.draw_cell(self.cx, self.cy, g);
                }
            }
            '\t' => {
                let end = ((self.cx + 8) & !7).min(self.cols);
                while self.cx < end {
                    self.put(' ', g.as_deref_mut())
                }
            }
            _ => {
                let ch = if ch.is_control() || columns(ch) > self.cols {
                    '?'
                } else {
                    ch
                };
                let width = columns(ch);
                if self.cx + width > self.cols {
                    self.newline(g.as_deref_mut())
                }
                for i in self.cx..self.cx + width {
                    self.erase_wide(i, g.as_deref_mut())
                }
                self.cells[self.cy][self.cx] = ch;
                self.colors[self.cy][self.cx] = self.fg;
                if width == 2 {
                    self.cells[self.cy][self.cx + 1] = TAIL
                }
                self.draw_cell(self.cx, self.cy, g);
                self.cx += width;
            }
        }
    }
    /// Repaint the entire grid from scratch (attach, or F1 redraw).
    fn render_full(&mut self, g: &mut Gfx) {
        if self.cols == 0 || self.rows == 0 {
            return;
        }
        g.clear(BG);
        for y in 0..self.rows {
            let (chars, colors) = match self.history.row(y) {
                Row::Past(i) => (&self.past[i], &self.past_colors[i]),
                Row::Live(i) => (&self.cells[i], &self.colors[i]),
            };
            for x in 0..self.cols {
                let ch = chars[x];
                if ch != '\0' && ch != TAIL {
                    g.draw_char(
                        (x * self.char_w()) as i32,
                        (y * self.line_h()) as i32,
                        Glyph::lookup(ch, self.font.unwrap_or_default()),
                        self.scale,
                        COLORS[colors[x] as usize],
                    );
                }
            }
        }
        self.draw_cursor(g);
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
                self.put(char::from(b), None);
            }
        });
    }
}

/// Bind the console to the supplied framebuffer surface and replay the log
/// ring. Called by the boot orchestration with the render target it just
/// installed, so the console does not look up the global surface implicitly.
pub fn attach(g: &mut Gfx) {
    let mut bank = BANK.lock();
    let (w, h) = (g.width(), g.height());
    // Use double-size glyphs on high-resolution panels so 4K/1440p remains
    // readable (240 cols max, 67 rows at 4K).
    let scale = if w > 1920 || h > 1200 { 2 } else { 1 };
    let cw = GLYPH_W * scale;
    let lh = GLYPH_H * scale;
    for c in &mut bank.screens {
        c.scale = scale;
        c.cols = (w / cw).clamp(1, MAX_COLS);
        c.rows = (h / lh).clamp(1, MAX_ROWS);
        c.gfx_ready = true;
        c.dirty_top = usize::MAX;
    }
    let c = bank.current();
    // Replay the log ring into the grid without drawing, then paint once.
    c.replay_ring();
    c.visible = true;
    c.render_full(g);
}

/// User output updates the live grid even while a graphical program owns it.
pub(crate) fn tty(terminal: usize, s: &str) {
    write_stream(terminal, s, true)
}

pub(crate) fn view(action: View) {
    let mut bank = BANK.lock();
    if let View::Select(index) = action {
        if index == bank.active {
            return;
        }
        bank.current().visible = false;
        bank.active = index;
        bank.current().visible = true;
    } else {
        let c = bank.current();
        if !c.history.move_view(action, c.rows) {
            return;
        }
    }
    gfx::with_gfx(|g| bank.current().render_full(g));
}

fn write_stream(terminal: usize, s: &str, user: bool) {
    let mut bank = BANK.lock();
    let c = &mut bank.screens[terminal];
    if !c.gfx_ready || (!user && !c.visible) {
        return;
    }
    // Lift the software pointer off the back buffer before new text lands on
    // top of it, then put it back after the characters were drawn. If the
    // surface is busy (re-entrant call) only the grid is updated; the next
    // full render repaints it.
    if !c.visible || !c.history.live() {
        for b in s.chars() {
            c.output(b, None, user);
        }
        return;
    }
    let drew = gfx::with_gfx(|g| {
        c.erase_pointer(g);
        if c.cursor {
            let (x, y) = (c.cx.min(c.cols - 1), c.cy);
            c.draw_cell(x, y, Some(g));
        }
        for b in s.chars() {
            c.output(b, Some(&mut *g), user);
        }
        if c.visible {
            c.draw_cursor(g);
            c.draw_pointer(g);
            c.present_dirty(g);
        }
    })
    .is_some();
    if !drew {
        for b in s.chars() {
            c.output(b, None, user);
        }
    }
}

/// Move the console's software mouse pointer by a relative delta (framebuffer
/// pixels). The pointer starts at the screen centre on first use and is
/// clamped to the screen. Only drawn while the console is visible.
pub fn pointer_move(dx: i32, dy: i32) {
    let mut bank = BANK.lock();
    let c = bank.current();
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
            c.draw_cursor(g);
            c.draw_pointer(g);
            c.present_dirty(g);
        });
    }
}

/// Place the console's software mouse pointer from an absolute pointer report
/// (e.g. tablet / VMware virtual mouse): `x`/`y` in `0..=x_max`/`0..=y_max`.
pub fn pointer_abs(x: i32, y: i32, x_max: i32, y_max: i32) {
    let mut bank = BANK.lock();
    let c = bank.current();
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
            c.draw_cursor(g);
            c.draw_pointer(g);
            c.present_dirty(g);
        });
    }
}

/// Show the console: rebuild the grid from the log ring and present it.
pub fn show() {
    let mut bank = BANK.lock();
    let c = bank.current();
    c.visible = true;
    if !c.gfx_ready {
        return;
    }
    // Rebuild the screen from the ring so the hidden console keeps no
    // duplicate history.
    c.history = History::EMPTY;
    c.cx = 0;
    c.cy = 0;
    for row in &mut c.cells {
        row.fill('\0');
    }
    c.visible = false;
    c.replay_ring();
    c.visible = true;
    gfx::with_gfx(|g| c.render_full(g));
}

/// Restore the live TTY grid (including user output absent from the log ring).
pub(crate) fn resume_tty() {
    let mut bank = BANK.lock();
    let c = bank.current();
    c.visible = true;
    gfx::with_gfx(|g| c.render_full(g));
}

/// Suspend console drawing without discarding the live grid.
pub fn hide() {
    BANK.lock().current().visible = false;
}

/// `log` sink: mirror one formatted log piece onto the framebuffer console.
pub fn sink(s: &str) {
    write_stream(0, s, false);
}

/// Standalone input diagnostics for recovery and kernel regression boots.
pub(crate) fn diagnostics() -> ! {
    use crate::input::{InputEvent, Key};
    let mut last_buttons = 0;
    let mut sampled = 0;
    crate::task::thread::wait_until_us(crate::task::time::uptime_us() + 10000);
    crate::report!("timer.alive", "{}", crate::task::time::ticks());
    loop {
        crate::drivers::poll();
        #[cfg(feature = "selftest")]
        {
            crate::diag::watch_ps2();
            crate::diag::poll();
        }
        while let Some(ev) = crate::input::pop() {
            match ev {
                InputEvent::Key(k) => {
                    if k.key == Key::F1 && k.pressed {
                        show();
                    }
                    crate::report!(
                        "input.key",
                        "{:?},{},{}",
                        k.key,
                        if k.pressed { "down" } else { "up" },
                        k.source.as_str()
                    );
                }
                InputEvent::Mouse(m) => {
                    if sampled < 3 || last_buttons != m.buttons {
                        crate::report!(
                            "input.mouse",
                            "{},{},{:#x},{}",
                            m.dx,
                            m.dy,
                            m.buttons,
                            m.source.as_str()
                        );
                        last_buttons = m.buttons;
                        sampled += 1;
                    }
                    pointer_move(m.dx as i32, m.dy as i32);
                }
                InputEvent::PointerAbs(a) => pointer_abs(a.x, a.y, a.x_max, a.y_max),
            }
        }
        crate::task::thread::sleep_ms(10);
    }
}

pub(crate) fn geometry() -> (u16, u16) {
    let mut bank = BANK.lock();
    let c = bank.current();
    (c.rows as u16, c.cols as u16)
}
