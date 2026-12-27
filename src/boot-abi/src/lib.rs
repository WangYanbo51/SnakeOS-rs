//! Boot ABI shared by the UEFI loader (`snake-loader`) and the bare-metal
//! kernel (`snake-kernel`).
//!
//! Both sides are compiled from this single crate, so the hand-off structure is
//! defined exactly once: no hand-synced C header, no `#pragma pack` surprises.
//! Every type is `#[repr(C)]` with explicit padding, and every multi-byte field
//! is little-endian (both sides are x86-64).

#![no_std]

/// Magic value at the start of [`BootConfig`] (`"SNKABI01"` little-endian).
pub const BOOT_MAGIC: u64 = u64::from_le_bytes(*b"SNKABI01");
/// ABI revision. Bump on any layout change.
///
/// v3: appended `irq_mode` and `post_action` (boot-time harness hints become
/// explicit BootConfig fields instead of kernel I/O port probes).
/// v4: appended `ps2_mode` (harness hint to simulate a machine without PS/2).
/// v5: appended `initrd_base` and `initrd_size` (0/0 when no initrd was loaded).
pub const BOOT_ABI_VERSION: u32 = 5;

/// [`BootConfig::boot_source`] value: started through the UEFI loader.
pub const BOOT_SOURCE_UEFI: u32 = 0;
/// [`BootConfig::boot_source`] value: started through the legacy BIOS loader
/// (VBE framebuffer + E820 memory map, converted to UEFI descriptors).
pub const BOOT_SOURCE_BIOS: u32 = 1;

/// [`BootConfig::irq_mode`] value: choose the interrupt backend automatically
/// (APIC when CPUID + ACPI MADT advertise it, otherwise legacy PIC/PIT).
pub const IRQ_MODE_AUTO: u32 = 0;
/// [`BootConfig::irq_mode`] value: force the legacy PIC/PIT backend.
pub const IRQ_MODE_LEGACY: u32 = 1;
/// [`BootConfig::irq_mode`] value: force the APIC backend (boot fails if
/// unavailable instead of silently falling back).
pub const IRQ_MODE_APIC: u32 = 2;

/// [`BootConfig::post_action`] value: no post-init action.
pub const POST_ACTION_NONE: u32 = 0;
/// [`BootConfig::post_action`] value: ACPI power off after init.
pub const POST_ACTION_POWEROFF: u32 = 1;
/// [`BootConfig::post_action`] value: ACPI reset after init.
pub const POST_ACTION_REBOOT: u32 = 2;
/// Explicit QEMU request to run a trusted ELF from a disposable data disk.
pub const POST_ACTION_USER_ELF: u32 = 3;
/// Run a trusted disk init as PID 1 and power off on termination.
pub const POST_ACTION_USER_INIT: u32 = 4;
/// Run the resident initramfs `/init` (PID 1) in verification mode and power off.
pub const POST_ACTION_INITRD_SHELL: u32 = 5;

/// [`BootConfig::ps2_mode`] value: initialise the 8042 PS/2 controller and
/// route IRQ1/IRQ12 as usual.
pub const PS2_MODE_AUTO: u32 = 0;
/// [`BootConfig::ps2_mode`] value: skip all 8042/PS/2 initialisation and
/// leave IRQ1/IRQ12 unrouted (simulates a machine without PS/2 devices).
pub const PS2_MODE_NONE: u32 = 1;

/// [`BootConfig::flags`] bit: mirror user stdout/stderr to COM2 as raw TTY
/// bytes (native ANSI escapes, no `[user]` line tags) in addition to tagged COM1 log
/// lines. Interactive host terminals opt in via fw_cfg `opt/snakeos/serial=raw`.
pub const BOOT_FLAG_RAW_SERIAL: u32 = 1 << 0;

