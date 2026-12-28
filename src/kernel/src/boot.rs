//! Boot orchestration context: sequences the fixed bring-up order and keeps
//! the boot-time diagnostic snapshots.
//!
//! `main.rs` stays the thin assembly point (logging macros, panic handler,
//! `kmain`); `BootContext::boot` validates the `BootConfig`, keeps the facts
//! produced along the way (memory summary, page-table info, ACPI tables, PCI
//! device list, framebuffer/back-buffer facts, boot flags) and drives the
//! initialization steps as methods in one explicit order.
//!
//! **State ownership:** subsystem state is owned by module-level
//! `IrqLock`/`SpinLock`/`Mutex`/atomic singletons with a fixed initialization
//! order — that is the deliberate single-core architecture (interrupt and hot
//! paths must reach their subsystem without dependency injection). This
//! context only sequences boot and holds snapshots; it does not own those
//! singletons.

use alloc::vec::Vec;

use boot_abi::{BootConfig, PixelFormat, BOOT_ABI_VERSION, BOOT_MAGIC, PAGE_SIZE};

use crate::arch::{acpi, cpu, interrupts, paging, vmem};
#[cfg(feature = "selftest")]
use crate::block;
use crate::drivers::{device, pci};
use crate::error;
use crate::fs::partition;
use crate::fs::runtime;
#[cfg(feature = "selftest")]
use crate::fs::vfs;
#[cfg(feature = "selftest")]
use crate::fs::{block_cache, fat32};
#[cfg(feature = "selftest")]
use crate::input;
use crate::log;
use crate::mm::heap;
use crate::mm::mem::PhysAllocator;
#[cfg(feature = "selftest")]
use crate::mm::{dma, mem};
use crate::serial;
#[cfg(feature = "selftest")]
use crate::task::sync;
use crate::task::thread;
#[cfg(feature = "selftest")]
use crate::task::time;
use crate::ui;
use crate::ui::gfx::Gfx;

use crate::{kprintln, report, selftest};

/// Boot-time orchestration context (not a subsystem owner): carries the facts
/// handed from one initialization step to the next.
pub struct BootContext {
    boot: BootConfig,
    paging: paging::PagingInfo,
    acpi: acpi::AcpiInfo,
    pci_devices: Vec<pci::PciDevice>,
    ps2: bool,
    /// Initrd copied into kernel-owned permanent physical pages right after
    /// heap init (IF=0), so later physical/heap allocations cannot clobber it.
    initrd_copy: Option<&'static [u8]>,
    initrd_corrupt_hint: bool,
    initrd_check: &'static str,
}

pub(crate) fn fatal(msg: impl core::fmt::Display) -> ! {
    kprintln!(Error; "[kernel] FATAL: {}", msg);
    cpu::halt_loop();
}

