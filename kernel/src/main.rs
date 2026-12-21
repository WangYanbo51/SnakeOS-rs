//! SnakeOS-rs kernel.
//!
//! Booted by `snake-loader` at a fixed physical address (see `linker.ld` and
//! `boot-abi`). Entry details live in `entry.rs`: `_start` switches to the
//! kernel's own stack and calls `kmain(rdi = &BootConfig)` with interrupts off.
//!
//! Ground rules kept throughout:
//! - never touch the firmware's IDT/GDT/stack; build our own first,
//! - no printing or service calls after hand-off (serial + our framebuffer),
//! - interrupts stay disabled until all IF=0-only init (GDT/IDT, page tables,
//!   self-test, ACPI parsing) is done; then either the legacy 8259 PIC + PIT
//!   or the modern LAPIC + IOAPIC + LAPIC timer take over,
//! - interrupt handlers never draw, print normal logs or allocate,
//! - no static multi-megabyte buffers: memory comes from the UEFI map.

#![no_std]
#![no_main]

extern crate alloc;

mod acpi;
mod apic;
mod cpu;
mod device;
mod dma;
mod drivers;
mod entry;
mod font_data;
mod fwcfg;
mod gfx;
mod heap;
mod hpet;
mod input;
mod interrupts;
mod mem;
mod paging;
mod pci;
mod serial;
mod sync;
mod thread;
mod time;
mod vmem;

use core::fmt::Write as _;
use core::panic::PanicInfo;

use boot_abi::{BootConfig, PixelFormat, BOOT_ABI_VERSION, BOOT_MAGIC, PAGE_SIZE};

use gfx::{Gfx, TextWriter};
use input::{InputEvent, Key};
use mem::PhysAllocator;

// ---------------------------------------------------------------------------
// Serial logging macros
// ---------------------------------------------------------------------------

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _serial_guard = $crate::serial::SerialGuard::acquire();
        let _ = core::write!($crate::serial::Serial, $($arg)*);
    }};
}

#[macro_export]
macro_rules! kprintln {
    () => { $crate::kprint!("\n") };
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _serial_guard = $crate::serial::SerialGuard::acquire();
        let _ = core::writeln!($crate::serial::Serial, $($arg)*);
    }};
}

#[panic_handler]
fn panic_handler(info: &PanicInfo) -> ! {
    kprintln!();
    kprintln!("[kernel] !!! PANIC !!!");
    if let Some(loc) = info.location() {
        kprintln!("[kernel] at {}:{}", loc.file(), loc.line());
    }
    kprintln!("[kernel] {}", info.message());
    cpu::halt_loop();
}

fn fatal(msg: &str) -> ! {
    kprintln!("[kernel] FATAL: {}", msg);
    cpu::halt_loop();
}

// ---------------------------------------------------------------------------
// Palette (0x00RRGGBB)
// ---------------------------------------------------------------------------

const BG: u32 = 0x0A0F1E;
const PANEL: u32 = 0x121A2E;
const FIELD: u32 = 0x0C1526;
const BORDER: u32 = 0x263452;
const ACCENT: u32 = 0x39C6FF;
const CORAL: u32 = 0xFF7A59;
const TEXT: u32 = 0xE6EDF7;
const MUTED: u32 = 0x8194B3;
const GOOD: u32 = 0x5EE6A8;

/// Facts gathered at boot that the status screen displays.
struct Info {
    descriptors: usize,
    conventional_bytes: u64,
    back_buffer_kib: u64,
    back_buffer_addr: u64,
}