/// Physical address the kernel is linked at and loaded to (64 MiB).
///
/// The kernel is a non-PIE `ET_EXEC` whose `PT_LOAD` segments live in the
/// higher half: `p_vaddr == p_paddr + PHYS_MAP_BASE`, with `p_paddr` in the
/// low physical range starting here. The loader allocates exactly the physical
/// range with `AllocateAddress`, so no runtime relocation is ever required.
pub const KERNEL_BASE: u64 = 0x0400_0000;
/// Upper bound for the loaded kernel image (32 MiB).
pub const KERNEL_MAX_SIZE: u64 = 0x0200_0000;
/// Upper bound for the optional initramfs image passed by either loader (32 MiB).
pub const INITRD_MAX_SIZE: u64 = 0x0200_0000;
/// Fixed physical load address for initrd in the legacy BIOS stage 2 (128 MiB,
/// well above the kernel at 64 MiB and below 4 GiB). UEFI allocates its own
/// pages below 4 GiB instead. Initrd pages are reported as `EFI_LOADER_DATA`
/// so the kernel frame allocator never reuses them.
pub const BIOS_INITRD_BASE: u64 = 0x0800_0000;
/// UEFI page size.
pub const PAGE_SIZE: u64 = 0x1000;

/// Base of the kernel's high-half direct map of physical memory:
/// virtual address `PHYS_MAP_BASE + phys` maps physical address `phys`
/// (identity translation, 512 GiB window in PML4 slot 256).
pub const PHYS_MAP_BASE: u64 = 0xFFFF_8000_0000_0000;
/// Virtual address the kernel image is linked at (`PHYS_MAP_BASE + KERNEL_BASE`).
pub const KERNEL_VIRT_BASE: u64 = PHYS_MAP_BASE + KERNEL_BASE;

/// Pixel layout of the linear framebuffer, mirroring
/// `EFI_GRAPHICS_OUTPUT_BLT_PIXEL_FORMAT` values.
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PixelFormat {
    /// PixelRedGreenBlueReserved8BitPerColor (bytes R,G,B,X).
    Rgb = 0,
    /// PixelBlueGreenRedReserved8BitPerColor (bytes B,G,R,X).
    Bgr = 1,
    /// Custom bitmask layout; not supported by the kernel.
    Bitmask = 2,
    /// Blt-only mode; no linear framebuffer.
    BltOnly = 3,
}

impl PixelFormat {
    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Rgb),
            1 => Some(Self::Bgr),
            2 => Some(Self::Bitmask),
            3 => Some(Self::BltOnly),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Rgb => "RGBX",
            Self::Bgr => "BGRX",
            Self::Bitmask => "bitmask",
            Self::BltOnly => "blt-only",
        }
    }
}

/// Description of the linear framebuffer handed to the kernel.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VideoConfig {
    /// Physical base address of the framebuffer.
    pub framebuffer: u64,
    /// Size of the framebuffer in bytes.
    pub framebuffer_size: u64,
    /// Pixels per scanline (stride), in pixels, not bytes.
    pub stride: u32,
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// One of the [`PixelFormat`] discriminants.
    pub format: u32,
    /// Explicit padding; must be zero.
    pub reserved: u32,
}

/// Location and shape of the UEFI memory map buffer.
///
/// `ptr` points to `len` bytes of firmware memory (allocated as
/// `EfiLoaderData`); it stays valid after `ExitBootServices`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MemoryMapInfo {
    pub ptr: u64,
    pub len: u64,
    /// Size of one descriptor in the buffer; may exceed
    /// `size_of::<EfiMemoryDescriptor>()`.
    pub desc_size: u32,
    /// UEFI descriptor version.
    pub desc_version: u32,
}

