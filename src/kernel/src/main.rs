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
//!   ACPI parsing) is done; then either the legacy 8259 PIC + PIT or the
//!   modern LAPIC + IOAPIC + LAPIC timer take over,
//! - interrupt handlers never draw, print normal logs or allocate,
//! - no static multi-megabyte buffers: memory comes from the UEFI map.
//!
//! Production boot only *initialises* every subsystem. The self-tests are a
//! development tool: they are compiled only with `--features selftest` (used
//! by `scripts/check.ps1`) and must never run in a normal boot. The demo is
//! not kernel code either: `snake-demo` is a separate crate that only sees
//! the `Host`/`Canvas` traits, through the temporary `demo_host` adapter.

#![no_std]
#![no_main]
#![cfg_attr(not(feature = "selftest"), allow(dead_code))]

extern crate alloc;

mod arch;
mod drivers;
mod entry;
mod error;
mod fs;
mod mm;
mod serial;
mod task;
mod ui;

use arch::{acpi, cpu, interrupts, paging, vmem};
use drivers::{device, pci};
use fs::partition;
use fs::runtime;
#[cfg(feature = "selftest")]
use fs::{block, block_cache, fat32, vfs};
use mm::heap;
#[cfg(feature = "selftest")]
use mm::{dma, mem};
use task::thread;
#[cfg(feature = "selftest")]
use task::sync;
#[cfg(feature = "selftest")]
use ui::input;

use core::panic::PanicInfo;

use boot_abi::{BootConfig, PixelFormat, BOOT_ABI_VERSION, BOOT_MAGIC, PAGE_SIZE};

use mm::mem::PhysAllocator;
use ui::demo_host::{Info, KernelHost};
use ui::gfx::Gfx;

// ---------------------------------------------------------------------------
// Serial logging macros
// ---------------------------------------------------------------------------

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _serial_guard = $crate::serial::SerialGuard::acquire();
        let _ = core::write!($crate::serial::Serial, $($arg)*);
        let _ = core::write!($crate::ui::console::ConsoleWriter, $($arg)*);
    }};
}

#[macro_export]
macro_rules! kprintln {
    () => { $crate::kprint!("\n") };
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _serial_guard = $crate::serial::SerialGuard::acquire();
        let _ = core::writeln!($crate::serial::Serial, $($arg)*);
        let _ = core::writeln!($crate::ui::console::ConsoleWriter, $($arg)*);
    }};
}

/// Machine-readable status line: `[report] key=value`.
///
/// This is the contract regression scripts assert on. Free-form `[kernel]`
/// log lines are for humans and may be reworded at any time; reported keys
/// and their values are the stable interface (`scripts/check.ps1` parses
/// these lines into a map and checks keys/values, never prose).
#[macro_export]
macro_rules! report {
    ($key:literal, $($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _serial_guard = $crate::serial::SerialGuard::acquire();
        let _ = core::writeln!(
            $crate::serial::Serial,
            "[report] {}={}",
            $key,
            format_args!($($arg)*)
        );
        let _ = core::writeln!(
            $crate::ui::console::ConsoleWriter,
            "[report] {}={}",
            $key,
            format_args!($($arg)*)
        );
    }};
}