#[no_mangle]
pub extern "C" fn kmain(boot: *const BootConfig) -> ! {
    serial::init();
    kprintln!();
    kprintln!("==============================================");
    kprintln!(" SnakeOS-rs kernel  (Rust / x86-64 / no_std)");
    kprintln!("==============================================");

    cpu::init();
    kprintln!("[kernel] own GDT and IDT installed");

    // SAFETY: the loader passes a valid, aligned BootConfig in rdi.
    let Some(cfg) = (unsafe { boot.as_ref() }) else {
        fatal("null BootConfig pointer");
    };
    if cfg.magic != BOOT_MAGIC {
        kprintln!("[kernel] magic was {:#x}", cfg.magic);
        fatal("bad BootConfig magic");
    }
    if cfg.version != BOOT_ABI_VERSION {
        fatal("unsupported BootConfig version");
    }
    kprintln!(
        "[kernel] boot config ok: abi v{}, kernel base {:#x}, entry {:#x}",
        cfg.version,
        cfg.kernel_base,
        cfg.kernel_entry
    );
    let boot_source = match cfg.boot_source {
        boot_abi::BOOT_SOURCE_BIOS => "BIOS",
        boot_abi::BOOT_SOURCE_UEFI => "UEFI",
        _ => "unknown",
    };
    kprintln!("[kernel] boot source: {}", boot_source);

    let (mut phys, summary) = PhysAllocator::init(&cfg.memory_map);
    kprintln!(
        "[kernel] memory map: {} descriptors, {} MiB conventional, {} KiB loader-owned",
        summary.descriptors,
        summary.conventional_bytes >> 20,
        summary.loader_bytes >> 10
    );

    let paging = match paging::init(&mut phys, cfg, boot as usize as u64) {
        Ok(info) => info,
        Err(e) => fatal(e),
    };
    kprintln!(
        "[kernel] paging: own page tables active, cr3 {:#x}, pml4 {:#x}, {} table pages, {} x 2MiB + {} x 4KiB mappings, NX={} WP={}",
        paging.cr3,
        paging.root,
        paging.table_pages,
        paging.mapped_2m,
        paging.mapped_4k,
        u8::from(paging.nx),
        u8::from(paging.wp)
    );
    if let Err(e) = paging::selftest() {
        fatal(e);
    }
    if let Err(e) = mem::selftest(&mut phys) {
        fatal(e);
    }
    let mstats = phys.stats();
    kprintln!(
        "[kernel] mem: bitmap allocator ready, {} region(s), {} MiB usable ({} low / {} high pages), {} free pages, max phys {:#x}",
        mstats.regions,
        (mstats.total_pages as u64 * PAGE_SIZE) >> 20,
        mstats.low_pages,
        mstats.high_pages,
        mstats.free_pages,
        mstats.max_phys_end
    );

    // Virtual memory wrapper self-test: double mapping through the direct map
    // and two vmem aliases, PAT attributes, RO/NX faults, SMEP/SMAP probes and
    // a 2 MiB split/merge round trip. Runs with IF=0 before interrupts exist.
    if let Err(e) = vmem::selftest(&mut phys, paging.root) {
        fatal(e);
    }
    let feat = cpu::features();
    kprintln!(
        "[kernel] cpu: features pat supported={} wc={}, pcid supported={} enabled={}, smep supported={} enabled={}, smap supported={} enabled={}",
        u8::from(feat.pat_supported),
        u8::from(feat.pat_enabled),
        u8::from(feat.pcid_supported),
        u8::from(feat.pcid_enabled),
        u8::from(feat.smep_supported),
        u8::from(feat.smep_enabled),
        u8::from(feat.smap_supported),
        u8::from(feat.smap_enabled)
    );

    // ACPI tables (RSDP -> RSDT/XSDT -> MADT/FADT/MCFG/HPET + DSDT _S5_).
    // Maps table pages and the LAPIC/IOAPIC/HPET MMIO windows UC on demand.
    let acpi = acpi::init(&mut phys, cfg.acpi_rsdp, paging.root);

    let video = cfg.video;
    let fmt_name = PixelFormat::from_u32(video.format).map_or("?", |f| f.name());
    kprintln!(
        "[kernel] video: {}x{} stride {} fmt {} fb {:#x} ({} KiB)",
        video.width,
        video.height,
        video.stride,
        fmt_name,
        video.framebuffer,
        video.framebuffer_size >> 10
    );

    // Framebuffer through the vmem MMIO window: write-combining when PAT
    // entry 4 is active, strong-uncacheable as a fallback.
    let fb_len = (video.stride as u64) * (video.height as u64) * 4;
    let (fb_va, fb_mem) = match vmem::map_mmio(
        &mut phys,
        paging.root,
        video.framebuffer,
        fb_len,
        vmem::MapFlags::new(vmem::MemType::Wc).write(true),
    ) {
        Ok(va) => (va, vmem::MemType::Wc),
        Err(e) => {
            kprintln!("[kernel] vmem: framebuffer WC mapping unavailable ({}), using UC", e);
            match vmem::map_mmio(
                &mut phys,
                paging.root,
                video.framebuffer,
                fb_len,
                vmem::MapFlags::new(vmem::MemType::Uc).write(true),
            ) {
                Ok(va) => (va, vmem::MemType::Uc),
                Err(e) => fatal(e),
            }
        }
    };
    kprintln!(
        "[kernel] vmem: framebuffer mapped at {:#x} (phys {:#x}, {} KiB, {}, RW, NX)",
        fb_va,
        video.framebuffer,
        fb_len >> 10,
        fb_mem.name()
    );

    let mut gfx = match Gfx::new(&video, fb_va, &mut phys) {
        Ok(g) => g,
        Err(e) => fatal(e),
    };
    kprintln!(
        "[kernel] back buffer: {} KiB ({} pages) allocated from memory map at {:#x}",
        (gfx.back_buffer_pages() * 4) as u64,
        gfx.back_buffer_pages(),
        gfx.back_buffer_addr()
    );

    // Hand the physical allocator over to the kernel heap and prove the
    // `alloc` crate path works end to end (Box/Vec/String/alignment/leaks).
    heap::init(phys);
    if let Err(e) = heap::selftest() {
        fatal(e);
    }

    // Kernel threads: register the boot thread as tid 1 and create the idle
    // thread (tid 2) with a vmem-mapped stack (guard page below it). Still
    // IF=0; no thread runs until the self-test after interrupts are enabled.
    if let Err(e) = thread::init(paging.root) {
        fatal(e);
    }

    // PCI/PCIe bus: map ECAM (from ACPI MCFG) or fall back to legacy CAM,
    // enumerate every function, probe BAR sizes and walk capability lists.
    if let Err(e) = pci::init(paging.root, acpi) {
        fatal(e);
    }

    // Device model: map every MMIO BAR (UC/RW/NX), record I/O port ranges,
    // then match registered drivers and run their probes. Still IF=0.
    if let Err(e) = drivers::register_all() {
        fatal(e);
    }
    if let Err(e) = device::init(paging.root, acpi) {
        fatal(e);
    }

    // Interrupt path: everything above ran with IF=0 (paging self-test relies
    // on it). Now bring up either the APIC/IOAPIC/LAPIC-timer backend or the
    // legacy PIC/PIT backend, log readiness, then enable interrupts and enter
    // the 60 fps loop.
    interrupts::init(acpi);

    // Optional test hook from the QEMU harness (fw_cfg): exercise the ACPI
    // poweroff / reset paths right after the interrupt path is ready.
    if let Some(action) = fwcfg::action() {
        kprintln!("[kernel] acpi: {} requested via fw_cfg", action.as_str());
        match action {
            fwcfg::Action::Poweroff => acpi::poweroff(),
            fwcfg::Action::Reboot => acpi::reboot(),
        }
    }

    let loop_note = match interrupts::backend() {
        interrupts::Backend::Apic => "60 fps LAPIC timer, PS/2 via IOAPIC GSI1, interrupts on",
        interrupts::Backend::Pic => "60 fps PIT timer, PS/2 IRQ1 keyboard, interrupts on",
    };

    let info = Info {
        descriptors: summary.descriptors,
        conventional_bytes: summary.conventional_bytes,
        back_buffer_kib: (gfx.back_buffer_pages() * 4) as u64,
        back_buffer_addr: gfx.back_buffer_addr(),
    };

    cpu::sti();
    // Unified input event ring + PS/2 decoder self-test. Runs with IRQs on
    // (the check masks them itself and restores the previous IF), before any
    // scheduled thread starts producing or consuming events.
    if let Err(e) = input::selftest() {
        fatal(e);
    }
    // Cooperative thread self-test: 4 workers on private stacks yielding in
    // round-robin, a nested create/join from inside a worker, and reclamation
    // of stacks/TCBs. Runs with interrupts enabled; the timer/keyboard IRQ
    // handlers do not touch the scheduler yet.
    if let Err(e) = thread::selftest() {
        fatal(e);
    }
    // Preemptive scheduling self-test: busy-loop threads preempted by the
    // timer tick, FPU/SSE state preserved per thread, blocking sleep with the
    // idle thread running meanwhile.
    if let Err(e) = thread::selftest_preempt() {
        fatal(e);
    }
    // Stack guard page (vmem-mapped stacks, non-present page below each
    // stack) and detached-thread auto-reclamation self-test.
    if let Err(e) = thread::selftest_stack_and_detach() {
        fatal(e);
    }
    // Tid uniqueness / stack-slot reuse churn and mixed preemption stress.
    if let Err(e) = thread::selftest_churn_and_stress() {
        fatal(e);
    }
    // Synchronization primitives: IRQ-safe spinlock, mutex, semaphore,
    // completion with timeout, misuse detection, contention/PC stress.
    if let Err(e) = sync::selftest() {
        fatal(e);
    }
    // PCI/PCIe config space: ECAM vs legacy cross-check, BAR/capability sanity.
    if let Err(e) = pci::selftest() {
        fatal(e);
    }
    // Device model: vector pool, driver match rules, probe binding, timeout
    // helpers, interrupt-vector registry and BAR mapping sanity.
    if let Err(e) = device::selftest() {
        fatal(e);
    }
    // Device interrupts: MSI delivery through QEMU edu (vector 48) and MSI-X
    // table programming on the first MSI-X capable device. PIC backend skips.
    if let Err(e) = drivers::selftest() {
        fatal(e);
    }
    // DMA buffers and scatter-gather lists, plus a real DMA round-trip
    // through QEMU edu's DMA engine (skipped when no edu device is present).
    if let Err(e) = dma::selftest() {
        fatal(e);
    }
    // Logged only once every self-test has finished, so test harnesses that
    // key off this marker (demo loop / screenshots / key injection) observe
    // the running demo loop rather than the self-tests.
    kprintln!("[kernel] entering demo loop ({})", loop_note);
    run_demo(&mut gfx, cfg, &info)
}