/// Validate the loader-supplied initrd range (`< 4 GiB`, every 4 KiB page inside
/// an `EFI_LOADER_DATA` descriptor that `PhysAllocator` never reuses) and copy
/// it into kernel-owned permanent physical pages while interrupts are still
/// off (allocated from `PhysAllocator` and never freed, so they stay out of the
/// kernel heap leak accounting). Returns `(archive, corrupt_hint, check_label)`;
/// `corrupt_hint` semantics and the `InitRamFs` parser decision stay unchanged
/// from the direct-borrow path.
fn stage_initrd(cfg: &BootConfig) -> (Option<&'static [u8]>, bool, &'static str) {
    use snake_logic::initramfs::ParseError;
    let (base, size) = (cfg.initrd_base, cfg.initrd_size);
    if base == 0 && size == 0 {
        return (None, false, "missing");
    }
    if base == 0 || size == 0 || size > boot_abi::INITRD_MAX_SIZE {
        return (None, true, "bad-size");
    }
    let Some(end) = base.checked_add(size) else {
        return (None, true, "over-4g");
    };
    if end > 0x1_0000_0000 {
        return (None, true, "over-4g");
    }
    // Every 4 KiB page start (and its full page) must sit in a LoaderData
    // descriptor; adjacent descriptors of the same type need not be merged.
    let mut page = base;
    let covered = loop {
        if page >= end {
            break true;
        }
        // SAFETY: the boot memory map buffer is owned by BootConfig and already
        // validated at paging initialization; read-only iteration here.
        let hit = unsafe { cfg.memory_map.descriptors() }.any(|d| {
            d.ty == boot_abi::EFI_LOADER_DATA && d.phys_start <= page && page + PAGE_SIZE <= d.end()
        });
        if !hit {
            break false;
        }
        page += PAGE_SIZE;
    };
    if !covered {
        return (None, true, "map-not-loader-data");
    }
    let pages = size.div_ceil(PAGE_SIZE) as usize;
    let Some(dst_phys) = heap::with_phys(|p| p.allocate(pages)).flatten() else {
        return (None, false, "stage-oom");
    };
    let dst = crate::arch::paging::phys_to_virt(dst_phys) as *mut u8;
    // SAFETY: source pages are LoaderData (excluded from frame reuse) mapped by
    // the direct map; `dst` is `pages` freshly allocated, exclusively owned
    // contiguous physical pages mapped by the direct map; ranges never overlap.
    unsafe {
        core::ptr::copy_nonoverlapping(
            (boot_abi::PHYS_MAP_BASE + base) as *const u8,
            dst,
            size as usize,
        );
    }
    // SAFETY: these pages are permanently owned by the initramfs mount and are
    // never freed or returned to the allocator, hence `'static`.
    let bytes: &'static [u8] =
        unsafe { core::slice::from_raw_parts(dst as *const u8, size as usize) };
    match snake_logic::initramfs::parse(bytes) {
        Ok(entries) => {
            if let Some(entry) = entries.iter().find(|e| {
                e.path == "share/fonts/SnakeCJK.bin" && e.data.len() == snake_font::FONT_BYTES
            }) {
                ui::console::install_font(entry.data);
            }
            (Some(bytes), false, "ok")
        }
        Err(e) => {
            let label = match e {
                ParseError::TooLarge => "parse-too-large",
                ParseError::Truncated => "parse-truncated",
                ParseError::BadMagic => "parse-bad-magic",
                ParseError::BadHeader => "parse-bad-header",
                ParseError::BadName => "parse-bad-name",
                ParseError::BadPath => "parse-bad-path",
                ParseError::UnsupportedKind => "parse-unsupported-kind",
                ParseError::TooManyEntries => "parse-too-many-entries",
                ParseError::DuplicatePath => "parse-duplicate-path",
                ParseError::FileWithChildren => "parse-file-with-children",
                ParseError::TrailingData => "parse-trailing-data",
                ParseError::NoMemory => "parse-no-memory",
            };
            kprintln!(Error;
                "[kernel] staged initrd parse error {:?}, first bytes {:?}",
                e,
                &bytes[..bytes.len().min(8)]
            );
            (Some(bytes), false, label)
        }
    }
}