/// Run a development self-test; compiled to nothing unless `selftest` is on.
macro_rules! selftest {
    ($call:expr) => {
        #[cfg(feature = "selftest")]
        if let Err(e) = $call {
            fatal(e);
        }
    };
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

fn fatal(msg: impl core::fmt::Display) -> ! {
    kprintln!("[kernel] FATAL: {}", msg);
    cpu::halt_loop();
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
    let boot_source = match cfg.boot_source {
        boot_abi::BOOT_SOURCE_BIOS => "BIOS",
        boot_abi::BOOT_SOURCE_UEFI => "UEFI",
        _ => "unknown",
    };
    report!("boot.source", "{}", boot_source);
    report!("boot.abi", "{}", cfg.version);
    report!("boot.kernel_base", "{:#x}", cfg.kernel_base);
    report!("boot.kernel_entry", "{:#x}", cfg.kernel_entry);
    report!("boot.irq_mode", "{}", cfg.irq_mode);
    report!("boot.post_action", "{}", cfg.post_action);
    report!("boot.ps2_mode", "{}", cfg.ps2_mode);
    let ps2 = cfg.ps2_mode != boot_abi::PS2_MODE_NONE;
    kprintln!(
        "[kernel] boot config ok: abi v{}, kernel base {:#x}, entry {:#x}",
        cfg.version,
        cfg.kernel_base,
        cfg.kernel_entry
    );
    kprintln!("[kernel] boot source: {}", boot_source);

    let (mut phys, summary) = PhysAllocator::init(&cfg.memory_map);
    report!("mem.descriptors", "{}", summary.descriptors);
    report!("mem.conventional_bytes", "{}", summary.conventional_bytes);
    report!("mem.loader_bytes", "{}", summary.loader_bytes);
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
    report!("paging.cr3", "{:#x}", paging.cr3);
    report!("paging.root", "{:#x}", paging.root);
    report!("paging.table_pages", "{}", paging.table_pages);
    report!("paging.mapped_2m", "{}", paging.mapped_2m);
    report!("paging.mapped_4k", "{}", paging.mapped_4k);
    report!("paging.nx", "{}", u8::from(paging.nx));
    report!("paging.wp", "{}", u8::from(paging.wp));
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
    selftest!(paging::selftest());
    selftest!(mem::selftest(&mut phys));
    let mstats = phys.stats();
    report!("mem.regions", "{}", mstats.regions);
    report!("mem.low_pages", "{}", mstats.low_pages);
    report!("mem.high_pages", "{}", mstats.high_pages);
    report!("mem.free_pages", "{}", mstats.free_pages);
    report!("mem.max_phys_end", "{:#x}", mstats.max_phys_end);
    kprintln!(
        "[kernel] mem: bitmap allocator ready, {} region(s), {} MiB usable ({} low / {} high pages), {} free pages, max phys {:#x}",
        mstats.regions,
        (mstats.total_pages as u64 * PAGE_SIZE) >> 20,
        mstats.low_pages,
        mstats.high_pages,
        mstats.free_pages,
        mstats.max_phys_end
    );

    // Virtual memory wrapper: double mapping through the direct map and two
    // vmem aliases, PAT attributes, RO/NX checks, SMEP/SMAP probes and a
    // 2 MiB split/merge round trip (only with `selftest`).
    selftest!(vmem::selftest(&mut phys, paging.root));
    let feat = cpu::features();
    report!("cpu.pat", "{}", u8::from(feat.pat_enabled));
    report!("cpu.pcid", "{}", u8::from(feat.pcid_enabled));
    report!("cpu.smep", "{}", u8::from(feat.smep_enabled));
    report!("cpu.smap", "{}", u8::from(feat.smap_enabled));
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
    selftest!(acpi::selftest());

    let video = cfg.video;
    let fmt_name = PixelFormat::from_u32(video.format).map_or("?", |f| f.name());
    report!("video.width", "{}", video.width);
    report!("video.height", "{}", video.height);
    report!("video.stride", "{}", video.stride);
    report!("video.format", "{}", fmt_name);
    report!("video.fb", "{:#x}", video.framebuffer);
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
        // Only a missing PAT write-combining entry justifies the UC fallback;
        // any other mapping failure is a real error and stops the boot.
        Err(e) if e.kind() == error::Kind::Unsupported => {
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
        Err(e) => fatal(e),
    };
    report!("vmem.fb_va", "{:#x}", fb_va);
    report!("vmem.fb_mem", "{}", fb_mem.name());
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
    // Mirror kernel logs on the screen from here on (early logs were buffered
    // in the console's static grid and are replayed now).
    ui::console::attach(&mut gfx);
    report!("gfx.back_buffer_kib", "{}", gfx.back_buffer_pages() * 4);
    report!("gfx.back_buffer_addr", "{:#x}", gfx.back_buffer_addr());
    kprintln!(
        "[kernel] back buffer: {} KiB ({} pages) allocated from memory map at {:#x}",
        (gfx.back_buffer_pages() * 4) as u64,
        gfx.back_buffer_pages(),
        gfx.back_buffer_addr()
    );

    // Hand the physical allocator over to the kernel heap.
    heap::init(phys);
    selftest!(heap::selftest());

    // Kernel threads: register the boot thread as tid 1 and create the idle
    // thread (tid 2) with a vmem-mapped stack (guard page below it).
    if let Err(e) = thread::init(paging.root) {
        fatal(e);
    }
    report!("thread.ready", "1");

    // PCI/PCIe bus: map ECAM (from ACPI MCFG) or fall back to legacy CAM,
    // enumerate every function, probe BAR sizes and walk capability lists.
    let pci_devs = match pci::init(paging.root, acpi) {
        Ok(devs) => devs,
        Err(e) => fatal(e),
    };

    // Device model: map every MMIO BAR (UC/RW/NX), record I/O port ranges,
    // then match registered drivers and run their probes. Still IF=0.
    if let Err(e) = drivers::register_all() {
        fatal(e);
    }
    if let Err(e) = device::init(paging.root, &pci_devs) {
        fatal(e);
    }

    // Interrupt path: everything above ran with IF=0 (paging self-tests rely
    // on it). Now bring up either the APIC/IOAPIC/LAPIC-timer backend or the
    // legacy PIC/PIT backend according to `BootConfig::irq_mode`, then enable
    // interrupts and enter the 60 fps loop.
    interrupts::init(acpi, interrupts::ModeHint::from_boot(cfg.irq_mode), ps2);

    // Optional post-boot action from the boot config (filled in by the loader
    // from QEMU fw_cfg): exercise the ACPI poweroff / reset paths.
    match cfg.post_action {
        boot_abi::POST_ACTION_POWEROFF => {
            report!("acpi.action", "poweroff");
            kprintln!("[kernel] acpi: poweroff requested (boot config)");
            acpi::poweroff();
        }
        boot_abi::POST_ACTION_REBOOT => {
            report!("acpi.action", "reboot");
            kprintln!("[kernel] acpi: reboot requested (boot config)");
            acpi::reboot();
        }
        _ => {}
    }

    let loop_note = match (interrupts::backend(), ps2) {
        (interrupts::Backend::Apic, true) => {
            "60 fps LAPIC timer, PS/2 via IOAPIC GSI1/GSI12, interrupts on"
        }
        (interrupts::Backend::Apic, false) => {
            "60 fps LAPIC timer, PS/2 disabled (USB HID input only), interrupts on"
        }
        (interrupts::Backend::Pic, true) => "60 fps PIT timer, PS/2 IRQ1/IRQ12, interrupts on",
        (interrupts::Backend::Pic, false) => {
            "60 fps PIT timer, PS/2 disabled (USB HID input only), interrupts on"
        }
    };

    let info = Info {
        descriptors: summary.descriptors,
        conventional_bytes: summary.conventional_bytes,
        back_buffer_kib: (gfx.back_buffer_pages() * 4) as u64,
        back_buffer_addr: gfx.back_buffer_addr(),
    };

    cpu::sti();

    // Development self-tests (only compiled with `--features selftest`).
    // They run with interrupts enabled once all subsystems are initialised,
    // before the demo program starts consuming time and events.
    selftest!(input::selftest());
    selftest!(interrupts::selftest());
    selftest!(thread::selftest());
    selftest!(thread::selftest_preempt());
    selftest!(thread::selftest_stack_and_detach());
    selftest!(thread::selftest_churn_and_stress());
    selftest!(sync::selftest());
    selftest!(pci::selftest(&pci_devs));
    selftest!(device::selftest());
    selftest!(drivers::selftest());
    selftest!(dma::selftest());
    selftest!(block::selftest());
    selftest!(partition::selftest());
    selftest!(block_cache::selftest());
    selftest!(vfs::selftest());
    selftest!(fat32::selftest());

    // Start probed drivers that need a thread context with interrupts enabled
    // (xHCI controller reset/rings/MSI-X + No-Op). Runs after the self-tests
    // because they expect an empty device vector pool and a balanced DMA pool.
    if let Err(e) = drivers::init() {
        fatal(e);
    }

    // Partition table scan over the registered storage devices (stage 6c).
    if let Err(e) = partition::probe_all() {
        fatal(e);
    }

    // FAT32 runtime read/write exercise on the data disk (stage 6d).
    selftest!(fat32::selftest_disk());

    // Runtime filesystem (stage 6e): keep the first FAT32 volume mounted so
    // the demo loop can read/write files, then exercise the path-based API
    // (selftest builds only).
    if let Err(e) = runtime::mount() {
        kprintln!("[fs] runtime mount failed: {}", e);
    }
    selftest!(runtime::selftest_api());

    report!("kernel.ready", "1");
    kprintln!("[kernel] entering demo loop ({})", loop_note);
    let (ps2_irq, ps2_kbd, ps2_mouse) = crate::ui::input::ps2_status();
    let (usb_ep, usb_kbd, usb_mouse) = crate::drivers::xhci::ready_summary();
    kprintln!(
        "[input] ready: PS/2 irq {} scan-ack {} mouse {}; USB endpoints {} (keyboard {}, mouse {})",
        u8::from(ps2_irq),
        u8::from(ps2_kbd),
        u8::from(ps2_mouse),
        usb_ep,
        u8::from(usb_kbd),
        u8::from(usb_mouse)
    );
    // Persistent diagnostics at the bottom of the boot screen (the earlier
    // init lines scroll away): 8042 status/command byte and the IOAPIC GSI
    // used for ISA IRQ1, then one line per USB HID endpoint describing its
    // decoder and report map.
    let (cmd_before, cmd_want, cmd_after) = crate::ui::input::ps2_cmd_debug();
    let ps2_st = crate::ui::input::ps2_port_status();
    let (gsi_kbd, gsi_flags) = acpi.isa_gsi(1);
    let (cb, cw, ca) = (
        cmd_before.unwrap_or(0xFF),
        cmd_want.unwrap_or(0xFF),
        cmd_after.unwrap_or(0xFF),
    );
    let cmd_ok = cmd_before.is_some() && cmd_after.is_some() && cmd_after == cmd_want;
    kprintln!(
        "[input] ps2: 8042 status {:#04x}, cmd {:#04x} -> {:#04x} -> readback {:#04x} ({}), ISA IRQ1 -> GSI{} flags {:#06x}, x2apic {} lapic id {}",
        ps2_st,
        cb,
        cw,
        ca,
        if cmd_ok { "ok" } else { "mismatch" },
        gsi_kbd,
        gsi_flags,
        u8::from(crate::arch::apic::x2apic_enabled()),
        crate::arch::apic::lapic_id()
    );
    crate::drivers::xhci::dump_input();
    kprintln!();
    kprintln!("[console] press ENTER to start the demo (F1 in the demo shows this log)");
    wait_for_demo();
    // The demo owns the framebuffer now; the console keeps buffering logs and
    // F1 in the demo brings this screen back.
    ui::console::hide();
    let mut host = KernelHost::new(&mut gfx, cfg, &info);
    snake_demo::run(&mut host)
}

/// Hold on the boot log (Linux-tty style) until the user presses Enter.
/// Enter can come from PS/2 or USB HID; `drivers::poll()` drains xHCI event
/// rings so USB keyboards work even without a working MSI/MSI-X interrupt.
/// PS/2 is also polled here: if the 8042 raises OBF but IRQ1 never reaches
/// the CPU, the scancode is still read, decoded and reported. Mouse events
/// move a software pointer over the console so pointer input can be checked
/// without entering the demo.
fn wait_for_demo() {
    let mut ps2_seen = false;
    let mut ps2_poll_seen = false;
    let mut mouse_seen = false;
    let mut abs_seen = false;
    loop {
        // Polling fallback for the 8042 (no-op when IRQ1 already drained it).
        crate::ui::input::poll_ps2();
        // One-shot diagnostic: show on the console as soon as the PS/2
        // keyboard actually delivers a byte to IRQ1 (and which scancode),
        // so a machine where the built-in keyboard fails can be diagnosed
        // from the boot screen alone.
        if !ps2_seen {
            let hits = crate::ui::input::ps2_irq_hits();
            if hits > 0 {
                ps2_seen = true;
                if let Some(byte) = crate::ui::input::ps2_first_byte() {
                    kprintln!(
                        "[input] PS/2 IRQ1 active: {} byte(s), first scancode {:#04x}",
                        hits,
                        byte
                    );
                }
            }
        }
        if !ps2_poll_seen {
            let hits = crate::ui::input::ps2_poll_hits();
            if hits > 0 {
                ps2_poll_seen = true;
                if let Some(byte) = crate::ui::input::ps2_poll_first() {
                    kprintln!(
                        "[input] PS/2 data via polling (IRQ1 not delivered): {} byte(s), first scancode {:#04x}",
                        hits,
                        byte
                    );
                }
            }
        }
        crate::drivers::poll();
        crate::drivers::xhci::dump_new_samples();
        while let Some(ev) = crate::ui::input::pop() {
            match ev {
                crate::ui::input::InputEvent::Key(k) => {
                    if k.pressed && k.key == crate::ui::input::Key::Enter {
                        // Forward nothing: Enter just dismisses the console.
                        // Swallow the matching release too by draining later.
                        return;
                    }
                }
                crate::ui::input::InputEvent::Mouse(m) => {
                    if !mouse_seen {
                        mouse_seen = true;
                        kprintln!(
                            "[input] mouse: dx {} dy {} buttons {} ({})",
                            m.dx,
                            m.dy,
                            m.buttons,
                            m.source.as_str()
                        );
                    }
                    crate::ui::console::pointer_move(m.dx as i32, m.dy as i32);
                }
                crate::ui::input::InputEvent::PointerAbs(a) => {
                    if !abs_seen {
                        abs_seen = true;
                        kprintln!(
                            "[input] pointer: x {} y {} buttons {} ({})",
                            a.x,
                            a.y,
                            a.buttons,
                            a.source.as_str()
                        );
                    }
                    crate::ui::console::pointer_abs(a.x, a.y, a.x_max, a.y_max);
                }
            }
        }
        thread::sleep_ms(10);
    }
}
