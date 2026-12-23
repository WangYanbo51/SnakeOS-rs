//! In-process adapter between the `snake-demo` program and the kernel.
//!
//! `snake-demo` is an ordinary program that only knows about its `Host` and
//! `Canvas` traits. This file is the *temporary* kernel-side host: it forwards
//! drawing to `gfx`, drains the kernel input ring, reads kernel statistics for
//! the status screen and implements frame pacing with `thread::wait_until_us`.
//! When user mode lands (stage 7), this adapter is replaced by a syscall
//! wrapper and the same `snake-demo` crate runs as a ring-3 binary.

use boot_abi::{BootConfig, PixelFormat};

use snake_demo::{
    AbsPointerInfo, BootInfo, Canvas, Event, HeapInfo, Host, KeyInfo, MemInfo, MouseInfo,
    PlatformInfo, Session, Snapshot, StorageHost, StorageInfo, SyncInfo, ThreadInfo, VideoInfo,
};

use crate::arch::interrupts;
use crate::drivers::device;
use crate::fs::{block, runtime};
use crate::input;
use crate::mm::{dma, heap};
use crate::task::{sync, thread, time};
use crate::ui::console;
use crate::ui::gfx;

/// Facts gathered at boot that the status screen displays.
pub struct Info {
    pub descriptors: usize,
    pub conventional_bytes: u64,
    pub back_buffer_kib: u64,
    pub back_buffer_addr: u64,
}

/// Canvas proxy forwarding to the single installed `Gfx` surface through
/// `ui::gfx::with_gfx`. It holds no pointer, so the demo host and the console
/// never alias one `&mut Gfx`.
struct GfxProxy;

impl Canvas for GfxProxy {
    fn width(&self) -> usize {
        gfx::with_gfx(|g| g.width()).unwrap_or(0)
    }

    fn height(&self) -> usize {
        gfx::with_gfx(|g| g.height()).unwrap_or(0)
    }

    fn clear(&mut self, rgb: u32) {
        gfx::with_gfx(|g| g.clear(rgb));
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        gfx::with_gfx(|g| g.fill_rect(x, y, w, h, rgb));
    }

    fn frame_rect(&mut self, x: i32, y: i32, w: i32, h: i32, t: i32, rgb: u32) {
        gfx::with_gfx(|g| g.frame_rect(x, y, w, h, t, rgb));
    }

    fn draw_text(&mut self, x: usize, y: usize, scale: usize, rgb: u32, text: &str) {
        gfx::with_gfx(|g| g.draw_text(x, y, scale, rgb, text));
    }

    fn present(&mut self) {
        gfx::with_gfx(|g| g.present());
    }
}

/// Canvas that discards every draw call while the boot console is shown; the
/// demo keeps running (and pacing) underneath but does not overwrite the log.
struct NullCanvas {
    w: usize,
    h: usize,
}

impl Canvas for NullCanvas {
    fn width(&self) -> usize {
        self.w
    }
    fn height(&self) -> usize {
        self.h
    }
    fn clear(&mut self, _rgb: u32) {}
    fn fill_rect(&mut self, _x: i32, _y: i32, _w: i32, _h: i32, _rgb: u32) {}
    fn frame_rect(&mut self, _x: i32, _y: i32, _w: i32, _h: i32, _t: i32, _rgb: u32) {}
    fn draw_text(&mut self, _x: usize, _y: usize, _scale: usize, _rgb: u32, _text: &str) {}
    fn present(&mut self) {}
}

pub struct KernelHost<'a> {
    /// Forwarding canvas over the installed `Gfx` surface.
    gfx: GfxProxy,
    cfg: &'a BootConfig,
    info: &'a Info,
    /// True while the boot log console is shown on top of the demo (F1).
    console_on: bool,
    /// Discard canvas handed to `snake-demo` while the console is visible.
    null: NullCanvas,
    /// Uptime when the demo started. Frame deadlines are anchored here so
    /// boot/self-test time never turns into catch-up frames (the box would
    /// otherwise jump forward for one frame per elapsed boot millisecond).
    frame_origin_us: u64,
    /// Absolute pointer events seen so far (for rate-limited logging).
    abs_events: u32,
    /// Last absolute pointer button mask (log every change).
    abs_buttons: u8,
    /// Relative mouse events seen so far (for rate-limited logging).
    mouse_events: u32,
    /// Last relative mouse button mask (log every change).
    mouse_buttons: u8,
    /// Uptime of the last relative mouse log line (periodic sample gate).
    last_mouse_log_us: u64,
    /// High score loaded from disk at session start (reported alongside the
    /// best/saved values on new records).
    loaded_high_score: u32,
}

