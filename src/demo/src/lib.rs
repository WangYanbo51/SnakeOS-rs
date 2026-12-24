//! SnakeOS demo program.
//!
//! This crate is deliberately a *program*, not part of the kernel: it only
//! talks to the outside world through the [`Host`] / [`Canvas`] traits. Today
//! the kernel links it in-process and provides a thin adapter
//! (`src/kernel/src/host.rs`); once ring 3 and syscalls exist, the same crate
//! becomes a user-mode binary whose host is a syscall wrapper. Nothing in this
//! file may assume kernel privileges.

#![no_std]

use core::fmt::{self, Write};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
}

impl Key {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Up => "Up",
            Self::Down => "Down",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }
}

#[derive(Clone, Copy)]
pub struct KeyInfo {
    pub key: Key,
    pub pressed: bool,
    pub source: &'static str,
}

#[derive(Clone, Copy)]
pub struct MouseInfo {
    pub dx: i32,
    pub dy: i32,
    pub buttons: u8,
    pub source: &'static str,
}

/// Absolute pointer position in the device's logical range `0..=x_max`,
/// `0..=y_max` (HID absolute pointer, e.g. VMware's virtual USB mouse).
#[derive(Clone, Copy)]
pub struct AbsPointerInfo {
    pub x: i32,
    pub y: i32,
    pub x_max: i32,
    pub y_max: i32,
    pub buttons: u8,
    pub source: &'static str,
}

#[derive(Clone, Copy)]
pub enum Event {
    Key(KeyInfo),
    Mouse(MouseInfo),
    PointerAbs(AbsPointerInfo),
}

/// Fixed-capacity volume label carried in a [`Snapshot`] by value, so the
/// host never has to leak a `&'static str` for a disk-provided label.
#[derive(Clone, Copy)]
pub struct FsLabel {
    bytes: [u8; 11],
    len: u8,
}

impl FsLabel {
    pub const EMPTY: Self = Self {
        bytes: [0; 11],
        len: 0,
    };

    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut out = Self::EMPTY;
        for &b in bytes {
            if (out.len as usize) >= out.bytes.len() {
                break;
            }
            out.bytes[out.len as usize] = if (0x20..0x7F).contains(&b) { b } else { b'?' };
            out.len += 1;
        }
        out
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }
}

impl fmt::Display for FsLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Boot handoff facts.
pub struct BootInfo {
    pub subtitle: &'static str,
    pub kernel_base: u64,
    pub kernel_entry: u64,
    pub abi_version: u32,
}

/// Video mode and framebuffer address.
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: &'static str,
    pub fb: u64,
}

/// Physical memory and back-buffer allocation facts.
pub struct MemInfo {
    pub descriptors: usize,
    pub conventional_bytes: u64,
    pub back_buffer_kib: u64,
    pub back_buffer_addr: u64,
}

/// Kernel heap statistics.
pub struct HeapInfo {
    pub used_kib: u64,
    pub total_kib: u64,
    pub allocs: usize,
    pub segments: usize,
}

/// Scheduler statistics.
pub struct ThreadInfo {
    pub live: usize,
    pub spawned: u64,
    pub exited: u64,
    pub switches: u64,
    pub stack_kib: u64,
}

/// Synchronization primitive statistics.
pub struct SyncInfo {
    pub spin_locks: u64,
    pub mutex_locks: u64,
    pub sem_acquires: u64,
    pub comp_waits: u64,
}

/// Platform / device model facts.
pub struct PlatformInfo {
    pub acpi_rsdp: u64,
    pub irq_desc: &'static str,
    pub dev_total: usize,
    pub dev_mmio: usize,
    pub dev_io: usize,
    pub dev_bound: usize,
    pub vectors_in_use: u32,
    pub dma_buffers: usize,
    pub ticks: u64,
}

/// Block device and mounted filesystem facts.
pub struct StorageInfo {
    pub blk_devices: usize,
    pub blk_name: &'static str,
    pub blk_blocks: u64,
    pub blk_block_size: usize,
    pub fs_mounted: bool,
    pub fs_device: &'static str,
    pub fs_label: FsLabel,
    pub fs_cluster_bytes: u32,
    pub fs_clusters: u32,
    /// Free clusters when the mounted backend tracks them (`None` otherwise).
    pub fs_free_clusters: Option<u32>,
}