impl BootContext {
    /// Entry from `kmain`: validate the boot hand-off, bring up every
    /// subsystem in the fixed order and enter the diagnostic console.
    pub fn boot(boot: *const BootConfig) -> ! {
        serial::init();
        // Log base wiring: IF=0 critical section from the arch layer, then the
        // two output sinks (serial first, framebuffer console second). Every
        // line is also kept in the static log ring; the console replays it on
        // `attach()` and `show()`.
        log::set_irq_guard(cpu::irq_save, cpu::irq_restore);
        log::set_clock(crate::task::time::uptime_us);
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
        // Inject the legacy RTC driver into the unified clock interface
        // (`task` does not depend on `drivers`; see task::time).
        crate::task::time::set_wall_clock(crate::drivers::rtc::read_datetime);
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
        let raw_serial = cfg.flags & boot_abi::BOOT_FLAG_RAW_SERIAL != 0;
        serial::set_raw_user(raw_serial);
        if raw_serial {
            report!("serial.raw", "1");
        }
        report!("initrd.base", "0x{:x}", cfg.initrd_base);
        report!("initrd.size", "{}", cfg.initrd_size);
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
        selftest!(paging::user::selftest(&mut phys, paging.root));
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
                kprintln!(Warn;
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
        // Install the single render target and hand it explicitly to the
        // console (early logs are replayed from the static log ring now).
        ui::gfx::install(gfx, ui::console::attach);
        crate::sys::install_display(crate::sys::DisplayBackend {
            info: snake_user_abi::types::FbInfo {
                width: video.width,
                height: video.height,
                format: snake_user_abi::types::FB_XRGB8888,
                bytes_per_pixel: 4,
            },
            view: ui::console::view,
            enter: || {
                ui::console::hide();
                ui::gfx::with_gfx(|g| {
                    g.clear(0);
                    g.present();
                });
            },
            leave: ui::console::resume_tty,
            stage: |x, y, pixels| {
                ui::gfx::with_gfx(|g| g.stage_rgb(x, y, pixels));
            },
            present: |x, y, w, h| {
                ui::gfx::with_gfx(|g| g.present_rect(x, y, w, h));
            },
        });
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
        let (initrd_copy, initrd_corrupt_hint, initrd_check) = stage_initrd(cfg);
        selftest!(heap::selftest());
        selftest!(crate::mm::address_space::selftest());
        selftest!(crate::task::process::selftest());

        // Kernel threads: register the boot thread as tid 1 and create the idle
        // thread (tid 2) with a vmem-mapped stack (guard page below it).
        if let Err(e) = thread::init(paging.root) {
            fatal(e);
        }
        report!("thread.ready", "1");
        // SAFETY: GDT, TSS and scheduler installed, still on the sole CPU
        // with interrupts off. Only explicitly selected trusted images run.
        unsafe { cpu::user::install_syscall_gate() };

        // PCI/PCIe bus: map ECAM (from ACPI MCFG) or fall back to legacy CAM,
        // enumerate every function, probe BAR sizes and walk capability lists.
        let pci_devs = match pci::init(paging.root, acpi) {
            Ok(devs) => devs,
            Err(e) => fatal(e),
        };

        let boot_cfg = *cfg;
        let mut boot = BootContext {
            boot: boot_cfg,
            paging,
            acpi: acpi_info,
            pci_devices: pci_devs,
            ps2,
            initrd_copy,
            initrd_corrupt_hint,
            initrd_check,
        };
        boot.init_devices_and_interrupts();
        boot.run_selftests();
        boot.start_storage();
        let action = boot.boot.post_action;
        let init = action == boot_abi::POST_ACTION_USER_INIT;
        if init || action == boot_abi::POST_ACTION_USER_ELF {
            if let Err(e) = run_disk_elf(init) {
                kprintln!(Warn; "[user] disk ELF unavailable: {}", e);
                report!(Error; "user.disk", "error");
            }
            if init {
                // Dedicated init boots never fall through to the kernel console.
                report!("acpi.action", "poweroff");
                acpi::poweroff(&boot.acpi);
            }
        } else if action == boot_abi::POST_ACTION_INITRD_SHELL {
            // Explicit initramfs PID 1 verification action: exercise shell
            // spawn/exit/respawn and orphan reaping, then power off. Any failure
            // recovers into the interactive kernel console instead of hanging.
            let verified = runtime::has_live_init()
                && run_initrd_init(true).is_ok_and(|raw| {
                    snake_user_abi::status::is_exited(raw)
                        && snake_user_abi::status::exit_code(raw) == Some(0)
                });
            if verified {
                report!("initrd.pid1", "ok");
                report!("acpi.action", "poweroff");
                acpi::poweroff(&boot.acpi);
            }
            report!(Error; "initrd.pid1", "failed");
            report!("boot.recovery", "console");
            kprintln!(Warn; "[init] initrd PID 1 verification unavailable; entering console");
        } else if action == boot_abi::POST_ACTION_NONE && !cfg!(feature = "selftest") {
            // run_init has already terminated and joined all surviving tasks.
            use snake_user_abi::status::PowerRequest;
            if runtime::has_live_init() {
                match run_initrd_init(false) {
                    Ok(raw) => match PowerRequest::from_status(raw) {
                        Some(PowerRequest::PowerOff) => {
                            report!("acpi.action", "poweroff");
                            acpi::poweroff(&boot.acpi);
                        }
                        Some(PowerRequest::Reboot) => {
                            if serial::raw_user() {
                                // NUL is reserved by the COM2 relay for firmware handoff.
                                serial::user_raw(b"\0");
                            }
                            report!("acpi.action", "reboot");
                            acpi::reboot(&boot.acpi);
                        }
                        None => {
                            kprintln!(Error; "[init] resident PID 1 exited unexpectedly (raw {raw:#x})")
                        }
                    },
                    Err(e) => kprintln!(Error; "[init] resident PID 1 failed to start: {e}"),
                }
            }
            report!(Error; "initrd.pid1", "failed");
            report!("boot.recovery", "console");
        }
        boot.diagnostics()
    }

    /// Device model, input, interrupt hooks/controller and the optional
    /// post-boot action (still with interrupts disabled).
    fn init_devices_and_interrupts(&mut self) {
        let cfg = self.boot;
        // Device model: map every MMIO BAR (UC/RW/NX), record I/O port ranges,
        // then match registered drivers and run their probes. Still IF=0.
        if let Err(e) = crate::drivers::register_all() {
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
        // according to `BootConfig::irq_mode`, enable interrupts.
        crate::drivers::ps2::init(self.ps2);
        if let Err(e) = interrupts::set_timer_hook(on_timer_tick) {
            fatal(e);
        }
        if let Err(e) = interrupts::set_keyboard_handler(crate::drivers::ps2::on_irq) {
            fatal(e);
        }
        if let Err(e) = interrupts::set_mouse_handler(crate::drivers::ps2::on_mouse_irq) {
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
    }

    /// Development self-tests (only compiled with `--features selftest`).
    /// They run with interrupts enabled once all subsystems are initialised,
    /// before the user program starts consuming time and events.
    fn run_selftests(&mut self) {
        cpu::sti();
        selftest!(crate::diag::selftest_log());
        selftest!(time::selftest());
        selftest!(input::selftest());
        selftest!(interrupts::selftest());
        selftest!(thread::selftest());
        selftest!(thread::selftest_preempt());
        selftest!(crate::sys::selftest());
        selftest!(thread::selftest_stack_and_detach());
        selftest!(thread::selftest_churn_and_stress());
        selftest!(sync::selftest());
        selftest!(device::selftest());
        selftest!(crate::drivers::selftest());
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
        if let Err(e) = crate::drivers::init() {
            fatal(e);
        }

        // Partition table scan over the registered storage devices (stage 6c).
        if let Err(e) = partition::probe_all() {
            fatal(e);
        }

        // FAT32 runtime read/write exercise on the data disk (stage 6d).
        selftest!(fat32::selftest_disk());

        // Runtime filesystem: read-only initramfs root in normal/production
        // boots (FAT32 at `/mnt` when present), FAT32 `/` in explicit disk-ELF
        // test boots, and FAT32/empty `/` fallback when no valid initrd exists.
        let (initrd, corrupt_hint) = (self.initrd_copy, self.initrd_corrupt_hint);
        report!("initrd.check", "{}", self.initrd_check);
        let fat_root = matches!(
            self.boot.post_action,
            boot_abi::POST_ACTION_USER_ELF | boot_abi::POST_ACTION_USER_INIT
        );
        let system = system_info().unwrap_or_else(|e| fatal(e));
        if let Err(e) = runtime::mount(runtime::MountRequest {
            system,
            initrd,
            corrupt_hint,
            fat_root,
        }) {
            kprintln!(Error; "[fs] runtime mount failed: {}", e);
        }
        selftest!(runtime::selftest_api());
    }

    /// No user image is required for the recovery and hardware test console.
    fn diagnostics(&self) -> ! {
        let h = heap::stats();
        kprintln!(
            "[memory] heap {}/{} bytes in {} segments, {} allocations, {} DMA buffers",
            h.used_bytes,
            h.total_bytes,
            h.segments,
            h.alloc_count,
            crate::mm::dma::live_buffers()
        );
        let t = thread::stats();
        kprintln!(
            "[tasks] {} live, {} started, {} exited, {} switches, {} stack bytes",
            t.live,
            t.spawned,
            t.exited,
            t.switches,
            t.stack_bytes_live
        );
        let d = device::stats();
        kprintln!(
            "[devices] {}/{} bound, {} MMIO, {} IO, {} vectors",
            d.bound,
            d.total,
            d.mmio_regions,
            d.io_regions,
            d.vectors_in_use
        );
        let s = crate::task::sync::stats();
        kprintln!(
            "[sync] spin {} mutex {} semaphore {} completion {}",
            s.spin_locks,
            s.mutex_locks,
            s.sem_acquires,
            s.comp_waits
        );
        report!("kernel.ready", "1");
        #[cfg(feature = "selftest")]
        crate::diag::boot_summary(&self.acpi);
        kprintln!("[console] Input diagnostics. Press F1 to replay the boot log.");
        ui::console::diagnostics()
    }
}

/// Timer IRQ hook registered with `arch::interrupts`: advance the monotonic
/// clock, then hand the new tick to the scheduler (wakes sleepers, accounts
/// time slices). Runs in interrupt context with IF=0.
fn on_timer_tick() {
    let now = crate::task::time::advance_tick();
    thread::on_tick(now);
}

/// Only the explicit emulator action opts into running a trusted test disk.
/// Finish all VFS operations before publishing the process or switching CR3.
fn run_disk_elf(init: bool) -> error::Result<()> {
    let path = if init {
        "/BIN/INIT.ELF"
    } else {
        "/BIN/HELLO.ELF"
    };
    let runtime::BoundedFile::Bytes(bytes) =
        runtime::read_bounded(path, snake_user_abi::layout::MAX_USER_IMAGE)?
    else {
        return Err(error::Error::invalid("disk ELF file size or type"));
    };
    report!("user.disk.bytes", "{}", bytes.len());
    // SAFETY: requested via the emulator's trusted test-image action.
    let raw = unsafe {
        crate::sys::run_disk(
            &bytes,
            path,
            init,
            user_output,
            crate::drivers::poll,
            ui::console::geometry(),
        )
    }?;
    report!("user.disk.status", "{}", raw);
    report!("user.disk", "ok");
    Ok(())
}

// Convert hardware facts to public fields at the assembly point. Never expose
// BAR addresses or driver state to the filesystem.
fn system_info() -> error::Result<crate::fs::vfs::info::System> {
    use crate::fs::vfs::info::{Memory, System, Text};
    let (_, b, c, d) = cpu::cpuid(0, 0);
    let mut vendor = [0; 12];
    for (chunk, word) in vendor.as_chunks_mut::<4>().0.iter_mut().zip([b, d, c]) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    for byte in &mut vendor {
        if !byte.is_ascii_graphic() && *byte != b' ' {
            *byte = b'?'
        }
    }
    let mut cpu = Text::default();
    cpu.append(format_args!(
        "Architecture: x86_64\nVendor: {}\n",
        core::str::from_utf8(&vendor).unwrap_or("unknown")
    ))?;
    let mut devices = Vec::new();
    devices
        .try_reserve_exact(device::with_devices(|ds| ds.len()))
        .map_err(|_| error::Error::exhausted("PCI snapshot"))?;
    device::with_devices(|ds| {
        for d in ds {
            devices.push((d.pci, d.vendor, d.device, d.name, d.driver));
        }
    });
    let mut pci = Text::default();
    pci.append(format_args!("BDF VENDOR:DEVICE CLASS DRIVER\n"))?;
    for (addr, vendor, id, name, driver) in devices {
        pci.append(format_args!(
            "{:02x}:{:02x}.{} {vendor:04x}:{id:04x} {name} {}\n",
            addr.bus,
            addr.dev,
            addr.func,
            driver.unwrap_or("-")
        ))?;
    }
    Ok(System {
        cpu: cpu.finish(),
        pci: pci.finish(),
        memory: || {
            let phys = heap::with_phys(|p| p.stats())?;
            let h = heap::stats();
            Some(Memory {
                total_kib: phys.total_pages * (PAGE_SIZE as usize / 1024),
                free_kib: phys.free_pages * (PAGE_SIZE as usize / 1024),
                heap_kib: h.total_bytes / 1024,
                heap_used_kib: h.used_bytes / 1024,
            })
        },
    })
}

fn run_initrd_init(verify: bool) -> error::Result<i32> {
    let path = "/init";
    let runtime::BoundedFile::Bytes(bytes) =
        runtime::read_bounded(path, snake_user_abi::layout::MAX_USER_IMAGE)?
    else {
        return Err(error::Error::invalid("initramfs /init size or type"));
    };
    let argv: &[&[u8]] = if verify {
        &[b"/init", b"verify"]
    } else {
        &[b"/init"]
    };
    // SAFETY: loaded from the verified initramfs root selected by boot policy.
    unsafe {
        crate::sys::run_initrd_init(
            &bytes,
            argv,
            user_output,
            crate::drivers::poll,
            ui::console::geometry(),
        )
    }
}

// COM1 always uses tagged lines. Only the optional COM2 terminal sees raw bytes.
fn user_output(terminal: usize, bytes: &[u8]) {
    static UTF8: crate::arch::sync::IrqLock<[snake_font::Utf8; snake_user_abi::types::TTY_COUNT]> =
        crate::arch::sync::IrqLock::new(
            [const { snake_font::Utf8::new() }; snake_user_abi::types::TTY_COUNT],
        );
    let mut streams = UTF8.lock();
    let stream = &mut streams[terminal];
    if terminal == 0 && serial::raw_user() {
        serial::user_raw(bytes);
    }
    for chunk in bytes.chunks(128) {
        // A bad byte expands to U+FFFD; up to three pending bytes from the
        // previous chunk can each do the same. 3 * (128 + 3) is the worst case.
        let mut buf = [0; 3 * 132];
        let mut used = 0;
        for &b in chunk {
            stream.feed(b, |ch| {
                if !matches!(ch, '\u{80}'..='\u{9f}') {
                    used += ch.encode_utf8(&mut buf[used..]).len()
                }
            });
        }
        if let Ok(text) = core::str::from_utf8(&buf[..used]) {
            render_output(terminal, text)
        }
    }
}
fn render_output(terminal: usize, text: &str) {
    ui::console::tty(terminal, text);
    for line in text.split_terminator(['\r', '\n']) {
        serial::sink(if terminal == 0 { "[user] " } else { "[tty2] " });
        // Never forward terminal control sequences to a host terminal.
        for (i, part) in line.split('\x1b').enumerate() {
            if i != 0 {
                serial::sink("^[");
            }
            serial::sink(part);
        }
        serial::sink("\n");
    }
}
