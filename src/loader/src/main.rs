//! SnakeOS UEFI loader (`BOOTX64.EFI`), written with `uefi-rs`.
//!
//! Responsibilities, in order:
//!   1. find a usable linear graphics mode and remember its framebuffer,
//!   2. read the kernel (`\kernel.elf` from the ESP image on disk boots, or
//!      `/KERNEL.ELF` from the ISO-9660 volume on ISO boots, where the kernel
//!      is stored once; the volume is read through BlockIO with either
//!      2048-byte CD blocks or 512-byte hybrid-disk blocks), strictly
//!      validate it (fixed-address `ET_EXEC`),
//!   3. allocate the kernel's physical range (`AllocateAddress`) and copy it,
//!   4. exit Boot Services (the library implements the spec-mandated
//!      `GetMemoryMap` / `ExitBootServices` retry loop),
//!   5. publish `BootConfig` (video + memory map + kernel info) and jump to the
//!      kernel with `rdi = &BootConfig`, interrupts off.
//!
//! Everything that can print happens before step 4; after it we call no UEFI
//! service and run no panicking code.

#![no_std]
#![no_main]

extern crate alloc;

mod elf;
mod fwcfg;
mod iso9660;

use alloc::vec::Vec;
use boot_abi::{
    BootConfig, MemoryMapInfo, PixelFormat as AbiPixelFormat, VideoConfig, BOOT_ABI_VERSION,
    BOOT_MAGIC, INITRD_MAX_SIZE, KERNEL_BASE,
};
use core::fmt;
use core::ptr;
use uefi::boot::{self, AllocateType, MemoryType};
use uefi::fs::FileSystem;
use uefi::mem::memory_map::MemoryMap;
use uefi::prelude::*;
use uefi::proto::console::gop::{GraphicsOutput, Mode, PixelFormat as GopPixelFormat};
use uefi::table::cfg::ConfigTableEntry;
use uefi::{println, CStr16, CString16};

enum LoaderError {
    Uefi(uefi::Error),
    Fs(uefi::fs::Error),
    Elf(elf::ElfError),
    Iso(iso9660::IsoError),
    Message(&'static str),
}

impl From<uefi::Error> for LoaderError {
    fn from(e: uefi::Error) -> Self {
        Self::Uefi(e)
    }
}

impl From<uefi::fs::Error> for LoaderError {
    fn from(e: uefi::fs::Error) -> Self {
        Self::Fs(e)
    }
}

impl From<elf::ElfError> for LoaderError {
    fn from(e: elf::ElfError) -> Self {
        Self::Elf(e)
    }
}

impl From<iso9660::IsoError> for LoaderError {
    fn from(e: iso9660::IsoError) -> Self {
        Self::Iso(e)
    }
}

impl fmt::Display for LoaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Uefi(e) => write!(f, "UEFI error ({e:?})"),
            Self::Fs(e) => write!(f, "file system error ({e})"),
            Self::Elf(e) => write!(f, "ELF rejected: {}", e.describe()),
            Self::Iso(e) => write!(f, "ISO-9660 error: {}", e.describe()),
            Self::Message(m) => f.write_str(m),
        }
    }
}

#[entry]
fn main() -> Status {
    match run() {
        Ok(()) => Status::ABORTED,
        Err(e) => {
            println!("\r\n[loader] FAILED: {e}");
            println!("[loader] boot aborted, returning to firmware.");
            Status::ABORTED
        }
    }
}