impl<'a> KernelHost<'a> {
    pub fn new(cfg: &'a BootConfig, info: &'a Info) -> Self {
        let (w, h) = gfx::with_gfx(|g| (g.width(), g.height())).unwrap_or((0, 0));
        let null = NullCanvas { w, h };
        Self {
            gfx: GfxProxy,
            cfg,
            info,
            console_on: false,
            null,
            frame_origin_us: time::uptime_us(),
            abs_events: 0,
            abs_buttons: 0,
            mouse_events: 0,
            mouse_buttons: 0,
            last_mouse_log_us: 0,
            loaded_high_score: 0,
        }
    }
}

impl KernelHost<'_> {
    fn toggle_console(&mut self) {
        self.console_on = !self.console_on;
        if self.console_on {
            console::show();
        } else {
            console::hide();
        }
    }
}

impl Host for KernelHost<'_> {
    fn canvas(&mut self) -> &mut dyn Canvas {
        if self.console_on {
            &mut self.null
        } else {
            &mut self.gfx
        }
    }

    fn snapshot(&mut self) -> Snapshot {
        let video = &self.cfg.video;
        let fmt = PixelFormat::from_u32(video.format).map_or("?", |f| f.name());
        let hs = heap::stats();
        let ts = thread::stats();
        let ss = sync::stats();
        let ds = device::stats();
        let irq_desc = match interrupts::backend() {
            interrupts::Backend::Apic => "APIC: LAPIC timer + IOAPIC GSI1 (PIC/PIT unused)",
            interrupts::Backend::Pic => "PIC 8259 + PIT 1000 Hz (compatibility backend)",
        };
        let blk_devices = block::count();
        let (mut blk_name, mut blk_blocks, mut blk_block_size) = ("-", 0u64, 0usize);
        if blk_devices > 0 {
            if let Some(id) = block::id_at(0) {
                if let Some((name, block_size, num_blocks)) = block::info(id) {
                    blk_name = name;
                    blk_blocks = num_blocks;
                    blk_block_size = block_size;
                }
            }
        }
        let (fs_mounted, fs_device, fs_label, fs_cluster_bytes, fs_clusters, fs_free_clusters) =
            match runtime::info() {
                Some(i) => (
                    true,
                    i.device,
                    snake_demo::FsLabel::from_bytes(i.label.as_str().as_bytes()),
                    i.cluster_bytes,
                    i.clusters,
                    i.free_clusters,
                ),
                None => (false, "-", snake_demo::FsLabel::EMPTY, 0, 0, 0),
            };
        Snapshot {
            boot: BootInfo {
                subtitle: match self.cfg.boot_source {
                    boot_abi::BOOT_SOURCE_BIOS => "BIOS boot / Rust kernel",
                    _ => "UEFI boot / Rust kernel",
                },
                kernel_base: self.cfg.kernel_base,
                kernel_entry: self.cfg.kernel_entry,
                abi_version: self.cfg.version,
            },
            video: VideoInfo {
                width: video.width,
                height: video.height,
                stride: video.stride,
                format: fmt,
                fb: video.framebuffer,
            },
            mem: MemInfo {
                descriptors: self.info.descriptors,
                conventional_bytes: self.info.conventional_bytes,
                back_buffer_kib: self.info.back_buffer_kib,
                back_buffer_addr: self.info.back_buffer_addr,
            },
            heap: HeapInfo {
                used_kib: (hs.used_bytes >> 10) as u64,
                total_kib: (hs.total_bytes >> 10) as u64,
                allocs: hs.alloc_count,
                segments: hs.segments,
            },
            threads: ThreadInfo {
                live: ts.live,
                spawned: ts.spawned,
                exited: ts.exited,
                switches: ts.switches,
                stack_kib: (ts.stack_bytes_live >> 10) as u64,
            },
            sync: SyncInfo {
                spin_locks: ss.spin_locks,
                mutex_locks: ss.mutex_locks,
                sem_acquires: ss.sem_acquires,
                comp_waits: ss.comp_waits,
            },
            platform: PlatformInfo {
                acpi_rsdp: self.cfg.acpi_rsdp,
                irq_desc,
                dev_total: ds.total,
                dev_mmio: ds.mmio_regions,
                dev_io: ds.io_regions,
                dev_bound: ds.bound,
                vectors_in_use: ds.vectors_in_use,
                dma_buffers: dma::live_buffers(),
                ticks: time::ticks(),
            },
            storage: StorageInfo {
                blk_devices,
                blk_name,
                blk_blocks,
                blk_block_size,
                fs_mounted,
                fs_device,
                fs_label,
                fs_cluster_bytes,
                fs_clusters,
                fs_free_clusters,
            },
        }
    }

    fn pop_event(&mut self) -> Option<Event> {
        // The unified ring is fed by the PS/2 IRQ and by `drivers::poll()`
        // (xHCI HID reports decoded in thread context). When the ring is
        // empty, give the USB backend one chance to drain its event ring
        // before reporting "no event" to the program. F1 toggles the boot
        // console; while it is shown every other event is swallowed so the
        // hidden demo does not move.
        let ev = loop {
            let ev = match input::pop() {
                Some(ev) => ev,
                None => {
                    // PS/2 polling fallback (works even if IRQ1 is not
                    // delivered) plus one xHCI event-ring drain.
                    input::poll_ps2();
                    crate::drivers::poll();
                    #[cfg(feature = "selftest")]
                    crate::diag::poll();
                    input::pop()?
                }
            };
            if let input::InputEvent::Key(k) = ev {
                if k.pressed
                    && (k.key == input::Key::F1 || (self.console_on && k.key == input::Key::Enter))
                {
                    self.toggle_console();
                    continue;
                }
            }
            if self.console_on {
                continue;
            }
            break ev;
        };
        Some(match ev {
            input::InputEvent::Key(k) => Event::Key(KeyInfo {
                key: match k.key {
                    // Arrows and the classic WASD aliases both drive the demo.
                    input::Key::Up | input::Key::W => snake_demo::Key::Up,
                    input::Key::Down | input::Key::S => snake_demo::Key::Down,
                    input::Key::Left | input::Key::A => snake_demo::Key::Left,
                    input::Key::Right | input::Key::D => snake_demo::Key::Right,
                    // Enter/F1 are consumed above; all other keys are not
                    // part of the demo's input model yet.
                    _ => return None,
                },
                pressed: k.pressed,
                source: k.source.as_str(),
            }),
            input::InputEvent::Mouse(m) => Event::Mouse(MouseInfo {
                dx: m.dx as i32,
                dy: m.dy as i32,
                buttons: m.buttons,
                source: m.source.as_str(),
            }),
            input::InputEvent::PointerAbs(a) => Event::PointerAbs(AbsPointerInfo {
                x: a.x,
                y: a.y,
                x_max: a.x_max,
                y_max: a.y_max,
                buttons: a.buttons,
                source: a.source.as_str(),
            }),
        })
    }

    fn wait_frame(&mut self, frame: u64) {
        let deadline = self
            .frame_origin_us
            .saturating_add(time::frame_deadline_us(frame));
        thread::wait_until_us(deadline);
    }

    fn on_key(&mut self, ev: KeyInfo, box_x: i32, box_y: i32) {
        crate::kprintln!(
            "[kernel] key event: {:?} -> box {},{} ({}, {})",
            ev.key,
            box_x,
            box_y,
            if ev.pressed { "down" } else { "up" },
            ev.source
        );
        crate::report!(
            "input.key",
            "{},{},{}",
            ev.key.name(),
            if ev.pressed { "down" } else { "up" },
            ev.source
        );
    }

    fn on_mouse(&mut self, ev: MouseInfo) {
        // High-rate relative mice (report-ID gaming mice run at up to 1000 Hz)
        // deliver many events per frame. Logging each one over the 38400-baud
        // COM1 line stalls the demo loop for ~20 ms per event with interrupts
        // disabled, freezing the screen until the mouse stops. Log only the
        // first few events, every button change, and one periodic sample.
        self.mouse_events = self.mouse_events.wrapping_add(1);
        let buttons_changed = ev.buttons != self.mouse_buttons;
        self.mouse_buttons = ev.buttons;
        let now = time::uptime_us();
        let sampled = now.saturating_sub(self.last_mouse_log_us) >= 1_000_000;
        if self.mouse_events <= 2 || buttons_changed || sampled {
            self.last_mouse_log_us = now;
            crate::kprintln!(
                "[kernel] mouse event: dx={} dy={} buttons={:#x} ({})",
                ev.dx,
                ev.dy,
                ev.buttons,
                ev.source
            );
            crate::report!(
                "input.mouse",
                "{},{},{:#x},{}",
                ev.dx,
                ev.dy,
                ev.buttons,
                ev.source
            );
        }
    }

    fn on_pointer_abs(&mut self, ev: AbsPointerInfo) {
        // Absolute pointers (VMware's virtual USB mouse) report every change
        // of the host pointer; logging every event over the 115200-baud
        // serial line would stall the demo loop, so log the first few, every
        // button change, and a periodic sample.
        self.abs_events = self.abs_events.wrapping_add(1);
        let buttons_changed = ev.buttons != self.abs_buttons;
        self.abs_buttons = ev.buttons;
        if self.abs_events <= 4 || buttons_changed || self.abs_events.is_multiple_of(16) {
            crate::kprintln!(
                "[kernel] pointer event: x={}/{} y={}/{} buttons={:#x} ({})",
                ev.x,
                ev.x_max,
                ev.y,
                ev.y_max,
                ev.buttons,
                ev.source
            );
            crate::report!(
                "input.pointer",
                "{},{},{},{},{:#x},{}",
                ev.x,
                ev.y,
                ev.x_max,
                ev.y_max,
                ev.buttons,
                ev.source
            );
        }
    }

    fn on_timer_alive(&mut self, ticks: u64) {
        crate::kprintln!("[kernel] timer: ticks alive (tick={})", ticks);
        crate::report!("timer.alive", "{}", ticks);
    }
}