/// Read-only facts the host provides each frame (kernel stats today, a
/// syscall-provided diagnostics snapshot later), grouped by subsystem.
pub struct Snapshot {
    pub boot: BootInfo,
    pub video: VideoInfo,
    pub mem: MemInfo,
    pub heap: HeapInfo,
    pub threads: ThreadInfo,
    pub sync: SyncInfo,
    pub platform: PlatformInfo,
    pub storage: StorageInfo,
}

/// Drawing surface. Mirrors the kernel's `Gfx` primitive set; a future user
/// host implements it over a framebuffer syscall.
pub trait Canvas {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn clear(&mut self, rgb: u32);
    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32);
    fn frame_rect(&mut self, x: i32, y: i32, w: i32, h: i32, t: i32, rgb: u32);
    fn draw_text(&mut self, x: usize, y: usize, scale: usize, rgb: u32, text: &str);
    fn present(&mut self);
}

/// Persisted session facts handed to the demo at startup.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Session {
    /// Best score persisted by the host (0 when none).
    pub high_score: u32,
    /// Effective boot counter for this boot (0 when the host keeps none).
    pub boot_count: u32,
}

/// Application-owned persistence files (paths and text format live here so
/// the kernel host only provides raw byte-block file I/O).
const HISCORE_PATH: &str = "/SNAKE.HI";
const BOOTLOG_PATH: &str = "/SNAKE.LOG";

/// Parse the first run of ASCII digits in `bytes` (None when none).
fn parse_first_u32(bytes: &[u8]) -> Option<u32> {
    let mut i = 0;
    while i < bytes.len() && !bytes[i].is_ascii_digit() {
        i += 1;
    }
    let start = i;
    let mut value: u32 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add((bytes[i] - b'0') as u32);
        i += 1;
    }
    if i == start {
        None
    } else {
        Some(value)
    }
}