fn run() -> Result<(), LoaderError> {
    println!("[loader] SnakeOS-rs loader (uefi-rs)");
    let _ = boot::set_watchdog_timer(0, 0, None);

    let video = configure_video()?;
    println!(
        "[loader] video: {}x{} stride {} fmt {} fb {:#x} ({} KiB)",
        video.width,
        video.height,
        video.stride,
        format_name(video.format),
        video.framebuffer,
        video.framebuffer_size / 1024
    );

    // --- kernel: read, validate, load -------------------------------------
    let kernel_file = read_kernel_file()?;
    let entry = {
        let image = elf::parse(&kernel_file)?;
        println!(
            "[loader] kernel.elf: {} bytes, entry {:#x} (phys {:#x}), {} segment(s), mem [{:#x}, {:#x}) = {} pages",
            kernel_file.len(),
            image.entry,
            image.phys_entry,
            image.segments.len(),
            image.alloc_start,
            image.alloc_end,
            image.pages()
        );
        for (i, seg) in image.segments.iter().enumerate() {
            println!(
                "[loader]   seg{i}: vaddr {:#x} paddr {:#x} filesz {:#x} memsz {:#x} flags {:#x}",
                seg.vaddr,
                seg.paddr,
                seg.data.len(),
                seg.memsz,
                seg.flags
            );
        }

        let pages = image.pages();
        let alloc = boot::allocate_pages(
            AllocateType::Address(image.alloc_start),
            MemoryType::LOADER_CODE,
            pages,
        )
        .map_err(|e| {
            println!(
                "[loader] hint: AllocateAddress({:#x}, {pages} pages) failed; the range is occupied or too large",
                image.alloc_start
            );
            e
        })?;
        if alloc.as_ptr() as u64 != image.alloc_start {
            return Err(LoaderError::Message(
                "firmware returned a different address than requested",
            ));
        }

        // Zero the whole range first (covers BSS and gaps between segments),
        // then copy the file-backed bytes of every PT_LOAD segment.
        unsafe {
            ptr::write_bytes(alloc.as_ptr(), 0, pages * boot_abi::PAGE_SIZE as usize);
            for seg in &image.segments {
                ptr::copy_nonoverlapping(seg.data.as_ptr(), seg.paddr as *mut u8, seg.data.len());
            }
        }
        image.phys_entry
    };
    drop(kernel_file);

    // --- initrd: optional; absence or load failure never aborts boot --------
    let (initrd_base, initrd_size) = load_initrd();

    let acpi_rsdp = find_acpi_rsdp();
    println!("[loader] acpi rsdp: {acpi_rsdp:#x}");
    // Boot hints come from fw_cfg when the harness provides them; they are
    // carried to the kernel through explicit BootConfig fields.
    let irq_mode = fwcfg::irq_mode();
    let post_action = fwcfg::post_action();
    let ps2_mode = fwcfg::ps2_mode();
    println!(
        "[loader] hints: irq_mode={} post_action={} ps2_mode={}",
        fwcfg::name_irq_mode(irq_mode),
        fwcfg::name_post_action(post_action),
        fwcfg::name_ps2_mode(ps2_mode)
    );

    // --- publish BootConfig (memory map field is filled after exit) -------
    // The kernel's bootstrap page tables only identity-map the first 4 GiB
    // until it has parsed BootConfig, so keep BootConfig in a low page
    // (firmware-loaded images can sit above 4 GiB on large-RAM machines).
    let cfg_mem = boot::allocate_pages(
        AllocateType::MaxAddress(0xFFFF_F000),
        MemoryType::LOADER_DATA,
        1,
    )?;
    let cfg_ptr = cfg_mem.as_ptr().cast::<BootConfig>();
    if cfg_ptr as u64 + core::mem::size_of::<BootConfig>() as u64 > 0x1_0000_0000 {
        return Err(LoaderError::Message(
            "firmware returned a BootConfig page above 4 GiB",
        ));
    }
    unsafe {
        cfg_ptr.write(BootConfig {
            magic: BOOT_MAGIC,
            version: BOOT_ABI_VERSION,
            boot_source: boot_abi::BOOT_SOURCE_UEFI,
            video,
            memory_map: MemoryMapInfo {
                ptr: 0,
                len: 0,
                desc_size: 0,
                desc_version: 0,
            },
            acpi_rsdp,
            kernel_base: KERNEL_BASE,
            kernel_entry: entry,
            irq_mode,
            post_action,
            ps2_mode,
            reserved: 0,
            initrd_base,
            initrd_size,
        });
    }

    // --- hand-off ----------------------------------------------------------
    // The kernel's bootstrap page tables identity-map only the first 4 GiB
    // until it can parse the memory map, so the map buffer handed over must
    // live below 4 GiB. Firmware pool allocations can land above 4 GiB when
    // the machine has more RAM (e.g. -m 5G), so reserve a low buffer now and
    // copy the post-ExitBootServices map into it afterwards.
    let probe = boot::memory_map(MemoryType::LOADER_DATA)?;
    let probe_len = probe.buffer().len();
    let low_pages = (probe_len + 0xFFF) / 0x1000 + 8; // slack for map growth
    let low_map = boot::allocate_pages(
        AllocateType::MaxAddress(0xFFFF_F000),
        MemoryType::LOADER_DATA,
        low_pages,
    )?;
    let low_ptr = low_map.as_ptr() as u64;
    if low_ptr + (low_pages as u64) * 0x1000 > 0x1_0000_0000 {
        return Err(LoaderError::Message(
            "firmware returned a memory map buffer above 4 GiB",
        ));
    }
    println!(
        "[loader] memory map buffer: low copy at {:#x} ({} pages, probe {} bytes)",
        low_ptr, low_pages, probe_len
    );

    println!("[loader] exiting boot services...");
    // SAFETY: no UEFI service is called afterwards. The library fetches the
    // map, calls ExitBootServices and retries on a stale map key (the
    // GetMemoryMap/ExitBootServices dance required by the spec); it never
    // returns on failure (resets the machine instead).
    let map = unsafe { boot::exit_boot_services(Some(MemoryType::LOADER_DATA)) };
    let meta = map.meta();
    let buf = map.buffer();
    let low_cap = low_pages * 0x1000;
    let copy_len = buf.len().min(low_cap);
    let map_info = MemoryMapInfo {
        ptr: low_ptr,
        len: copy_len as u64,
        desc_size: meta.desc_size as u32,
        desc_version: meta.desc_version,
    };

    // From here on: no printing, no allocation, no UEFI calls.
    unsafe {
        ptr::copy_nonoverlapping(buf.as_ptr(), low_map.as_ptr(), copy_len);
        ptr::write(ptr::addr_of_mut!((*cfg_ptr).memory_map), map_info);
        handoff(entry, cfg_ptr as u64);
    }
}