/// Screen geometry derived from the actual framebuffer size.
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
        let panel_h = 248;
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

fn run_demo(gfx: &mut Gfx, cfg: &BootConfig, info: &Info) -> ! {
    let l = Layout::new(gfx.width() as i32, gfx.height() as i32);
    let inner_w = l.pf_w - 4;
    let inner_h = l.pf_h - 4;

    let mut bx = (inner_w - l.box_size) / 2;
    let mut by = (inner_h - l.box_size) / 2;
    let mut vx = 3i32;
    let mut vy = 2i32;
    let mut frames: u64 = 0;
    let mut ticks_logged = false;

    loop {
        // Input: drain every event the backends queued since the last frame.
        // Only a press moves the box; releases are logged for completeness.
        while let Some(ev) = input::pop() {
            match ev {
                InputEvent::Key(k) => {
                    if k.pressed {
                        let step = 28;
                        match k.key {
                            Key::Left => bx = (bx - step).max(0),
                            Key::Right => bx = (bx + step).min(inner_w - l.box_size),
                            Key::Up => by = (by - step).max(0),
                            Key::Down => by = (by + step).min(inner_h - l.box_size),
                        }
                    }
                    kprintln!(
                        "[kernel] key event: {:?} -> box {},{} ({}, {})",
                        k.key,
                        bx,
                        by,
                        if k.pressed { "down" } else { "up" },
                        k.source.as_str()
                    );
                }
                InputEvent::Mouse(m) => {
                    kprintln!(
                        "[kernel] mouse event: dx={} dy={} buttons={:#x} ({})",
                        m.dx,
                        m.dy,
                        m.buttons,
                        m.source.as_str()
                    );
                }
            }
        }

        // Autonomous bounce inside the play field (one step per 60 Hz frame).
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

        draw_scene(gfx, cfg, info, &l, frames, bx, by);
        gfx.present();

        frames = frames.wrapping_add(1);
        // One-time proof that IRQ0 is really ticking (never per-tick logging).
        if !ticks_logged && time::ticks() >= 60 {
            kprintln!("[kernel] timer: ticks alive (tick={})", time::ticks());
            ticks_logged = true;
        }
        // Fixed 60 fps cadence: sleep (`sti; hlt`) until this frame's absolute
        // deadline. Deadlines come from the frame index, so they never drift.
        time::wait_until_us(time::frame_deadline_us(frames));
    }
}

