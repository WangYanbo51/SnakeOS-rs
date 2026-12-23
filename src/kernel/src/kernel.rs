//! Kernel context object: owns the boot-time resources and the fixed bring-up
//! order.
//!
//! `main.rs` stays the thin assembly point (logging macros, panic handler,
//! `kmain`); `Kernel::boot` validates the `BootConfig`, keeps the resources
//! produced along the way (memory summary, page-table info, ACPI tables, PCI
//! device list, framebuffer/back-buffer facts, boot flags) and drives the
//! initialization steps as methods in one explicit order. Interrupt handlers
//! and global hot paths still reach their subsystem state through the
//! module-level `IrqLock`/`SpinLock`/`Mutex`/atomic cells in this single
//! address space.

use alloc::vec::Vec;

use boot_abi::{BootConfig, PixelFormat, BOOT_ABI_VERSION, BOOT_MAGIC, PAGE_SIZE};

use crate::arch::{acpi, cpu, interrupts, paging, vmem};
use crate::drivers::{device, pci};
use crate::error;
use crate::fs::partition;
use crate::fs::runtime;
#[cfg(feature = "selftest")]
use crate::fs::{block, block_cache, fat32, vfs};
use crate::input;
use crate::log;
use crate::mm::heap;
use crate::mm::mem::{MapSummary, PhysAllocator};
#[cfg(feature = "selftest")]
use crate::mm::{dma, mem};
use crate::serial;
#[cfg(feature = "selftest")]
use crate::task::sync;
use crate::task::thread;
#[cfg(feature = "selftest")]
use crate::task::time;
use crate::ui;
use crate::ui::demo_host::{Info, KernelHost};
use crate::ui::gfx::Gfx;

use crate::{kprintln, report, selftest};

/// Boot-time resources handed from one initialization step to the next.
pub struct Kernel {
    boot: BootConfig,
    mem: MapSummary,
    paging: paging::PagingInfo,
    acpi: acpi::AcpiInfo,
    pci_devices: Vec<pci::PciDevice>,
    back_buffer_pages: usize,
    back_buffer_addr: u64,
    ps2: bool,
    loop_note: &'static str,
}

pub(crate) fn fatal(msg: impl core::fmt::Display) -> ! {
    kprintln!("[kernel] FATAL: {}", msg);
    cpu::halt_loop();
}