/// Format `value` as decimal text plus newline into `buf`, returning length.
fn format_counter(value: u32, buf: &mut [u8; 16]) -> usize {
    let mut digits = [0u8; 10];
    let mut d = 0usize;
    let mut v = value;
    loop {
        digits[d] = b'0' + (v % 10) as u8;
        d += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    let mut n = 0usize;
    for i in (0..d).rev() {
        buf[n] = digits[i];
        n += 1;
    }
    buf[n] = b'\n';
    n + 1
}

/// Persistence hooks, split from the core [`Host`] trait so a minimal host
/// only has to implement the drawing/event surface. The kernel host only
/// offers raw byte-block file I/O; the demo owns its file names, text format
/// and session bookkeeping. Hosts may override the report hooks to log what
/// happened.
pub trait StorageHost {
    /// Read up to `buf.len()` bytes of `path`; returns bytes read, or `None`
    /// when storage is unavailable or the file is missing.
    fn read_file(&mut self, _path: &str, _buf: &mut [u8]) -> Option<usize> {
        None
    }
    /// Replace `path` with `data`; returns `true` when the bytes were stored.
    fn write_file(&mut self, _path: &str, _data: &[u8]) -> bool {
        false
    }
    /// Whether the storage backend accepts writes right now.
    fn storage_writable(&self) -> bool {
        false
    }
    /// Report hook called once after session loading/boot bookkeeping.
    fn on_session(&mut self, _session: Session, _boot_log_saved: bool) {}
    /// Report hook called after a high-score write attempt.
    fn on_high_score(&mut self, _best: u32, _saved: Option<u32>) {}

    /// Load persisted session state and perform the boot-counter bookkeeping
    /// using the demo's own file names and text format.
    fn session(&mut self) -> Session {
        let mut buf = [0u8; 32];
        let loaded = match self.read_file(HISCORE_PATH, &mut buf) {
            Some(n) => parse_first_u32(&buf[..n]).unwrap_or(0),
            None => 0,
        };
        let loaded_boots = match self.read_file(BOOTLOG_PATH, &mut buf) {
            Some(n) => parse_first_u32(&buf[..n]).unwrap_or(0),
            None => 0,
        };
        let writable = self.storage_writable();
        let boots = if writable {
            loaded_boots.saturating_add(1)
        } else {
            loaded_boots
        };
        let saved = if writable {
            let mut out = [0u8; 16];
            let n = format_counter(boots, &mut out);
            self.write_file(BOOTLOG_PATH, &out[..n])
        } else {
            false
        };
        let session = Session {
            high_score: loaded,
            boot_count: boots,
        };
        self.on_session(session, saved);
        session
    }

    /// Persist a new high score. Returns `true` when the bytes were stored;
    /// read-only or filesystem-less hosts return `false` and keep the score
    /// in memory only.
    fn save_high_score(&mut self, score: u32) -> bool {
        if !self.storage_writable() {
            return false;
        }
        let mut out = [0u8; 16];
        let n = format_counter(score, &mut out);
        let saved = self.write_file(HISCORE_PATH, &out[..n]);
        self.on_high_score(score, if saved { Some(score) } else { None });
        saved
    }
}

/// Services the program needs from its environment.
pub trait Host: StorageHost {
    fn canvas(&mut self) -> &mut dyn Canvas;
    fn snapshot(&mut self) -> Snapshot;
    fn pop_event(&mut self) -> Option<Event>;
    /// Sleep until the fixed 60 Hz frame `frame` (1-based) deadline, measured
    /// from the start of `run()`.
    fn wait_frame(&mut self, frame: u64);
    fn on_key(&mut self, ev: KeyInfo, box_x: i32, box_y: i32);
    fn on_mouse(&mut self, ev: MouseInfo);
    fn on_pointer_abs(&mut self, ev: AbsPointerInfo);
    fn on_timer_alive(&mut self, ticks: u64);
}

// Palette (0x00RRGGBB)
const BG: u32 = 0x0A0F1E;
const PANEL: u32 = 0x121A2E;
const FIELD: u32 = 0x0C1526;
const BORDER: u32 = 0x263452;
const ACCENT: u32 = 0x39C6FF;
const CORAL: u32 = 0xFF7A59;
const TEXT: u32 = 0xE6EDF7;
const MUTED: u32 = 0x8194B3;
const GOOD: u32 = 0x5EE6A8;

struct Layout {
    w: i32,
    h: i32,
    panel_x: i32,
    panel_y: i32,
    panel_w: i32,
    panel_h: i32,
    pf_x: i32,
    pf_y: i32,
    pf_w: i32,
    pf_h: i32,
    footer_h: i32,
    box_size: i32,
}

impl Layout {
    fn new(w: i32, h: i32) -> Self {
        let top_h = 42;
        let panel_x = 20;
        let panel_y = top_h + 12;
        let panel_h = 280;
        let footer_h = 34;
        let pf_x = 20;
        let pf_y = panel_y + panel_h + 12;
        let pf_w = w - 40;
        let pf_h = (h - footer_h - pf_y).max(64);
        let inner_w = pf_w - 4;
        let inner_h = pf_h - 4;
        let box_size = 96.min(inner_w).min(inner_h).max(16);
        Self {
            w,
            h,
            panel_x,
            panel_y,
            panel_w: w - 40,
            panel_h,
            pf_x,
            pf_y,
            pf_w,
            pf_h,
            footer_h,
            box_size,
        }
    }
}

/// Fixed-size stack formatter so the program needs no allocation.
struct Line {
    buf: [u8; 256],
    len: usize,
}

impl Line {
    fn new() -> Self {
        Self {
            buf: [0; 256],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

impl fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

macro_rules! text {
    ($canvas:expr, $x:expr, $y:expr, $scale:expr, $rgb:expr, $($arg:tt)*) => {{
        let mut line = Line::new();
        let _ = write!(line, $($arg)*);
        $canvas.draw_text($x, $y, $scale, $rgb, line.as_str());
    }};
}

/// Pointer drawn over the whole scene. Relative devices move the cursor by
/// deltas; absolute devices (HID pointer/tablet) map their logical range onto
/// the screen. Either way the position is clamped to the screen; `buttons`
/// is the last mouse button bitmask.
struct Cursor {
    x: i32,
    y: i32,
    buttons: u8,
}

/// Windows-style arrow pointer, 17x23 pixels: one string per pixel row with
/// `#` for the 1px black outline, `o` for the white fill and ` ` for
/// transparent pixels. The silhouette is the modern Windows arrow: vertical
/// left edge, lower-left barb, horizontal notch, short slanted stem with a
/// slanted tail (the old Windows 95 style had a noticeably longer tail).
const CURSOR_ART: [&str; 23] = [
    "#",
    "##",
    "###",
    "#o##",
    "#oo##",
    "#ooo##",
    "#ooooo#",
    "#oooooo#",
    "#ooooooo#",
    "#oooooooo#",
    "#ooooooooo#",
    "#oooooooooo##",
    "#ooooooooooo##",
    "#oooooooooooo##",
    "#ooooooooooooo##",
    "#oooooooo########",
    "#ooo##ooo##",
    "#oo#  #ooo#",
    "#o#   ##ooo#",
    "##     #ooo#",
    "#       #ooo#",
    "        #ooo#",
    "         ###",
];
const CURSOR_W: i32 = 17;
const CURSOR_H: i32 = CURSOR_ART.len() as i32;

/// Run the interactive demo forever.
pub fn run(host: &mut dyn Host) -> ! {
    let (w, h) = {
        let c = host.canvas();
        (c.width() as i32, c.height() as i32)
    };
    let l = Layout::new(w, h);
    let inner_w = l.pf_w - 4;
    let inner_h = l.pf_h - 4;

    // Load the persisted session state from the host. A host without file
    // services returns zeros; a read-only host still reports its persisted
    // high score but declines writes, so the session score stays in memory.
    let session = host.session();
    let loaded_best = session.high_score;
    let mut best = loaded_best;
    let mut score: u32 = 0;
    let _boot_count = session.boot_count;

    let mut bx = (inner_w - l.box_size) / 2;
    let mut by = (inner_h - l.box_size) / 2;
    let mut vx = 3i32;
    let mut vy = 2i32;
    let mut frames: u64 = 0;
    let mut ticks_logged = false;
    let mut cursor = Cursor {
        x: w / 2,
        y: h / 2,
        buttons: 0,
    };
    let mut last_source: &'static str = "-";
    // VMware's virtual USB mouse exposes two interfaces: an absolute pointer
    // that carries the position and a relative mouse that carries the button
    // state (button-only reports with dx = dy = 0). Once relative mouse
    // events are seen, they own the button mask; otherwise an absolute-only
    // device's own buttons are used.
    let mut relative_seen = false;

    loop {
        while let Some(ev) = host.pop_event() {
            match ev {
                Event::Key(k) => {
                    if k.pressed {
                        let step = 28;
                        match k.key {
                            Key::Left => bx = (bx - step).max(0),
                            Key::Right => bx = (bx + step).min(inner_w - l.box_size),
                            Key::Up => by = (by - step).max(0),
                            Key::Down => by = (by + step).min(inner_h - l.box_size),
                        }
                        // Every key press is one point; a new record is
                        // handed to the host to persist when it allows writes
                        // (read-only hosts keep it in memory only).
                        score = score.saturating_add(1);
                        if score > best {
                            best = score;
                            // Host reports persistence itself; a read-only
                            // host returns false and keeps the score in memory.
                            host.save_high_score(best);
                        }
                    }
                    last_source = k.source;
                    host.on_key(k, bx, by);
                }
                Event::Mouse(m) => {
                    cursor.x = (cursor.x + m.dx).clamp(0, (w - CURSOR_W).max(0));
                    cursor.y = (cursor.y + m.dy).clamp(0, (h - CURSOR_H).max(0));
                    cursor.buttons = m.buttons;
                    relative_seen = true;
                    last_source = m.source;
                    host.on_mouse(m);
                }
                Event::PointerAbs(a) => {
                    let xmax = a.x_max.max(1);
                    let ymax = a.y_max.max(1);
                    let sw = (w - CURSOR_W).max(0);
                    let sh = (h - CURSOR_H).max(0);
                    cursor.x = ((a.x.clamp(0, xmax) as i64 * sw as i64) / xmax as i64) as i32;
                    cursor.y = ((a.y.clamp(0, ymax) as i64 * sh as i64) / ymax as i64) as i32;
                    if !relative_seen {
                        cursor.buttons = a.buttons;
                    }
                    last_source = a.source;
                    host.on_pointer_abs(a);
                }
            }
        }

        // Autonomous bounce inside the play field (one step per frame).
        bx += vx;
        by += vy;
        if bx <= 0 {
            bx = 0;
            vx = vx.abs();
        } else if bx >= inner_w - l.box_size {
            bx = inner_w - l.box_size;
            vx = -vx.abs();
        }
        if by <= 0 {
            by = 0;
            vy = vy.abs();
        } else if by >= inner_h - l.box_size {
            by = inner_h - l.box_size;
            vy = -vy.abs();
        }

        let snap = host.snapshot();
        {
            let canvas = host.canvas();
            draw_scene(canvas, &snap, &l, frames, bx, by, &cursor, last_source);
            canvas.present();
        }

        frames = frames.wrapping_add(1);
        if !ticks_logged && snap.platform.ticks >= 60 {
            host.on_timer_alive(snap.platform.ticks);
            ticks_logged = true;
        }
        host.wait_frame(frames);
    }
}

// Scene drawing takes the full render state as explicit parameters; keeping
// them flat matches the other demo helpers.
#[allow(clippy::too_many_arguments)]
fn draw_scene(
    canvas: &mut dyn Canvas,
    s: &Snapshot,
    l: &Layout,
    frames: u64,
    bx: i32,
    by: i32,
    cursor: &Cursor,
    last_source: &str,
) {
    canvas.clear(BG);
    draw_top_bar(canvas, s, l);
    draw_info_panel(canvas, s, l);
    draw_play_field(canvas, l, bx, by);
    draw_footer(canvas, l, frames, bx, by, cursor, last_source);
    draw_cursor(canvas, cursor);
}

/// Top bar: product title, boot subtitle and palette swatches.
fn draw_top_bar(canvas: &mut dyn Canvas, s: &Snapshot, l: &Layout) {
    let w = l.w;
    // ---- top bar ----------------------------------------------------------
    canvas.fill_rect(0, 0, w, 40, PANEL);
    canvas.fill_rect(0, 40, w, 2, ACCENT);
    canvas.draw_text(20, 6, 2, TEXT, "SnakeOS-rs");
    canvas.draw_text(20 + 10 * 16 + 14, 15, 1, MUTED, s.boot.subtitle);

    let swatches: [u32; 8] = [
        0xFF3B30, 0x34C759, 0x0A84FF, 0x00E5FF, 0xFF2D95, 0xFFD60A, 0xFFFFFF, 0x7A869A,
    ];
    let sw_total = swatches.len() as i32 * 18 - 6;
    let sw_x0 = w - 20 - sw_total;
    canvas.draw_text((sw_x0 - 70).max(0) as usize, 15, 1, MUTED, "pixel");
    for (i, color) in swatches.iter().enumerate() {
        canvas.fill_rect(sw_x0 + i as i32 * 18, 14, 12, 12, *color);
    }
}

/// Boot-handoff and subsystem statistics panel.
fn draw_info_panel(canvas: &mut dyn Canvas, s: &Snapshot, l: &Layout) {
    // ---- info panel -------------------------------------------------------
    let px = l.panel_x;
    let py = l.panel_y;
    canvas.fill_rect(px, py, l.panel_w, l.panel_h, PANEL);
    canvas.frame_rect(px, py, l.panel_w, l.panel_h, 1, BORDER);
    canvas.fill_rect(px, py, 4, l.panel_h, CORAL);

    let label_x = (px + 20) as usize;
    let value_x = (px + 20 + 88) as usize;
    let mut y = py + 12;
    canvas.draw_text(label_x, y as usize, 1, ACCENT, "BOOT HANDOFF");
    let tag_x = px + l.panel_w - 20 - 10 * 8;
    canvas.draw_text(tag_x as usize, y as usize, 1, GOOD, "ABI OK");

    y += 24;
    let row_step = 19;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "kernel");
    text!(
        canvas,
        value_x,
        y as usize,
        1,
        TEXT,
        "base {:#010x}   entry {:#010x}   abi v{}",
        s.boot.kernel_base,
        s.boot.kernel_entry,
        s.boot.abi_version
    );
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "video");
    text!(
        canvas,
        value_x,
        y as usize,
        1,
        TEXT,
        "{}x{}   stride {}   {}   fb {:#010x}",
        s.video.width,
        s.video.height,
        s.video.stride,
        s.video.format,
        s.video.fb
    );
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "memory");
    text!(
        canvas,
        value_x,
        y as usize,
        1,
        TEXT,
        "{} descriptors   {} MiB conventional",
        s.mem.descriptors,
        s.mem.conventional_bytes >> 20
    );
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "backbuf");
    text!(
        canvas,
        value_x,
        y as usize,
        1,
        TEXT,
        "{} KiB at {:#010x} (from memory map)",
        s.mem.back_buffer_kib,
        s.mem.back_buffer_addr
    );
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "heap");
    text!(
        canvas,
        value_x,
        y as usize,
        1,
        TEXT,
        "{} KiB used / {} KiB reserved, {} live alloc(s), {} segment(s)",
        s.heap.used_kib,
        s.heap.total_kib,
        s.heap.allocs,
        s.heap.segments
    );
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "threads");
    text!(
        canvas,
        value_x,
        y as usize,
        1,
        TEXT,
        "{} live ({} spawned, {} exited)   {} switches   {} KiB stacks",
        s.threads.live,
        s.threads.spawned,
        s.threads.exited,
        s.threads.switches,
        s.threads.stack_kib
    );
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "sync");
    text!(
        canvas,
        value_x,
        y as usize,
        1,
        TEXT,
        "{} spin locks, {} mutex locks, {} sem acquires, {} completion waits",
        s.sync.spin_locks,
        s.sync.mutex_locks,
        s.sync.sem_acquires,
        s.sync.comp_waits
    );
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "acpi");
    if s.platform.acpi_rsdp != 0 {
        text!(
            canvas,
            value_x,
            y as usize,
            1,
            TEXT,
            "rsdp {:#012x}",
            s.platform.acpi_rsdp
        );
    } else {
        canvas.draw_text(value_x, y as usize, 1, TEXT, "not published by firmware");
    }
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "irq");
    canvas.draw_text(value_x, y as usize, 1, TEXT, s.platform.irq_desc);
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "pci");
    text!(
        canvas,
        value_x,
        y as usize,
        1,
        TEXT,
        "{} device(s)   {} MMIO / {} IO region(s)   {} bound   {} irq vectors   {} dma buf(s)",
        s.platform.dev_total,
        s.platform.dev_mmio,
        s.platform.dev_io,
        s.platform.dev_bound,
        s.platform.vectors_in_use,
        s.platform.dma_buffers
    );
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "blk");
    if s.storage.blk_devices > 0 {
        text!(
            canvas,
            value_x,
            y as usize,
            1,
            TEXT,
            "{} device(s)   {}   {} blocks x {} B",
            s.storage.blk_devices,
            s.storage.blk_name,
            s.storage.blk_blocks,
            s.storage.blk_block_size
        );
    } else {
        canvas.draw_text(value_x, y as usize, 1, TEXT, "no block device");
    }
    y += row_step;

    canvas.draw_text(label_x, y as usize, 1, MUTED, "fs");
    if s.storage.fs_mounted {
        match s.storage.fs_free_clusters {
            Some(free) => text!(
                canvas,
                value_x,
                y as usize,
                1,
                TEXT,
                "FAT32 \"{}\" on {}   {} clusters x {} B   {} free",
                s.storage.fs_label,
                s.storage.fs_device,
                s.storage.fs_clusters,
                s.storage.fs_cluster_bytes,
                free
            ),
            None => text!(
                canvas,
                value_x,
                y as usize,
                1,
                TEXT,
                "FAT32 \"{}\" on {}   {} clusters x {} B   free unknown",
                s.storage.fs_label,
                s.storage.fs_device,
                s.storage.fs_clusters,
                s.storage.fs_cluster_bytes
            ),
        }
    } else {
        canvas.draw_text(value_x, y as usize, 1, TEXT, "not mounted");
    }
}