fn draw_scene(gfx: &mut Gfx, cfg: &BootConfig, info: &Info, l: &Layout, frames: u64, bx: i32, by: i32) {
    let w = l.w;
    let h = l.h;
    gfx.clear(BG);

    // ---- top bar ----------------------------------------------------------
    gfx.fill_rect(0, 0, w, 40, PANEL);
    gfx.fill_rect(0, 40, w, 2, ACCENT);
    gfx.draw_text(20, 6, 2, TEXT, "SnakeOS-rs");
    let subtitle = match cfg.boot_source {
        boot_abi::BOOT_SOURCE_BIOS => "BIOS boot / Rust kernel",
        _ => "UEFI boot / Rust kernel",
    };
    gfx.draw_text(20 + 10 * 16 + 14, 15, 1, MUTED, subtitle);

    // Color swatches: quick visual check that pixel format conversion is right.
    let swatches: [u32; 8] = [
        0xFF3B30, 0x34C759, 0x0A84FF, 0x00E5FF, 0xFF2D95, 0xFFD60A, 0xFFFFFF, 0x7A869A,
    ];
    let sw_total = swatches.len() as i32 * 18 - 6;
    let sw_x0 = w - 20 - sw_total;
    let _ = write!(
        TextWriter::new(gfx, (sw_x0 - 70).max(0) as usize, 15, 1, MUTED),
        "pixel"
    );
    for (i, color) in swatches.iter().enumerate() {
        gfx.fill_rect(sw_x0 + i as i32 * 18, 14, 12, 12, *color);
    }

    // ---- info panel -------------------------------------------------------
    let px = l.panel_x;
    let py = l.panel_y;
    gfx.fill_rect(px, py, l.panel_w, l.panel_h, PANEL);
    gfx.frame_rect(px, py, l.panel_w, l.panel_h, 1, BORDER);
    gfx.fill_rect(px, py, 4, l.panel_h, CORAL);

    let label_x = (px + 20) as usize;
    let value_x = (px + 20 + 88) as usize;
    let mut y = py + 12;
    gfx.draw_text(label_x, y as usize, 1, ACCENT, "BOOT HANDOFF");
    // small "abi ok" tag on the right
    let tag_x = px + l.panel_w - 20 - 10 * 8;
    gfx.draw_text(tag_x as usize, y as usize, 1, GOOD, "ABI OK");

    y += 24;
    let row_step = 19;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "kernel");
    let _ = write!(
        TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
        "base {:#010x}   entry {:#010x}   abi v{}",
        cfg.kernel_base,
        cfg.kernel_entry,
        cfg.version
    );
    y += row_step;

    let video = &cfg.video;
    let fmt_name = PixelFormat::from_u32(video.format).map_or("?", |f| f.name());
    gfx.draw_text(label_x, y as usize, 1, MUTED, "video");
    let _ = write!(
        TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
        "{}x{}   stride {}   {}   fb {:#010x}",
        video.width,
        video.height,
        video.stride,
        fmt_name,
        video.framebuffer
    );
    y += row_step;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "memory");
    let _ = write!(
        TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
        "{} descriptors   {} MiB conventional",
        info.descriptors,
        info.conventional_bytes >> 20
    );
    y += row_step;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "backbuf");
    let _ = write!(
        TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
        "{} KiB at {:#010x} (from memory map)",
        info.back_buffer_kib,
        info.back_buffer_addr
    );
    y += row_step;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "heap");
    let hs = heap::stats();
    let _ = write!(
        TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
        "{} KiB used / {} KiB reserved, {} live alloc(s), {} segment(s)",
        hs.used_bytes >> 10,
        hs.total_bytes >> 10,
        hs.alloc_count,
        hs.segments
    );
    y += row_step;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "threads");
    let ts = thread::stats();
    let _ = write!(
        TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
        "{} live ({} spawned, {} exited)   {} switches   {} KiB stacks",
        ts.live,
        ts.spawned,
        ts.exited,
        ts.switches,
        ts.stack_bytes_live >> 10
    );
    y += row_step;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "sync");
    let ss = sync::stats();
    let _ = write!(
        TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
        "{} spin locks, {} mutex locks, {} sem acquires, {} completion waits",
        ss.spin_locks,
        ss.mutex_locks,
        ss.sem_acquires,
        ss.comp_waits
    );
    y += row_step;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "acpi");
    if cfg.acpi_rsdp != 0 {
        let _ = write!(
            TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
            "rsdp {:#012x}",
            cfg.acpi_rsdp
        );
    } else {
        let _ = write!(
            TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
            "not published by firmware"
        );
    }
    y += row_step;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "irq");
    let irq_desc = match interrupts::backend() {
        interrupts::Backend::Apic => "APIC: LAPIC timer + IOAPIC GSI1 (PIC/PIT unused)",
        interrupts::Backend::Pic => "PIC 8259 + PIT 1000 Hz (compatibility backend)",
    };
    gfx.draw_text(value_x, y as usize, 1, TEXT, irq_desc);
    y += row_step;

    gfx.draw_text(label_x, y as usize, 1, MUTED, "pci");
    let ds = device::stats();
    let _ = write!(
        TextWriter::new(gfx, value_x, y as usize, 1, TEXT),
        "{} device(s)   {} MMIO / {} IO region(s)   {} bound   {} irq vectors   {} dma buf(s)",
        ds.total,
        ds.mmio_regions,
        ds.io_regions,
        ds.bound,
        ds.vectors_in_use,
        dma::live_buffers()
    );

    // ---- play field -------------------------------------------------------
    gfx.fill_rect(l.pf_x, l.pf_y, l.pf_w, l.pf_h, FIELD);
    gfx.frame_rect(l.pf_x, l.pf_y, l.pf_w, l.pf_h, 1, BORDER);

    // Corner brackets for a little polish.
    let cb = 14;
    let c = ACCENT;
    for &(cx, cy, sx, sy) in &[
        (l.pf_x + 1, l.pf_y + 1, 1, 1),
        (l.pf_x + l.pf_w - 2, l.pf_y + 1, -1, 1),
        (l.pf_x + 1, l.pf_y + l.pf_h - 2, 1, -1),
        (l.pf_x + l.pf_w - 2, l.pf_y + l.pf_h - 2, -1, -1),
    ] {
        gfx.fill_rect(cx, cy, cb * sx, 2 * sy, c);
        gfx.fill_rect(cx, cy, 2 * sx, cb * sy, c);
    }

    // Moving box (shadow + outer + inset + core).
    let ax = l.pf_x + 2 + bx;
    let ay = l.pf_y + 2 + by;
    let b = l.box_size;
    gfx.fill_rect(ax + 4, ay + 4, b, b, 0x050912);
    gfx.fill_rect(ax, ay, b, b, CORAL);
    gfx.fill_rect(ax + 5, ay + 5, b - 10, b - 10, FIELD);
    let core = (b / 3).max(8);
    gfx.fill_rect(ax + (b - core) / 2, ay + (b - core) / 2, core, core, ACCENT);

    // ---- footer -----------------------------------------------------------
    let fy = h - l.footer_h;
    gfx.fill_rect(0, fy, w, l.footer_h, PANEL);
    gfx.fill_rect(0, fy, w, 1, BORDER);
    gfx.draw_text(20, (fy + 9) as usize, 1, MUTED, "ARROWS / WASD  move");
    let mut t = TextWriter::new(gfx, (w - 20 - 25 * 8).max(20) as usize, (fy + 9) as usize, 1, MUTED);
    let _ = write!(
        t,
        "frame {:05}   box {:>3},{:>3}",
        frames, bx, by
    );
}