/// Jump to the kernel with `rdi = boot config` and interrupts disabled.
///
/// The kernel entry stub switches to its own stack before calling into Rust,
/// so the firmware stack is never reused after this point. `call` (instead of
/// `jmp`) only exists so that a kernel that wrongly returns lands in the
/// halt loop below instead of executing garbage.
unsafe fn handoff(entry: u64, boot_config: u64) -> ! {
    core::arch::asm!(
        "cli",
        "xor ebp, ebp",
        "call rax",
        "2:",
        "cli",
        "hlt",
        "jmp 2b",
        in("rax") entry,
        in("rdi") boot_config,
        options(noreturn),
    )
}

fn format_name(format: u32) -> &'static str {
    AbiPixelFormat::from_u32(format).map_or("?", |f| f.name())
}

/// Pick the best linear-framebuffer mode and switch to it.
///
/// Selection policy: only 32-bit RGB/BGR linear modes are usable (the kernel
/// cannot decode arbitrary bitmasks). Among those, prefer the largest mode
/// that fits in 1280x1024, otherwise the smallest mode above that cap (a 4K
/// mode would waste a lot of RAM for a back buffer). Never blindly trust
/// `MaxMode - 1`.
fn configure_video() -> Result<VideoConfig, LoaderError> {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>()?;
    let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(handle)?;

    let mut best: Option<(Mode, u64, bool)> = None;
    for mode in gop.modes() {
        let info = mode.info();
        let (w, h) = info.resolution();
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            continue;
        }
        if !matches!(
            info.pixel_format(),
            GopPixelFormat::Rgb | GopPixelFormat::Bgr
        ) {
            continue;
        }
        if info.stride() < w {
            continue;
        }
        let area = (w as u64) * (h as u64);
        let capped = w <= 1280 && h <= 1024;
        let better = match &best {
            None => true,
            Some((_, best_area, best_capped)) => match (capped, *best_capped) {
                (true, false) => true,
                (false, true) => false,
                (true, true) => area > *best_area,
                (false, false) => area < *best_area,
            },
        };
        if better {
            best = Some((mode, area, capped));
        }
    }
    let (mode, _, _) = best.ok_or(LoaderError::Message(
        "no usable RGB/BGR linear graphics mode",
    ))?;
    let (want_w, want_h) = mode.info().resolution();
    println!("[loader] switching graphics mode to {want_w}x{want_h}");
    gop.set_mode(&mode)?;

    // Re-read everything from the *current* mode; the firmware is the source
    // of truth after SetMode.
    let info = gop.current_mode_info();
    let (width, height) = info.resolution();
    let format = match info.pixel_format() {
        GopPixelFormat::Rgb => AbiPixelFormat::Rgb as u32,
        GopPixelFormat::Bgr => AbiPixelFormat::Bgr as u32,
        other => {
            println!("[loader] firmware switched to unsupported format {other:?}");
            return Err(LoaderError::Message("unsupported framebuffer format"));
        }
    };
    let stride = u32::try_from(info.stride())
        .map_err(|_| LoaderError::Message("stride does not fit in u32"))?;
    if (width as u64) > u64::from(stride) {
        return Err(LoaderError::Message("stride smaller than width"));
    }

    let (base, size) = {
        let mut fb = gop.frame_buffer();
        (fb.as_mut_ptr() as u64, fb.size() as u64)
    };
    let needed = u64::from(stride) * (height as u64) * 4;
    if base == 0 || size < needed {
        return Err(LoaderError::Message(
            "framebuffer size does not cover stride * height * 4",
        ));
    }

    Ok(VideoConfig {
        framebuffer: base,
        framebuffer_size: size,
        stride,
        width: u32::try_from(width).map_err(|_| LoaderError::Message("width too large"))?,
        height: u32::try_from(height).map_err(|_| LoaderError::Message("height too large"))?,
        format,
        reserved: 0,
    })
}