/// Structure the loader passes to the kernel in `rdi`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct BootConfig {
    pub magic: u64,
    pub version: u32,
    /// One of [`BOOT_SOURCE_UEFI`] / [`BOOT_SOURCE_BIOS`]; purely informational
    /// (the kernel is booted identically either way).
    pub boot_source: u32,
    pub video: VideoConfig,
    pub memory_map: MemoryMapInfo,
    /// ACPI RSDP physical address, or 0 if the firmware did not publish one.
    pub acpi_rsdp: u64,
    /// Physical address the kernel image was loaded to (== [`KERNEL_BASE`]).
    pub kernel_base: u64,
    /// Physical address of the kernel's `_start` entry point.
    pub kernel_entry: u64,
    /// One of [`IRQ_MODE_AUTO`] / [`IRQ_MODE_LEGACY`] / [`IRQ_MODE_APIC`].
    pub irq_mode: u32,
    /// One of [`POST_ACTION_NONE`] / [`POST_ACTION_POWEROFF`] /
    /// [`POST_ACTION_REBOOT`] / [`POST_ACTION_USER_ELF`] /
    /// [`POST_ACTION_USER_INIT`] / [`POST_ACTION_INITRD_SHELL`].
    pub post_action: u32,
    /// One of [`PS2_MODE_AUTO`] / [`PS2_MODE_NONE`].
    pub ps2_mode: u32,
    /// Bitmask of `BOOT_FLAG_*`; 0 = default behaviour. Previously explicit
    /// zero padding, so offset and total size are unchanged.
    pub flags: u32,
    /// Physical base of the initramfs loaded by the loader below 4 GiB and
    /// typed `EFI_LOADER_DATA` (never reused by the frame allocator).
    /// `0` when no initrd was found or loaded.
    pub initrd_base: u64,
    /// Byte length of the initramfs (`0` when absent; `<= INITRD_MAX_SIZE`).
    pub initrd_size: u64,
}

/// Compile-time guard: the BIOS boot loader (`src/bios/src/lib.rs`) writes this
/// struct with hard-coded offsets, so any layout drift must fail the build.
const _: () = {
    assert!(core::mem::offset_of!(BootConfig, boot_source) == 12);
    assert!(core::mem::offset_of!(BootConfig, video) == 16);
    assert!(core::mem::offset_of!(BootConfig, memory_map) == 56);
    assert!(core::mem::offset_of!(BootConfig, acpi_rsdp) == 80);
    assert!(core::mem::offset_of!(BootConfig, kernel_base) == 88);
    assert!(core::mem::offset_of!(BootConfig, kernel_entry) == 96);
    assert!(core::mem::offset_of!(BootConfig, irq_mode) == 104);
    assert!(core::mem::offset_of!(BootConfig, post_action) == 108);
    assert!(core::mem::offset_of!(BootConfig, ps2_mode) == 112);
    assert!(core::mem::offset_of!(BootConfig, flags) == 116);
    assert!(core::mem::offset_of!(BootConfig, initrd_base) == 120);
    assert!(core::mem::offset_of!(BootConfig, initrd_size) == 128);
    assert!(core::mem::size_of::<BootConfig>() == 136);
};

/// UEFI `EFI_MEMORY_DESCRIPTOR` as returned by `GetMemoryMap`.
///
/// Matches the firmware's 40-byte descriptor on x86-64.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EfiMemoryDescriptor {
    pub ty: u32,
    pub pad: u32,
    pub phys_start: u64,
    pub virt_start: u64,
    pub page_count: u64,
    pub attributes: u64,
}

impl EfiMemoryDescriptor {
    /// One past the last physical byte covered by this descriptor.
    pub const fn end(&self) -> u64 {
        self.phys_start
            .wrapping_add(self.page_count.wrapping_mul(PAGE_SIZE))
    }

    pub const fn byte_len(&self) -> u64 {
        self.page_count.wrapping_mul(PAGE_SIZE)
    }
}

// UEFI memory types (EFI_MEMORY_TYPE), only the ones the kernel cares about.
pub const EFI_RESERVED_MEMORY_TYPE: u32 = 0;
pub const EFI_LOADER_CODE: u32 = 1;
pub const EFI_LOADER_DATA: u32 = 2;
pub const EFI_BOOT_SERVICES_CODE: u32 = 3;
pub const EFI_BOOT_SERVICES_DATA: u32 = 4;
pub const EFI_RUNTIME_SERVICES_CODE: u32 = 5;
pub const EFI_RUNTIME_SERVICES_DATA: u32 = 6;
pub const EFI_CONVENTIONAL_MEMORY: u32 = 7;
pub const EFI_UNUSABLE_MEMORY: u32 = 8;
pub const EFI_ACPI_RECLAIM_MEMORY: u32 = 9;
pub const EFI_ACPI_MEMORY_NVS: u32 = 10;
pub const EFI_MEMORY_MAPPED_IO: u32 = 11;
pub const EFI_MEMORY_MAPPED_IO_PORT_SPACE: u32 = 12;
pub const EFI_PAL_CODE: u32 = 13;
pub const EFI_PERSISTENT_MEMORY: u32 = 14;