/// Play field frame, corner brackets and the box sprite.
fn draw_play_field(canvas: &mut dyn Canvas, l: &Layout, bx: i32, by: i32) {
    // ---- play field -------------------------------------------------------
    canvas.fill_rect(l.pf_x, l.pf_y, l.pf_w, l.pf_h, FIELD);
    canvas.frame_rect(l.pf_x, l.pf_y, l.pf_w, l.pf_h, 1, BORDER);

    let cb = 14;
    let c = ACCENT;
    for &(cx, cy, sx, sy) in &[
        (l.pf_x + 1, l.pf_y + 1, 1, 1),
        (l.pf_x + l.pf_w - 2, l.pf_y + 1, -1, 1),
        (l.pf_x + 1, l.pf_y + l.pf_h - 2, 1, -1),
        (l.pf_x + l.pf_w - 2, l.pf_y + l.pf_h - 2, -1, -1),
    ] {
        canvas.fill_rect(cx, cy, cb * sx, 2 * sy, c);
        canvas.fill_rect(cx, cy, 2 * sx, cb * sy, c);
    }

    let ax = l.pf_x + 2 + bx;
    let ay = l.pf_y + 2 + by;
    let b = l.box_size;
    canvas.fill_rect(ax + 4, ay + 4, b, b, 0x050912);
    canvas.fill_rect(ax, ay, b, b, CORAL);
    canvas.fill_rect(ax + 5, ay + 5, b - 10, b - 10, FIELD);
    let core = (b / 3).max(8);
    canvas.fill_rect(ax + (b - core) / 2, ay + (b - core) / 2, core, core, ACCENT);
}