/// Read `\kernel.elf` from the volume the loader was started from.
///
/// Disk boots keep the kernel in the FAT volume (ESP); ISO-9660 boots keep it
/// once in the ISO tree (`/KERNEL.ELF`) and the ESP image only holds the
/// loader, so fall back to reading the ISO-9660 volume through BlockIO.
fn read_kernel_file() -> Result<Vec<u8>, LoaderError> {
    match read_esp_kernel() {
        Ok(data) => Ok(data),
        Err(e) => {
            println!(
                "[loader] \\kernel.elf not in the ESP image ({e}); reading /KERNEL.ELF from ISO-9660"
            );
            iso9660::read_kernel_from_iso().map_err(LoaderError::from)
        }
    }
}

fn read_esp_kernel() -> Result<Vec<u8>, LoaderError> {
    read_esp_file("\\kernel.elf")
}

fn read_esp_file(name: &str) -> Result<Vec<u8>, LoaderError> {
    let fs = boot::get_image_file_system(boot::image_handle())?;
    let mut fs = FileSystem::new(fs);
    let path = CString16::try_from(name)
        .map_err(|_| LoaderError::Message("static path is not valid UCS-2"))?;
    let path: &CStr16 = path.as_ref();
    let data = fs.read(path)?;
    if data.is_empty() {
        return Err(LoaderError::Message("ESP file is empty"));
    }
    Ok(data)
}

/// Read `initrd.img` from the ESP (FAT boots) or `/INITRD.IMG` from the
/// ISO-9660 volume (CD boots) and copy it into `EFI_LOADER_DATA` pages below
/// 4 GiB. The pages stay reserved for the whole kernel lifetime (the frame
/// allocator only takes `EFI_CONVENTIONAL_MEMORY`), so the kernel can borrow
/// the archive in place. Returns `(0, 0)` when absent, oversized or on error
/// so the kernel's recovery path can mount a fallback root.
fn load_initrd() -> (u64, u64) {
    let data = match read_esp_file("\\initrd.img") {
        Ok(data) => data,
        Err(e) => {
            println!("[loader] \\initrd.img not in ESP ({e}); trying /INITRD.IMG on ISO-9660");
            match iso9660::read_initrd_from_iso() {
                Ok(data) => data,
                Err(iso_err) => {
                    println!(
                        "[loader] initrd unavailable ({}); continuing without initrd",
                        iso_err.describe()
                    );
                    return (0, 0);
                }
            }
        }
    };
    if data.is_empty() || data.len() as u64 > INITRD_MAX_SIZE {
        println!(
            "[loader] initrd size {} rejected; continuing without initrd",
            data.len()
        );
        return (0, 0);
    }
    let pages = (data.len() + boot_abi::PAGE_SIZE as usize - 1) / boot_abi::PAGE_SIZE as usize;
    let alloc = match boot::allocate_pages(
        AllocateType::MaxAddress(0xFFFF_F000),
        MemoryType::LOADER_DATA,
        pages,
    ) {
        Ok(ptr) => ptr,
        Err(e) => {
            println!("[loader] initrd page allocation failed ({e}); continuing without initrd");
            return (0, 0);
        }
    };
    let base = alloc.as_ptr() as u64;
    unsafe {
        ptr::write_bytes(alloc.as_ptr(), 0, pages * boot_abi::PAGE_SIZE as usize);
        ptr::copy_nonoverlapping(data.as_ptr(), alloc.as_ptr(), data.len());
    }
    println!(
        "[loader] initrd loaded: {} bytes at {base:#x} ({pages} pages)",
        data.len()
    );
    (base, data.len() as u64)
}

/// Find the ACPI RSDP through the configuration table (ACPI 2.0 first, then
/// the 1.0 entry). Returns 0 if the firmware published neither.
fn find_acpi_rsdp() -> u64 {
    uefi::system::with_config_table(|entries| {
        let mut acpi1 = 0u64;
        for entry in entries {
            if entry.guid == ConfigTableEntry::ACPI2_GUID {
                return entry.address as u64;
            }
            if entry.guid == ConfigTableEntry::ACPI_GUID {
                acpi1 = entry.address as u64;
            }
        }
        acpi1
    })
}