/// Human readable name for a UEFI memory type; used in kernel diagnostics.
pub const fn memory_type_name(ty: u32) -> &'static str {
    match ty {
        EFI_RESERVED_MEMORY_TYPE => "Reserved",
        EFI_LOADER_CODE => "LoaderCode",
        EFI_LOADER_DATA => "LoaderData",
        EFI_BOOT_SERVICES_CODE => "BootServicesCode",
        EFI_BOOT_SERVICES_DATA => "BootServicesData",
        EFI_RUNTIME_SERVICES_CODE => "RuntimeServicesCode",
        EFI_RUNTIME_SERVICES_DATA => "RuntimeServicesData",
        EFI_CONVENTIONAL_MEMORY => "Conventional",
        EFI_UNUSABLE_MEMORY => "Unusable",
        EFI_ACPI_RECLAIM_MEMORY => "AcpiReclaim",
        EFI_ACPI_MEMORY_NVS => "AcpiNvs",
        EFI_MEMORY_MAPPED_IO => "Mmio",
        EFI_MEMORY_MAPPED_IO_PORT_SPACE => "MmioPort",
        EFI_PAL_CODE => "Pal",
        EFI_PERSISTENT_MEMORY => "Persistent",
        _ => "Unknown",
    }
}

/// Iterator over the descriptors inside a raw UEFI memory map buffer.
///
/// The firmware may make `desc_size` larger than the 40-byte struct we
/// understand; the extra bytes are skipped. All reads are bounds-checked and
/// done byte-wise, so a truncated or oversized `desc_size` can never cause an
/// out-of-bounds or misaligned access.
#[derive(Clone)]
pub struct MemoryIterator<'a> {
    buf: &'a [u8],
    desc_size: usize,
    offset: usize,
}

impl<'a> Iterator for MemoryIterator<'a> {
    type Item = EfiMemoryDescriptor;

    fn next(&mut self) -> Option<Self::Item> {
        const SIZE: usize = core::mem::size_of::<EfiMemoryDescriptor>();
        if self.desc_size < SIZE {
            return None;
        }
        let end = self.offset.checked_add(self.desc_size)?;
        if end > self.buf.len() {
            return None;
        }
        let d = &self.buf[self.offset..self.offset + SIZE];
        let desc = EfiMemoryDescriptor {
            ty: u32::from_le_bytes([d[0], d[1], d[2], d[3]]),
            pad: u32::from_le_bytes([d[4], d[5], d[6], d[7]]),
            phys_start: u64::from_le_bytes([d[8], d[9], d[10], d[11], d[12], d[13], d[14], d[15]]),
            virt_start: u64::from_le_bytes([
                d[16], d[17], d[18], d[19], d[20], d[21], d[22], d[23],
            ]),
            page_count: u64::from_le_bytes([
                d[24], d[25], d[26], d[27], d[28], d[29], d[30], d[31],
            ]),
            attributes: u64::from_le_bytes([
                d[32], d[33], d[34], d[35], d[36], d[37], d[38], d[39],
            ]),
        };
        self.offset = end;
        Some(desc)
    }
}

impl MemoryMapInfo {
    /// View the memory map as descriptors.
    ///
    /// # Safety
    /// `ptr`/`len` must describe the live memory-map buffer handed over by the
    /// loader and remain valid for the returned lifetime.
    pub unsafe fn descriptors(&self) -> MemoryIterator<'_> {
        if self.ptr == 0 {
            return MemoryIterator {
                buf: &[],
                desc_size: 0,
                offset: 0,
            };
        }
        let buf = unsafe {
            core::slice::from_raw_parts(
                self.ptr as *const u8,
                usize::try_from(self.len).unwrap_or(0),
            )
        };
        MemoryIterator {
            buf,
            desc_size: self.desc_size as usize,
            offset: 0,
        }
    }
}