/// Footer status line (controls, pointer, frame/box counters).
fn draw_footer(
    canvas: &mut dyn Canvas,
    l: &Layout,
    frames: u64,
    bx: i32,
    by: i32,
    cursor: &Cursor,
    last_source: &str,
) {
    let w = l.w;
    let h = l.h;
    // ---- footer -----------------------------------------------------------
    let fy = h - l.footer_h;
    canvas.fill_rect(0, fy, w, l.footer_h, PANEL);
    canvas.fill_rect(0, fy, w, 1, BORDER);
    canvas.draw_text(20, (fy + 9) as usize, 1, MUTED, "ARROWS / WASD  move");
    text!(
        canvas,
        200,
        (fy + 9) as usize,
        1,
        MUTED,
        "mouse {:>4},{:>4}   src {}",
        cursor.x,
        cursor.y,
        last_source
    );
    text!(
        canvas,
        (w - 20 - 25 * 8).max(20) as usize,
        (fy + 9) as usize,
        1,
        MUTED,
        "frame {:05}   box {:>3},{:>3}",
        frames,
        bx,
        by
    );
}

/// Draw the pointer the way Windows does: a white arrow with a 1px black
/// outline and a soft drop shadow, so it stays readable over both the dark
/// play field and the light text. While the left button is held the fill
/// turns accent blue so button state is visible.
fn draw_cursor(canvas: &mut dyn Canvas, c: &Cursor) {
    const SHADOW: u32 = 0x050912;
    const OUTLINE: u32 = 0x000000;
    const FILL: u32 = 0xFFFFFF;
    let fill = if c.buttons & 0x01 != 0 { ACCENT } else { FILL };
    // Shadow first, offset by (1, 1), then the outlined arrow on top.
    draw_cursor_mask(canvas, c.x + 1, c.y + 1, SHADOW, SHADOW);
    draw_cursor_mask(canvas, c.x, c.y, OUTLINE, fill);
}

/// Blit `CURSOR_ART` at `(x, y)`, merging horizontal runs of the same kind
/// into one `fill_rect` call per run.
fn draw_cursor_mask(canvas: &mut dyn Canvas, x: i32, y: i32, outline: u32, fill: u32) {
    for (row, line) in CURSOR_ART.iter().enumerate() {
        let bytes = line.as_bytes();
        let mut col = 0usize;
        while col < bytes.len() {
            let ch = bytes[col];
            if ch == b' ' {
                col += 1;
                continue;
            }
            let start = col;
            while col < bytes.len() && bytes[col] == ch {
                col += 1;
            }
            let rgb = if ch == b'#' { outline } else { fill };
            canvas.fill_rect(
                x + start as i32,
                y + row as i32,
                (col - start) as i32,
                1,
                rgb,
            );
        }
    }
}