impl Kernel {
    /// Entry from `kmain`: validate the boot hand-off, bring up every
    /// subsystem in the fixed order and enter the demo loop.
    pub fn boot(boot: *const BootConfig) -> ! {
        serial::init();
        // Log base wiring: IF=0 critical section from the arch layer, then the
        // two output sinks (serial first, framebuffer console second). Every
        // line is also kept in the static log ring; the console replays it on
        // `attach()` and `show()`.
        log::set_irq_guard(cpu::irq_save, cpu::irq_restore);
        // Sink registration cannot fail on a fresh boot (fixed table); if it
        // ever did, there is no output path left to report it, so halt.
        if !log::register_sink(serial::sink) || !log::register_sink(ui::console::sink) {
            cpu::halt_loop();
        }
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
        report!("mem.dropped_regions", "{}", summary.dropped_regions);
        report!("mem.dropped_bytes", "{}", summary.dropped_bytes);
        report!(
            "mem.largest_contiguous_bytes",
            "{}",
            summary.largest_free_bytes
        );
        kprintln!(
            "[kernel] memory map: {} descriptors, {} MiB conventional ({} KiB in {} dropped range(s)), {} KiB loader-owned, largest contiguous block {} KiB",
            summary.descriptors,
            summary.conventional_bytes >> 20,
            summary.dropped_bytes >> 10,
            summary.dropped_regions,
            summary.loader_bytes >> 10,
            summary.largest_free_bytes >> 10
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
        let mut acpi_info = acpi::AcpiInfo::EMPTY;
        acpi::init(&mut phys, cfg.acpi_rsdp, paging.root, &mut acpi_info);
        let acpi = &acpi_info;
        selftest!(acpi::selftest(acpi));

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
                kprintln!(
                    "[kernel] vmem: framebuffer WC mapping unavailable ({}), using UC",
                    e
                );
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

        let gfx = match Gfx::new(&video, fb_va, &mut phys) {
            Ok(g) => g,
            Err(e) => fatal(e),
        };
        let back_buffer_pages = gfx.back_buffer_pages();
        let back_buffer_addr = gfx.back_buffer_addr();
        let back_buffer_segments = gfx.back_buffer_segments();
        // Install the single render target, then bind the console to it (early
        // logs are replayed from the static log ring now).
        ui::gfx::install(gfx);
        ui::console::attach();
        report!("gfx.back_buffer_kib", "{}", back_buffer_pages * 4);
        report!("gfx.back_buffer_addr", "{:#x}", back_buffer_addr);
        report!("gfx.back_buffer_segments", "{}", back_buffer_segments);
        kprintln!(
            "[kernel] back buffer: {} KiB ({} pages, {} segment(s)) allocated from memory map at {:#x}",
            (back_buffer_pages * 4) as u64,
            back_buffer_pages,
            back_buffer_segments,
            back_buffer_addr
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

        let boot_cfg = *cfg;
        let mut kernel = Kernel {
            boot: boot_cfg,
            mem: summary,
            paging,
            acpi: acpi_info,
            pci_devices: pci_devs,
            back_buffer_pages,
            back_buffer_addr,
            ps2,
            loop_note: "",
        };
        kernel.init_devices_and_interrupts();
        kernel.run_selftests();
        kernel.start_storage();
        kernel.enter_demo()
    }

    /// Device model, input, interrupt hooks/controller and the optional
    /// post-boot action (still with interrupts disabled).
    fn init_devices_and_interrupts(&mut self) {
        let cfg = self.boot;
        // Device model: map every MMIO BAR (UC/RW/NX), record I/O port ranges,
        // then match registered drivers and run their probes. Still IF=0.
        if let Err(e) = drivers_register_all() {
            fatal(e);
        }
        // The PCI self-test inspects the raw enumeration table (BAR probe
        // results, capability chains), so it runs before `device::init` takes
        // ownership of it.
        selftest!(pci::selftest(&self.pci_devices));
        let pci_devices = core::mem::take(&mut self.pci_devices);
        if let Err(e) = device::init(self.paging.root, pci_devices) {
            fatal(e);
        }

        // Interrupt path: wire the consumers to the interrupt layer (assembly
        // point): timer tick -> monotonic clock + scheduler, IRQ1/IRQ12 -> PS/2
        // input, IRQ exit -> scheduler preemption point. `arch` only owns the
        // controllers, vector pool and EOI. Then bring up either the
        // APIC/IOAPIC/LAPIC-timer backend or the legacy PIC/PIT backend
        // according to `BootConfig::irq_mode`, enable interrupts and enter the
        // 60 fps loop.
        input::init(self.ps2);
        if let Err(e) = interrupts::set_timer_hook(on_timer_tick) {
            fatal(e);
        }
        if let Err(e) = interrupts::set_keyboard_handler(input::on_irq) {
            fatal(e);
        }
        if let Err(e) = interrupts::set_mouse_handler(input::on_mouse_irq) {
            fatal(e);
        }
        if let Err(e) = interrupts::set_preempt_hook(thread::preempt_point) {
            fatal(e);
        }
        interrupts::init(
            &self.acpi,
            interrupts::ModeHint::from_boot(cfg.irq_mode),
            self.ps2,
        );

        // Optional post-boot action from the boot config (filled in by the
        // loader from QEMU fw_cfg): exercise the ACPI poweroff / reset paths.
        match cfg.post_action {
            boot_abi::POST_ACTION_POWEROFF => {
                report!("acpi.action", "poweroff");
                kprintln!("[kernel] acpi: poweroff requested (boot config)");
                acpi::poweroff(&self.acpi);
            }
            boot_abi::POST_ACTION_REBOOT => {
                report!("acpi.action", "reboot");
                kprintln!("[kernel] acpi: reboot requested (boot config)");
                acpi::reboot(&self.acpi);
            }
            _ => {}
        }

        self.loop_note = match (interrupts::backend(), self.ps2) {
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
    }

    /// Development self-tests (only compiled with `--features selftest`).
    /// They run with interrupts enabled once all subsystems are initialised,
    /// before the demo program starts consuming time and events.
    fn run_selftests(&mut self) {
        cpu::sti();
        selftest!(crate::diag::selftest_log());
        selftest!(time::selftest());
        selftest!(input::selftest());
        selftest!(interrupts::selftest());
        selftest!(thread::selftest());
        selftest!(thread::selftest_preempt());
        selftest!(thread::selftest_stack_and_detach());
        selftest!(thread::selftest_churn_and_stress());
        selftest!(sync::selftest());
        selftest!(device::selftest());
        selftest!(drivers_selftest());
        selftest!(dma::selftest());
        selftest!(block::selftest());
        selftest!(partition::selftest());
        selftest!(block_cache::selftest());
        selftest!(vfs::selftest());
        selftest!(fat32::selftest());
    }

    /// Start probed drivers that need a thread context with interrupts enabled,
    /// scan partitions, exercise the data disk and mount the runtime volume.
    fn start_storage(&mut self) {
        // Runs after the self-tests because they expect an empty device vector
        // pool and a balanced DMA pool.
        if let Err(e) = drivers_init() {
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
    }

    /// Publish the ready marker, wait for Enter on the boot console and hand
    /// the framebuffer to the demo program.
    fn enter_demo(&mut self) -> ! {
        let info = Info {
            descriptors: self.mem.descriptors,
            conventional_bytes: self.mem.conventional_bytes,
            back_buffer_kib: (self.back_buffer_pages * 4) as u64,
            back_buffer_addr: self.back_buffer_addr,
        };

        report!("kernel.ready", "1");
        kprintln!("[kernel] entering demo loop ({})", self.loop_note);
        #[cfg(feature = "selftest")]
        crate::diag::boot_summary(&self.acpi);
        kprintln!();
        kprintln!("[console] press ENTER to start the demo (F1 in the demo shows this log)");
        wait_for_demo();
        // The demo owns the framebuffer now; logs stay in the static ring and
        // F1 in the demo replays the latest history back onto the screen.
        ui::console::hide();
        let mut host = KernelHost::new(&self.boot, &info);
        snake_demo::run(&mut host)
    }
}

/// Thin wrappers keeping the driver registry out of the `Kernel` struct: the
/// driver table is global module state, the context only sequences the calls.
fn drivers_register_all() -> error::Result<()> {
    crate::drivers::register_all()
}

#[cfg(feature = "selftest")]
fn drivers_selftest() -> error::Result<()> {
    crate::drivers::selftest()
}

fn drivers_init() -> error::Result<()> {
    crate::drivers::init()
}

/// Timer IRQ hook registered with `arch::interrupts`: advance the monotonic
/// clock, then hand the new tick to the scheduler (wakes sleepers, accounts
/// time slices). Runs in interrupt context with IF=0.
fn on_timer_tick() {
    let now = crate::task::time::advance_tick();
    thread::on_tick(now);
}

/// Hold on the boot log (Linux-tty style) until the user presses Enter.
/// Enter can come from PS/2 or USB HID; `drivers::poll()` drains xHCI event
/// rings so USB keyboards work even without a working MSI/MSI-X interrupt.
/// PS/2 is also polled here: if the 8042 raises OBF but IRQ1 never reaches
/// the CPU, the scancode is still read, decoded and reported. Mouse events
/// move a software pointer over the console so pointer input can be checked
/// without entering the demo.
fn wait_for_demo() {
    let mut mouse_seen = false;
    let mut abs_seen = false;
    loop {
        // Polling fallback for the 8042 (no-op when IRQ1 already drained it).
        crate::input::poll_ps2();
        // One-shot boot-console diagnostics (selftest builds): show PS/2
        // bytes arriving on IRQ1 or only via polling, so a machine whose
        // built-in keyboard fails can be diagnosed from the boot screen alone.
        #[cfg(feature = "selftest")]
        crate::diag::watch_ps2();
        crate::drivers::poll();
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
                crate::input::InputEvent::PointerAbs(a) => {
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