/// Files the host persists on the kernel filesystem: `/SNAKE.HI` holds the
/// best score as decimal text, `/SNAKE.LOG` the boot counter. Keeping the
/// paths and formats here (not in `snake-demo`) keeps the demo independent of
/// kernel persistence and report contracts.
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

impl KernelHost<'_> {
    /// Read a persisted decimal counter (0 when missing or unreadable).
    fn read_counter(&mut self, path: &str) -> u32 {
        let mut buf = [0u8; 32];
        match runtime::read_file(path, &mut buf) {
            Ok(n) => parse_first_u32(&buf[..n]).unwrap_or(0),
            Err(_) => 0,
        }
    }

    /// Write `value` as decimal text plus newline, flushing the volume.
    fn write_counter(&mut self, path: &str, value: u32) -> bool {
        let mut buf = [0u8; 16];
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
        n += 1;
        match runtime::write_file(path, &buf[..n]) {
            Ok(()) => true,
            Err(e) => {
                crate::kprintln!("[kernel] fs: write {} failed: {}", path, e);
                false
            }
        }
    }

    fn report_high_score(&mut self, loaded: u32, best: u32, saved: Option<u32>) {
        match saved {
            Some(v) => {
                crate::kprintln!(
                    "[kernel] fs: high score loaded={} best={} saved={}",
                    loaded,
                    best,
                    v
                );
                crate::report!("fs.hiscore.saved", "{}", v);
            }
            None => {
                crate::kprintln!(
                    "[kernel] fs: high score loaded={} best={} saved=none",
                    loaded,
                    best
                );
                crate::report!("fs.hiscore.saved", "none");
            }
        }
        crate::report!("fs.hiscore.loaded", "{}", loaded);
        crate::report!("fs.hiscore.best", "{}", best);
    }

    fn report_boot_log(&mut self, boots: u32, saved: bool) {
        crate::kprintln!(
            "[kernel] fs: boot log count={} saved={}",
            boots,
            if saved { "ok" } else { "failed" }
        );
        crate::report!("fs.bootlog", "{}", boots);
        crate::report!(
            "fs.bootlog.saved",
            "{}",
            if saved { "ok" } else { "failed" }
        );
    }
}

impl StorageHost for KernelHost<'_> {
    fn session(&mut self) -> Session {
        let loaded = self.read_counter(HISCORE_PATH);
        self.loaded_high_score = loaded;
        self.report_high_score(loaded, loaded, None);
        let loaded_boots = self.read_counter(BOOTLOG_PATH);
        let writable = runtime::is_mounted() && runtime::writable();
        let boots = if writable {
            loaded_boots.saturating_add(1)
        } else {
            loaded_boots
        };
        let saved = if writable {
            self.write_counter(BOOTLOG_PATH, boots)
        } else {
            false
        };
        self.report_boot_log(boots, saved);
        Session {
            high_score: loaded,
            boot_count: boots,
        }
    }

    fn save_high_score(&mut self, score: u32) -> bool {
        if !(runtime::is_mounted() && runtime::writable()) {
            return false;
        }
        let saved = self.write_counter(HISCORE_PATH, score);
        let loaded = self.loaded_high_score;
        self.report_high_score(loaded, score, if saved { Some(score) } else { None });
        saved
    }
}
