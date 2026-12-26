//! SnakeOS-rs BIOS stage 2: real-mode setup, then 32-bit and 64-bit trampoline.
//!
//! Built as the El Torito no-emulation boot image (BIOSBOOT.IMG). It is
//! entered in one of two ways:
//!   * CD-ROM boot: the BIOS loads it at 0x0800:0000 (linear 0x8000) and
//!     INT 13h reads use 2048-byte sectors;
//!   * hybrid disk/USB boot: `src/bios/mbr/src/lib.rs` (the ISO's first 512 bytes) reads
//!     it from its fixed 512-byte LBA to 0x0000:0x8000 and jumps to it; INT 13h
//!     reads use 512-byte sectors.
//!
//! It performs the same job as the UEFI loader, using only BIOS services and
//! its own page tables:
//!
//!   1. real mode: serial init, A20, E820 memory map, ACPI RSDP scan,
//!      VBE 32-bpp linear framebuffer selection, probe the boot medium
//!      (CD 2048-byte sectors or disk 512-byte sectors), locate `/KERNEL.ELF`
//!      in the ISO-9660 volume (primary volume descriptor at ISO block 16),
//!      stream its PT_LOAD segments to high memory through a 64 KiB bounce
//!      buffer (INT 13h extended reads + 32-bit protected-mode copies) and
//!      zero BSS,
//!   2. 32-bit protected mode: build identity page tables for the first 4 GiB
//!      with 2 MiB pages, enable PAE + LME + paging,
//!   3. 64-bit long mode: convert the E820 map into UEFI-style
//!      `EFI_MEMORY_DESCRIPTOR`s (carving the kernel image out as LoaderCode),
//!      fill `BootConfig` at 0x6000, and call the kernel entry with
//!      `rdi = &BootConfig`, interrupts off.
//!
//! Memory map used while booting (all below 1 MiB, identity mapped):
//!   0x5000 VBE controller info      0x5200 VBE mode info
//!   0x5400 E820 entries (24 B each) 0x6000 BootConfig
//!   0x8000 stage 2                  0x18000 program header copy
//!   0x20000 bounce buffer (64 KiB)  0x90000 page tables (24 KiB)
//!   0x96000 UEFI-format memory map  0x9F000 64-bit stack top
//!
//! The kernel is not stored in the boot image: it is read from the ISO-9660
//! filesystem at run time (the same single copy UEFI reads), so the kernel
//! size is no longer limited by low-memory staging. Only the ELF header and
//! program headers must fit in the first 2048-byte ISO block (the copy of the
//! table at 0x18000 holds up to that block); segments are streamed in chunks
//! through the bounce buffer. The 64-bit stack keeps 4 KiB of headroom below
//! 0x9F000. All ISO-9660 block numbers are 2048-byte units; `iso_read`
//! translates them to the device's sector size.

#![no_std]
// Boot-assembly constants are referenced from `global_asm!` strings, which
// rustc's dead-code analysis cannot see.
#![allow(dead_code)]

use core::arch::global_asm;
use core::mem::{offset_of, size_of};

use boot_abi::{
    BootConfig, BIOS_INITRD_BASE, BOOT_ABI_VERSION, BOOT_FLAG_RAW_SERIAL, BOOT_MAGIC,
    BOOT_SOURCE_BIOS, INITRD_MAX_SIZE, IRQ_MODE_AUTO, KERNEL_BASE, PHYS_MAP_BASE, POST_ACTION_NONE,
    PS2_MODE_AUTO,
};

// The asm below receives these as `const` operands, so changing boot-abi
// without updating the stage2 layout fails to compile (no hand-synced drift).
const BOOTCFG_QWORDS: u32 = (size_of::<BootConfig>() / 8) as u32;
const ABI_MAGIC: u64 = BOOT_MAGIC;
const ABI_VERSION: u32 = BOOT_ABI_VERSION;
const SOURCE_BIOS: u32 = BOOT_SOURCE_BIOS;
const OFF_MAGIC: u32 = offset_of!(BootConfig, magic) as u32;
const OFF_VERSION: u32 = offset_of!(BootConfig, version) as u32;
const OFF_SOURCE: u32 = offset_of!(BootConfig, boot_source) as u32;
const OFF_VIDEO_FB: u32 =
    (offset_of!(BootConfig, video) + offset_of!(boot_abi::VideoConfig, framebuffer)) as u32;
const OFF_VIDEO_SIZE: u32 =
    (offset_of!(BootConfig, video) + offset_of!(boot_abi::VideoConfig, framebuffer_size)) as u32;
const OFF_VIDEO_STRIDE: u32 =
    (offset_of!(BootConfig, video) + offset_of!(boot_abi::VideoConfig, stride)) as u32;
const OFF_VIDEO_WIDTH: u32 =
    (offset_of!(BootConfig, video) + offset_of!(boot_abi::VideoConfig, width)) as u32;
const OFF_VIDEO_HEIGHT: u32 =
    (offset_of!(BootConfig, video) + offset_of!(boot_abi::VideoConfig, height)) as u32;
const OFF_VIDEO_FORMAT: u32 =
    (offset_of!(BootConfig, video) + offset_of!(boot_abi::VideoConfig, format)) as u32;
const OFF_MM_PTR: u32 =
    (offset_of!(BootConfig, memory_map) + offset_of!(boot_abi::MemoryMapInfo, ptr)) as u32;
const OFF_MM_DESC_SIZE: u32 =
    (offset_of!(BootConfig, memory_map) + offset_of!(boot_abi::MemoryMapInfo, desc_size)) as u32;
const OFF_MM_DESC_VERSION: u32 =
    (offset_of!(BootConfig, memory_map) + offset_of!(boot_abi::MemoryMapInfo, desc_version)) as u32;
const OFF_ACPI_RSDP: u32 = offset_of!(BootConfig, acpi_rsdp) as u32;
const OFF_KERNEL_BASE: u32 = offset_of!(BootConfig, kernel_base) as u32;
const OFF_KERNEL_ENTRY: u32 = offset_of!(BootConfig, kernel_entry) as u32;
const OFF_IRQ_MODE: u32 = offset_of!(BootConfig, irq_mode) as u32;
const OFF_POST_ACTION: u32 = offset_of!(BootConfig, post_action) as u32;
const OFF_PS2_MODE: u32 = offset_of!(BootConfig, ps2_mode) as u32;
const OFF_FLAGS: u32 = offset_of!(BootConfig, flags) as u32;
const OFF_INITRD_BASE: u32 = offset_of!(BootConfig, initrd_base) as u32;
const OFF_INITRD_SIZE: u32 = offset_of!(BootConfig, initrd_size) as u32;
const ABI_KERNEL_BASE: u64 = KERNEL_BASE;
const ABI_PHYS_MAP_BASE: u64 = PHYS_MAP_BASE;
const BIOS_INITRD_BASE_U32: u32 = BIOS_INITRD_BASE as u32;
const INITRD_MAX_SIZE_U32: u32 = INITRD_MAX_SIZE as u32;
// Sanity: the asm defaults above must stay in sync with the ABI constants.
const _: () = {
    assert!(IRQ_MODE_AUTO == 0);
    assert!(POST_ACTION_NONE == 0);
    assert!(PS2_MODE_AUTO == 0);
    assert!(OFF_IRQ_MODE == 104);
    assert!(OFF_POST_ACTION == 108);
    assert!(OFF_PS2_MODE == 112);
    assert!(OFF_FLAGS == 116);
    assert!(BOOT_FLAG_RAW_SERIAL == 1);
    assert!(OFF_INITRD_BASE == 120);
    assert!(OFF_INITRD_SIZE == 128);
    assert!(size_of::<BootConfig>() == 136);
};

global_asm!(
    r#"
    .section .stage2, "ax"

# ===========================================================================
# 16-bit real mode
# ===========================================================================
    .code16
    .global stage2_entry
stage2_entry:
    # El Torito no-emulation enters at 0x0800:0000 (CS=0x0800); normalize CS
    # to 0 with an absolute far jump to the linked address (this also works if
    # firmware enters at 0x0000:0x8000).
    .byte 0xEA
    .word stage2_rm
    .word 0x0000
stage2_rm:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7C00
    cld
    sti
    mov byte ptr [boot_drive], dl

    call serial_init
    mov si, offset msg_boot
    call puts

    call enable_a20
    call read_fwcfg_hints
    call collect_e820
    mov si, offset msg_e820
    call puts
    call find_rsdp
    call setup_vbe
    call load_kernel_elf
    call load_initrd

    mov si, offset msg_pm
    call puts
    cli
    lgdt [gdt_desc]
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    .byte 0x66, 0xEA
    .long pm32_entry
    .word 0x08

halt:
    cli
    hlt
    jmp halt

# ---------------------------------------------------------------------------
# serial + console helpers
# ---------------------------------------------------------------------------
serial_init:
    mov dx, 0x3F9
    xor al, al
    out dx, al
    mov dx, 0x3FB
    mov al, 0x80
    out dx, al
    mov dx, 0x3F8
    mov al, 1
    out dx, al
    mov dx, 0x3F9
    xor al, al
    out dx, al
    mov dx, 0x3FB
    mov al, 0x03
    out dx, al
    mov dx, 0x3FA
    mov al, 0xC7
    out dx, al
    mov dx, 0x3FC
    mov al, 0x0B
    out dx, al
    ret

serial_putc:
    push ax
    push dx
    mov ah, al
    mov dx, 0x3FD
.Lsp_wait:
    in al, dx
    test al, 0x20
    jz .Lsp_wait
    mov dx, 0x3F8
    mov al, ah
    out dx, al
    pop dx
    pop ax
    ret

# SI = NUL-terminated string; writes to COM1 and the BIOS console
puts:
    push ax
    push bx
    push si
    push dx
.Lp_next:
    lodsb
    test al, al
    jz .Lp_done
    call serial_putc
    mov ah, 0x0E
    mov bx, 0x0007
    int 0x10
    jmp .Lp_next
.Lp_done:
    pop dx
    pop si
    pop bx
    pop ax
    ret

# ---------------------------------------------------------------------------
# A20 gate
# ---------------------------------------------------------------------------
enable_a20:
    mov ax, 0x2401
    int 0x15
    in al, 0x92
    or al, 2
    and al, 0xFE
    out 0x92, al
    ret

# ---------------------------------------------------------------------------
# E820 memory map -> 0x5400 (up to 64 entries, 24 bytes each)
# ---------------------------------------------------------------------------
collect_e820:
    pushad
    xor ax, ax
    mov es, ax
    mov di, 0x5400
    xor ebx, ebx
    xor bp, bp
.L820_loop:
    mov eax, 0xE820
    mov ecx, 24
    mov edx, 0x534D4150
    mov dword ptr es:[di + 20], 1
    int 0x15
    jc .L820_done
    cmp eax, 0x534D4150
    jne .L820_done
    cmp ecx, 20
    jb .L820_skip
    mov eax, dword ptr es:[di + 8]
    or eax, dword ptr es:[di + 12]
    jz .L820_skip
    add di, 24
    inc bp
    cmp bp, 64
    jae .L820_done
.L820_skip:
    test ebx, ebx
    jnz .L820_loop
.L820_done:
    mov word ptr [e820_count], bp
    popad
    ret

# ---------------------------------------------------------------------------
# ACPI RSDP scan (EBDA then 0xE0000..0xFFFFF), 16-byte aligned
# ---------------------------------------------------------------------------
find_rsdp:
    pushad
    mov dword ptr [acpi_rsdp], 0
    mov dword ptr [acpi_rsdp + 4], 0
    mov ax, word ptr [0x40E]
    test ax, ax
    jz .Lrsdp_rom
    mov es, ax
    xor di, di
    mov cx, 0x3E
    call scan_rsdp_seg
    test eax, eax
    jnz .Lrsdp_found
.Lrsdp_rom:
    mov ax, 0xE000
    mov es, ax
    xor di, di
    mov cx, 0xFF0
    call scan_rsdp_seg
    test eax, eax
    jnz .Lrsdp_found
    mov ax, 0xF000
    mov es, ax
    xor di, di
    mov cx, 0xFF0
    call scan_rsdp_seg
    test eax, eax
    jz .Lrsdp_done
.Lrsdp_found:
    mov dword ptr [acpi_rsdp], eax
    mov dword ptr [acpi_rsdp + 4], 0
.Lrsdp_done:
    xor ax, ax
    mov es, ax
    popad
    ret

# ES = segment, DI = offset, CX = number of 16-byte slots.
# Returns EAX = linear address of the RSDP, or 0.
scan_rsdp_seg:
    push ebx
    push edx
    push esi
    push edi
.Lrsdp_scan:
    test cx, cx
    jz .Lrsdp_none
    cmp dword ptr es:[di], 0x20445352
    jne .Lrsdp_next
    cmp dword ptr es:[di + 4], 0x20525450
    jne .Lrsdp_next
    xor eax, eax
    xor bx, bx
.Lrsdp_sum:
    movzx edx, byte ptr es:[di + bx]
    add eax, edx
    inc bx
    cmp bx, 20
    jb .Lrsdp_sum
    test al, al
    jnz .Lrsdp_next
    mov ax, es
    movzx eax, ax
    shl eax, 4
    movzx edx, di
    add eax, edx
    jmp .Lrsdp_ret
.Lrsdp_next:
    add di, 16
    dec cx
    jmp .Lrsdp_scan
.Lrsdp_none:
    xor eax, eax
.Lrsdp_ret:
    pop edi
    pop esi
    pop edx
    pop ebx
    ret

# ---------------------------------------------------------------------------
# VBE: pick the largest 32-bpp linear mode <= 1280x1024 and set it
# ---------------------------------------------------------------------------
setup_vbe:
    pushad
    mov di, 0x5000
    mov cx, 256
    xor ax, ax
    rep stosw
    mov dword ptr [0x5000], 0x32454256
    mov ax, 0x4F00
    mov di, 0x5000
    int 0x10
    cmp ax, 0x004F
    jne .Lvbe_fail
    cmp dword ptr [0x5000], 0x41534556
    jne .Lvbe_fail

    mov ax, word ptr [0x500E]
    mov word ptr [mode_ptr], ax
    mov ax, word ptr [0x5010]
    mov word ptr [mode_list_seg], ax
    mov word ptr [best_mode], 0xFFFF
    mov dword ptr [best_score], 0

.Lvbe_loop:
    mov ax, word ptr [mode_list_seg]
    mov es, ax
    mov bx, word ptr [mode_ptr]
    mov ax, word ptr es:[bx]
    cmp ax, 0xFFFF
    je .Lvbe_done
    mov word ptr [cur_mode], ax

    xor ax, ax
    mov es, ax
    mov di, 0x5200
    mov cx, word ptr [cur_mode]
    mov ax, 0x4F01
    int 0x10
    cmp ax, 0x004F
    jne .Lvbe_next

    mov ax, word ptr [0x5200]
    and ax, 0x0099
    cmp ax, 0x0099
    jne .Lvbe_next
    cmp byte ptr [0x5219], 32
    jne .Lvbe_next
    cmp byte ptr [0x521B], 6
    jne .Lvbe_next

    movzx eax, word ptr [0x5212]
    movzx edx, word ptr [0x5214]
    test eax, eax
    jz .Lvbe_next
    test edx, edx
    jz .Lvbe_next
    cmp eax, 1280
    ja .Lvbe_next
    cmp edx, 1024
    ja .Lvbe_next
    mov ecx, eax
    imul ecx, edx
    cmp ecx, dword ptr [best_score]
    jbe .Lvbe_next
    mov esi, dword ptr [0x5228]
    test esi, esi
    jz .Lvbe_next
    movzx edi, word ptr [0x5210]
    shr edi, 2
    cmp edi, eax
    jb .Lvbe_next
    cmp edi, 16384
    ja .Lvbe_next

    mov ax, word ptr [cur_mode]
    mov word ptr [best_mode], ax
    mov dword ptr [best_score], ecx

.Lvbe_next:
    add word ptr [mode_ptr], 2
    jmp .Lvbe_loop

.Lvbe_done:
    cmp word ptr [best_mode], 0xFFFF
    je .Lvbe_fail
    mov bx, word ptr [best_mode]
    or bx, 0x4000
    mov ax, 0x4F02
    int 0x10
    cmp ax, 0x004F
    jne .Lvbe_fail

    xor ax, ax
    mov es, ax
    mov di, 0x5200
    mov cx, word ptr [best_mode]
    mov ax, 0x4F01
    int 0x10
    cmp ax, 0x004F
    jne .Lvbe_fail

    movzx eax, word ptr [0x5212]
    mov dword ptr [fb_width], eax
    movzx eax, word ptr [0x5214]
    mov dword ptr [fb_height], eax
    movzx eax, word ptr [0x5210]
    shr eax, 2
    mov dword ptr [fb_stride], eax
    mov eax, dword ptr [0x5228]
    mov dword ptr [fb_phys], eax

    movzx eax, byte ptr [0x5220]
    movzx edx, byte ptr [0x5222]
    movzx ecx, byte ptr [0x5224]
    mov dword ptr [fb_format], 1
    cmp eax, 16
    jne .Lvbe_rgb
    cmp edx, 8
    jne .Lvbe_fail
    cmp ecx, 0
    jne .Lvbe_fail
    jmp .Lvbe_size
.Lvbe_rgb:
    cmp eax, 0
    jne .Lvbe_fail
    cmp edx, 8
    jne .Lvbe_fail
    cmp ecx, 16
    jne .Lvbe_fail
    mov dword ptr [fb_format], 0
.Lvbe_size:
    mov eax, dword ptr [fb_stride]
    mov edx, dword ptr [fb_height]
    imul eax, edx
    shl eax, 2
    mov dword ptr [fb_size], eax
    mov si, offset msg_vbe
    call puts
    xor ax, ax
    mov es, ax
    popad
    ret
.Lvbe_fail:
    mov si, offset msg_vbefail
    call puts
    jmp halt

# ---------------------------------------------------------------------------
# Probe the boot medium: CD-ROM (2048-byte sectors, El Torito) first, then a
# 512-byte-sector disk (the hybrid ISO written to a USB stick / hard disk).
# Leaves the primary volume descriptor at 0x20000; halts if neither looks
# like an ISO-9660 volume.
# ---------------------------------------------------------------------------
iso_init:
    pushad
    mov byte ptr [dev_is_disk], 0
    mov word ptr [dev_batch_max], 32
    mov eax, 16
    mov edi, 0x20000
    mov ecx, 1
    call iso_read
    jc .Linit_disk
    mov ax, 0x2000
    mov es, ax
    cmp byte ptr es:[0], 1
    jne .Linit_disk
    cmp dword ptr es:[1], 0x30304443     # "CD00"
    jne .Linit_disk
    cmp byte ptr es:[5], '1'
    jne .Linit_disk
    mov si, offset msg_medium_cd
    call puts
    popad
    clc
    ret
.Linit_disk:
    mov byte ptr [dev_is_disk], 1
    mov word ptr [dev_batch_max], 64
    mov eax, 16
    mov edi, 0x20000
    mov ecx, 1
    call iso_read
    jc .Linit_bad
    mov ax, 0x2000
    mov es, ax
    cmp byte ptr es:[0], 1
    jne .Linit_bad
    cmp dword ptr es:[1], 0x30304443     # "CD00"
    jne .Linit_bad
    cmp byte ptr es:[5], '1'
    jne .Linit_bad
    mov si, offset msg_medium_disk
    call puts
    popad
    clc
    ret
.Linit_bad:
    popad
    stc
    ret

# ---------------------------------------------------------------------------
# ISO-9660 root directory lookup by 10-byte name stored in [lookup_name].
# Uses the 64 KiB bounce buffer at 0x20000 (segment 0x2000). On match sets
# [file_lba] and non-zero [file_size] and returns CF=0; otherwise returns CF=1
# (never halts). The kernel wrapper turns a miss into a fatal error.
# ---------------------------------------------------------------------------
iso_find_kernel:
    mov word ptr [lookup_name], offset str_kernel_iso
    call iso_lookup
    jc .Lfk_fail
    mov eax, dword ptr [file_lba]
    mov dword ptr [kernel_cd_lba], eax
    mov eax, dword ptr [file_size]
    mov dword ptr [kernel_size], eax
    mov si, offset msg_iso
    call puts
    ret
.Lfk_fail:
    mov si, offset msg_isobad
    call puts
    jmp halt

iso_lookup:
    pushad
    call iso_init                        # medium probed, PVD at 0x20000
    jc .Liso_notfound
    mov ax, 0x2000
    mov es, ax
    cmp word ptr es:[128], 2048          # logical block size (both-endian u16)
    jne .Liso_notfound
    cmp byte ptr es:[156], 34            # root directory record length
    jb .Liso_notfound
    mov eax, dword ptr es:[80]           # volume size in 2048-byte blocks
    mov dword ptr [iso_blocks], eax
    mov eax, dword ptr es:[158]          # root extent (LE)
    mov dword ptr [iso_dir_lba], eax
    mov eax, dword ptr es:[166]          # root data length (LE)
    mov dword ptr [iso_dir_size], eax
    test eax, eax
    jz .Liso_notfound
    mov dword ptr [iso_dir_off], 0
.Ldir_sector:
    mov eax, dword ptr [iso_dir_off]
    cmp eax, dword ptr [iso_dir_size]
    jae .Liso_notfound
    shr eax, 11
    add eax, dword ptr [iso_dir_lba]
    jc .Liso_notfound
    cmp eax, dword ptr [iso_blocks]
    jae .Liso_notfound
    mov edi, 0x20000
    mov ecx, 1
    call iso_read
    jc .Liso_notfound
    mov ax, 0x2000
    mov es, ax
    xor bx, bx
.Ldir_rec:
    cmp bx, 2048
    jae .Ldir_next_sector
    movzx eax, byte ptr es:[bx]
    test eax, eax
    jz .Ldir_next_sector
    mov cx, bx
    add cx, ax
    cmp cx, 2048
    ja .Liso_notfound
    cmp ax, 34
    jb .Ldir_next_rec
    mov dl, byte ptr es:[bx + 32]        # identifier length
    cmp dl, 10
    je .Ldir_cmp
    cmp dl, 12
    jne .Ldir_next_rec
    cmp byte ptr es:[bx + 43], ';'
    jne .Ldir_next_rec
    cmp byte ptr es:[bx + 44], '1'
    jne .Ldir_next_rec
.Ldir_cmp:
    # compare 10 bytes against [lookup_name] case-insensitively
    mov si, word ptr [lookup_name]
    lea di, [bx + 33]
    mov cx, 10
.Ldir_cmp_loop:
    mov al, [si]
    inc si
    mov ah, byte ptr es:[di]
    inc di
    cmp ah, 'a'
    jb .Ldir_cmp_up
    cmp ah, 'z'
    ja .Ldir_cmp_up
    sub ah, 0x20
.Ldir_cmp_up:
    cmp al, ah
    jne .Ldir_next_rec
    loop .Ldir_cmp_loop
    test byte ptr es:[bx + 25], 0x02     # skip directories
    jnz .Ldir_next_rec
    mov eax, dword ptr es:[bx + 2]
    mov dword ptr [file_lba], eax
    mov eax, dword ptr es:[bx + 10]
    mov dword ptr [file_size], eax
    test eax, eax
    jz .Liso_notfound
    # Some firmware returns zeroes and success beyond the end of a CD.
    # Validate the inclusive last logical sector before reading any file.
    dec eax
    shr eax, 11
    add eax, dword ptr [file_lba]
    jc .Liso_notfound
    cmp eax, dword ptr [iso_blocks]
    jae .Liso_notfound
    cmp byte ptr [dev_is_disk], 0
    je .Lextent_valid
    cmp eax, 0x3fffffff                 # avoid overflow converting to 512-byte units
    ja .Liso_notfound
.Lextent_valid:
    push ax
    xor ax, ax
    mov es, ax
    pop ax
    popad
    clc
    ret
.Ldir_next_rec:
    movzx eax, byte ptr es:[bx]
    add bx, ax
    jmp .Ldir_rec
.Ldir_next_sector:
    add dword ptr [iso_dir_off], 2048
    jmp .Ldir_sector
.Liso_notfound:
    push ax
    xor ax, ax
    mov es, ax
    pop ax
    popad
    stc
    ret

# ---------------------------------------------------------------------------
# Read kernel.elf from the ISO-9660 volume: parse the ELF header from the
# first ISO block, copy the program header table to 0x18000, then stream each
# PT_LOAD segment through the bounce buffer (0x20000) into high memory.
# ---------------------------------------------------------------------------
load_kernel_elf:
    pushad
    call iso_find_kernel
    mov eax, dword ptr [kernel_cd_lba]
    mov dword ptr [seg_lba], eax
    mov edi, 0x20000
    mov ecx, 1
    call iso_read
    jc disk_err

    mov ax, 0x2000
    mov es, ax
    cmp dword ptr es:[0], 0x464C457F
    jne .Lelf_bad
    cmp byte ptr es:[4], 2
    jne .Lelf_bad
    cmp word ptr es:[0x10], 2
    jne .Lelf_bad
    cmp word ptr es:[0x12], 0x3E
    jne .Lelf_bad

    mov eax, dword ptr es:[0x18]
    mov dword ptr [kernel_entry], eax
    mov eax, dword ptr es:[0x1C]
    mov dword ptr [kernel_entry + 4], eax
    # Higher-half kernel: e_entry == PHYS_MAP_BASE (0xFFFF800000000000) + phys
    cmp eax, 0xFFFF8000
    jne .Lelf_bad

    mov eax, dword ptr es:[0x24]         # high dword of e_phoff
    test eax, eax
    jnz .Lelf_bad
    mov eax, dword ptr es:[0x20]
    mov dword ptr [phoff], eax
    movzx eax, word ptr es:[0x36]
    mov word ptr [phentsize], ax
    movzx eax, word ptr es:[0x38]
    mov word ptr [phnum], ax
    cmp word ptr [phnum], 0
    je .Lelf_bad
    cmp word ptr [phnum], 64
    ja .Lelf_bad
    cmp word ptr [phentsize], 32
    jb .Lelf_bad
    cmp word ptr [phentsize], 1024
    ja .Lelf_bad

    movzx eax, word ptr [phentsize]
    movzx ecx, word ptr [phnum]
    imul eax, ecx
    mov edx, eax
    add eax, dword ptr [phoff]
    cmp eax, 2048
    ja .Lelf_bad

    # copy the program header table from the bounce buffer to 0x18000
    mov cx, dx
    mov si, word ptr [phoff]
    mov dx, ds
    mov ax, 0x2000
    mov ds, ax
    mov ax, 0x1800
    mov es, ax
    xor di, di
    rep movsb
    mov ds, dx
    xor ax, ax
    mov es, ax

    mov dword ptr [max_file_end], 0
    mov dword ptr [kernel_mem_end], 0
    mov word ptr [ph_index], 0
.Lph_loop:
    mov ax, word ptr [ph_index]
    cmp ax, word ptr [phnum]
    jae .Lph_done
    movzx eax, ax
    movzx edx, word ptr [phentsize]
    imul eax, edx
    mov bx, ax
    mov ax, 0x1800
    mov es, ax
    cmp dword ptr es:[bx], 1
    jne .Lph_next
    cmp dword ptr es:[bx + 28], 0       # p_paddr high dword must be 0
    jne .Lelf_bad
    mov eax, dword ptr es:[bx + 8]
    add eax, dword ptr es:[bx + 32]
    cmp eax, dword ptr [max_file_end]
    jbe .Lph_mem
    mov dword ptr [max_file_end], eax
.Lph_mem:
    mov eax, dword ptr es:[bx + 24]
    add eax, dword ptr es:[bx + 40]
    cmp eax, dword ptr [kernel_mem_end]
    jbe .Lph_load
    mov dword ptr [kernel_mem_end], eax
.Lph_load:
    mov eax, dword ptr es:[bx + 8]
    mov dword ptr [seg_off], eax
    mov eax, dword ptr es:[bx + 24]
    mov dword ptr [seg_dst], eax
    mov eax, dword ptr es:[bx + 32]
    mov dword ptr [seg_filesz], eax
    mov eax, dword ptr es:[bx + 40]
    mov dword ptr [seg_memsz], eax
    xor ax, ax
    mov es, ax
    call load_segment
    jc disk_err
.Lph_next:
    inc word ptr [ph_index]
    jmp .Lph_loop
.Lph_done:
    xor ax, ax
    mov es, ax
    mov eax, dword ptr [max_file_end]
    cmp eax, dword ptr [kernel_size]
    ja .Lelf_bad
    mov eax, dword ptr [kernel_mem_end]
    add eax, 0xFFF
    and eax, 0xFFFFF000
    mov dword ptr [kernel_mem_end], eax
    mov si, offset msg_elf
    call puts
    popad
    ret
.Lelf_bad:
    mov si, offset msg_elfbad
    call puts
    jmp halt

# ---------------------------------------------------------------------------
# Stream one PT_LOAD segment: read the file range [seg_off, seg_off+filesz)
# from the ISO in 2048-byte logical blocks into the bounce buffer, copy each chunk
# to seg_dst with high_op, then zero the BSS tail (memsz - filesz).
# ---------------------------------------------------------------------------
load_segment:
    pushad
    mov eax, dword ptr [seg_off]
    mov dword ptr [cur_file_pos], eax
    mov eax, dword ptr [seg_dst]
    mov dword ptr [cur_dst], eax
    mov eax, dword ptr [seg_filesz]
    mov dword ptr [cur_remain], eax
.Lls_loop:
    cmp dword ptr [cur_remain], 0
    je .Lls_zero
    mov eax, dword ptr [cur_file_pos]
    mov edx, eax
    shr eax, 11
    add eax, dword ptr [seg_lba]
    and edx, 2047
    mov ecx, 65536
    sub ecx, edx
    cmp ecx, dword ptr [cur_remain]
    jbe .Lls_want
    mov ecx, dword ptr [cur_remain]
.Lls_want:
    mov dword ptr [cur_want], ecx
    mov dword ptr [cur_insec], edx
    mov ebx, edx
    add ebx, ecx
    add ebx, 2047
    shr ebx, 11
    mov edi, 0x20000
    mov ecx, ebx
    call iso_read
    jc .Lls_failed
    mov esi, dword ptr [cur_insec]
    add esi, 0x20000
    mov edi, dword ptr [cur_dst]
    mov ecx, dword ptr [cur_want]
    mov byte ptr [hop_zero], 0
    call high_op
    mov eax, dword ptr [cur_want]
    add dword ptr [cur_file_pos], eax
    add dword ptr [cur_dst], eax
    sub dword ptr [cur_remain], eax
    jmp .Lls_loop
.Lls_zero:
    mov ecx, dword ptr [seg_memsz]
    sub ecx, dword ptr [seg_filesz]
    jz .Lls_done
    mov edi, dword ptr [cur_dst]
    mov byte ptr [hop_zero], 1
    call high_op
.Lls_done:
    popad
    clc
    ret
.Lls_failed:
    popad
    stc
    ret

# ---------------------------------------------------------------------------
# Optional /INITRD.IMG: stream into physical BIOS_INITRD_BASE (128 MiB) via
# the shared load_segment bounce-buffer reader. Only runs when the size fits
# INITRD_MAX_SIZE, the kernel ends below the destination, and an E820 type-1
# RAM region covers [BIOS_INITRD_BASE, BIOS_INITRD_BASE + size). Failure or a
# missing file leaves initrd_base/initrd_size zero and never halts.
# ---------------------------------------------------------------------------
load_initrd:
    pushad
    mov dword ptr [initrd_base], 0
    mov dword ptr [initrd_base + 4], 0
    mov dword ptr [initrd_size], 0
    mov dword ptr [initrd_size + 4], 0
    mov word ptr [lookup_name], offset str_initrd_iso
    call iso_lookup
    jc .Lird_missing
    mov eax, dword ptr [file_size]
    cmp eax, {INITRD_MAX_SIZE_U32}
    ja .Lird_skip
    cmp dword ptr [kernel_mem_end], {BIOS_INITRD_BASE_U32}
    ja .Lird_skip
    mov edx, eax
    add edx, {BIOS_INITRD_BASE_U32}      # initrd end phys (<= 160 MiB, no overflow)
    mov di, 0x5400
    movzx ecx, word ptr [e820_count]
.Lird_e820_loop:
    test cx, cx
    jz .Lird_skip
    cmp dword ptr [di + 16], 1           # E820 type 1 (usable RAM)
    jne .Lird_e820_next
    cmp dword ptr [di + 4], 0            # region base high dword == 0
    jne .Lird_e820_next
    mov eax, dword ptr [di]
    cmp eax, {BIOS_INITRD_BASE_U32}
    ja .Lird_e820_next
    cmp dword ptr [di + 12], 0
    jne .Lird_ram_ok
    mov ebx, eax
    add ebx, dword ptr [di + 8]
    jc .Lird_ram_ok                      # region runs past 4 GiB -> covers range
    cmp ebx, edx
    jae .Lird_ram_ok
.Lird_e820_next:
    add di, 24
    dec cx
    jmp .Lird_e820_loop
.Lird_ram_ok:
    mov eax, dword ptr [file_lba]
    mov dword ptr [seg_lba], eax
    mov dword ptr [seg_off], 0
    mov dword ptr [seg_dst], {BIOS_INITRD_BASE_U32}
    mov eax, dword ptr [file_size]
    mov dword ptr [seg_filesz], eax
    mov dword ptr [seg_memsz], eax
    call load_segment
    jc .Lird_skip
    mov eax, {BIOS_INITRD_BASE_U32}
    mov dword ptr [initrd_base], eax
    mov eax, dword ptr [file_size]
    mov dword ptr [initrd_size], eax
    xor ax, ax
    mov es, ax
    mov si, offset msg_initrd
    call puts
    popad
    ret
.Lird_skip:
    xor ax, ax
    mov es, ax
    mov si, offset msg_initrd_skip
    call puts
    popad
    ret
.Lird_missing:
    xor ax, ax
    mov es, ax
    mov si, offset msg_initrd_missing
    call puts
    popad
    ret

# ---------------------------------------------------------------------------
# EAX = ISO-9660 logical block (2048 bytes), EDI = destination physical
# address, ECX = logical block count. On CD media this issues INT 13h AH=42h
# with 2048-byte sectors; on a 512-byte disk the LBA and count are multiplied
# by 4 and batches are capped at 64 sectors (32 KiB). Returns CF=1 on failure
# (caller chooses whether the requested file is essential).
# ---------------------------------------------------------------------------
iso_read:
    pushad
    cmp byte ptr [dev_is_disk], 0
    je .Lir_units
    shl eax, 2
    shl ecx, 2
.Lir_units:
    mov dword ptr [rd_cur_lba], eax
    mov dword ptr [rd_dest], edi
    mov dword ptr [rd_count], ecx
.Lir_loop:
    cmp dword ptr [rd_count], 0
    je .Lir_ok
    mov eax, dword ptr [rd_count]
    movzx ebx, word ptr [dev_batch_max]
    cmp eax, ebx
    jbe .Lir_batch_ok
    mov eax, ebx
.Lir_batch_ok:
    mov dword ptr [rd_batch], eax
    mov word ptr [dap_buf + 0], 16
    mov word ptr [dap_buf + 2], ax
    mov edx, dword ptr [rd_dest]
    mov bx, dx
    and bx, 0xF
    mov word ptr [dap_buf + 4], bx
    shr edx, 4
    mov word ptr [dap_buf + 6], dx
    mov edx, dword ptr [rd_cur_lba]
    mov dword ptr [dap_buf + 8], edx
    mov dword ptr [dap_buf + 12], 0
    mov byte ptr [rd_tries], 4
.Lir_retry:
    mov ah, 0x42
    mov dl, byte ptr [boot_drive]
    mov si, offset dap_buf
    int 0x13
    jnc .Lir_ok_batch
    xor ah, ah
    mov dl, byte ptr [boot_drive]
    int 0x13
    dec byte ptr [rd_tries]
    jnz .Lir_retry
    popad
    stc
    ret
.Lir_ok_batch:
    mov eax, dword ptr [rd_batch]
    add dword ptr [rd_cur_lba], eax
    cmp byte ptr [dev_is_disk], 0
    je .Lir_cd_adv
    shl eax, 9
    jmp .Lir_adv
.Lir_cd_adv:
    shl eax, 11
.Lir_adv:
    add dword ptr [rd_dest], eax
    mov eax, dword ptr [rd_batch]
    sub dword ptr [rd_count], eax
    jmp .Lir_loop
.Lir_ok:
    popad
    clc
    ret

disk_err:
    mov si, offset msg_diskerr
    call puts
    jmp halt

# ---------------------------------------------------------------------------
# High-memory copy/zero through 32-bit protected mode.
#   EDI = destination physical address, ECX = byte count;
#   ESI = source physical address when hop_zero == 0 (when 1, fill zeroes).
# Returns to real mode with the caller's registers preserved.
# ---------------------------------------------------------------------------
high_op:
    cli
    pushad
    lgdt [gdt_desc]
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    .byte 0x66, 0xEA
    .long .Lhop_pm32
    .word 0x08
    .code32
.Lhop_pm32:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    cmp byte ptr [hop_zero], 0
    jne .Lhop_zero
    rep movsb
    jmp .Lhop_out
.Lhop_zero:
    xor eax, eax
    rep stosb
.Lhop_out:
    mov ax, 0x30
    mov ds, ax
    mov es, ax
    mov ss, ax
    .byte 0xEA
    .long .Lhop_pm16
    .word 0x28
    .code16
.Lhop_pm16:
    mov eax, cr0
    and eax, 0xFFFFFFFE
    mov cr0, eax
    .byte 0xEA
    .word .Lhop_rm
    .word 0x0000
.Lhop_rm:
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    popad
    sti
    ret

# ---------------------------------------------------------------------------
# fw_cfg hints (QEMU only): opt/snakeos/mode, opt/snakeos/action.
# The values are stored as BootConfig.irq_mode / post_action; the kernel never
# touches fw_cfg itself.
# ---------------------------------------------------------------------------
read_fwcfg_hints:
    pushad
    mov byte ptr [boot_irq_mode], 0
    mov byte ptr [boot_post_action], 0
    mov byte ptr [boot_ps2_mode], 0
    mov byte ptr [boot_serial_raw], 0

    mov dx, 0x510
    xor ax, ax
    out dx, ax
    mov dx, 0x511
    in al, dx
    cmp al, 'Q'
    jne .Lfc_done
    in al, dx
    cmp al, 'E'
    jne .Lfc_done
    in al, dx
    cmp al, 'M'
    jne .Lfc_done
    in al, dx
    cmp al, 'U'
    jne .Lfc_done

    mov si, offset str_fw_mode
    mov cx, 17
    call fc_find
    test ax, ax
    jz .Lfc_action
    call fc_read_entry
    mov al, byte ptr [0x5640]
    cmp al, 'l'
    je .Lfc_mode_legacy
    cmp al, 'a'
    jne .Lfc_action
    cmp byte ptr [0x5641], 'p'
    jne .Lfc_action
    mov byte ptr [boot_irq_mode], 2
    jmp .Lfc_action
.Lfc_mode_legacy:
    mov byte ptr [boot_irq_mode], 1
.Lfc_action:
    mov si, offset str_fw_action
    mov cx, 19
    call fc_find
    test ax, ax
    jz .Lfc_ps2
    call fc_read_entry
    mov al, byte ptr [0x5640]
    cmp al, 'p'
    jne .Lfc_chk_r
    mov byte ptr [boot_post_action], 1
    jmp .Lfc_ps2
.Lfc_chk_r:
    cmp al, 'r'
    jne .Lfc_chk_init
    mov byte ptr [boot_post_action], 2
    jmp .Lfc_ps2
.Lfc_chk_init:
    cmp dword ptr [fc_size], 4
    jne .Lfc_chk_elf
    cmp dword ptr [0x5640], 0x74696e69  # "init"
    jne .Lfc_ps2
    mov byte ptr [boot_post_action], {POST_ACTION_USER_INIT}
    jmp .Lfc_ps2
.Lfc_chk_elf:
    cmp dword ptr [fc_size], 3
    jne .Lfc_chk_initrd
    cmp word ptr [0x5640], 0x6c65
    jne .Lfc_chk_initrd
    cmp byte ptr [0x5642], 'f'
    jne .Lfc_chk_initrd
    mov byte ptr [boot_post_action], {POST_ACTION_USER_ELF}
    jmp .Lfc_ps2
.Lfc_chk_initrd:
    cmp dword ptr [fc_size], 6
    jne .Lfc_ps2
    cmp dword ptr [0x5640], 0x74696e69  # "init"
    jne .Lfc_ps2
    cmp word ptr [0x5644], 0x6472        # "rd"
    jne .Lfc_ps2
    mov byte ptr [boot_post_action], {POST_ACTION_INITRD_SHELL}
.Lfc_ps2:
    mov si, offset str_fw_ps2
    mov cx, 16
    call fc_find
    test ax, ax
    jz .Lfc_serial
    call fc_read_entry
    mov al, byte ptr [0x5640]
    cmp al, 'n'
    jne .Lfc_serial
    mov byte ptr [boot_ps2_mode], 1
.Lfc_serial:
    mov si, offset str_fw_serial
    mov cx, 19
    call fc_find
    test ax, ax
    jz .Lfc_done
    call fc_read_entry
    cmp dword ptr [fc_size], 3
    jne .Lfc_done
    cmp word ptr [0x5640], 0x6172        # "ra"
    jne .Lfc_done
    cmp byte ptr [0x5642], 'w'
    jne .Lfc_done
    mov byte ptr [boot_serial_raw], 1
.Lfc_done:
    popad
    ret

# SI = name, CX = length including NUL. Returns AX = selector key or 0.
fc_find:
    push bx
    push cx
    push dx
    push si
    push di
    mov word ptr [fc_nameptr], si
    mov word ptr [fc_namelen], cx
    mov dx, 0x510
    mov ax, 0x0019
    out dx, ax
    call fc_be32
    cmp eax, 256
    ja .Lff_none
    mov word ptr [fc_count], ax
    mov word ptr [fc_index], 0
.Lff_loop:
    mov ax, word ptr [fc_index]
    cmp ax, word ptr [fc_count]
    jae .Lff_none
    call fc_be32
    mov dword ptr [fc_size], eax
    call fc_be16
    mov word ptr [fc_key], ax
    call fc_be16
    mov dx, 0x511
    mov di, 0x5600
    mov cx, 56
.Lff_name:
    in al, dx
    mov [di], al
    inc di
    loop .Lff_name
    mov si, word ptr [fc_nameptr]
    mov di, 0x5600
    mov cx, word ptr [fc_namelen]
.Lff_cmp:
    mov al, [si]
    cmp al, [di]
    jne .Lff_next
    inc si
    inc di
    loop .Lff_cmp
    mov ax, word ptr [fc_key]
    jmp .Lff_ret
.Lff_next:
    inc word ptr [fc_index]
    jmp .Lff_loop
.Lff_none:
    xor ax, ax
.Lff_ret:
    pop di
    pop si
    pop dx
    pop cx
    pop bx
    ret

# AX = selector key, size in [fc_size]; read at most 31 bytes to 0x5640.
fc_read_entry:
    push cx
    push dx
    push di
    mov dx, 0x510
    out dx, ax
    mov dx, 0x511
    mov di, 0x5640
    mov cx, word ptr [fc_size]
    cmp cx, 31
    jbe .Lfr_ok
    mov cx, 31
.Lfr_ok:
    test cx, cx
    jz .Lfr_done
.Lfr_loop:
    in al, dx
    mov [di], al
    inc di
    dec cx
    jnz .Lfr_loop
.Lfr_done:
    pop di
    pop dx
    pop cx
    ret

# Read big-endian fields from the selected fw_cfg stream (port 0x511).
fc_be32:
    push cx
    push dx
    mov dx, 0x511
    xor eax, eax
    mov cx, 4
.Lfb32:
    shl eax, 8
    in al, dx
    loop .Lfb32
    pop dx
    pop cx
    ret

fc_be16:
    push cx
    push dx
    mov dx, 0x511
    xor eax, eax
    mov cx, 2
.Lfb16:
    shl ax, 8
    in al, dx
    loop .Lfb16
    pop dx
    pop cx
    ret

# ===========================================================================
# 32-bit protected mode: load ELF, build page tables, enter long mode
# ===========================================================================
    .code32
pm32_entry:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov esp, 0x9F000
    cld

    # zero the page tables (0x90000..0x95FFF)
    mov edi, 0x90000
    xor eax, eax
    mov ecx, 6144
    rep stosd

    # PML4[0] -> PDPT at 0x91000
    mov dword ptr [0x90000], 0x91003

    # PDPT[0..3] -> PDs at 0x92000, 0x93000, 0x94000, 0x95000
    mov edi, 0x91000
    mov eax, 0x92003
    mov ecx, 4
.Lpdpt_loop:
    mov dword ptr [edi], eax
    add edi, 8
    add eax, 0x1000
    loop .Lpdpt_loop

    # 4 PDs x 512 entries of 2 MiB = first 4 GiB identity mapped
    mov edi, 0x92000
    xor eax, eax
    mov ecx, 2048
.Lpd_loop:
    mov edx, eax
    or edx, 0x83
    mov dword ptr [edi], edx
    mov dword ptr [edi + 4], 0
    add edi, 8
    add eax, 0x200000
    loop .Lpd_loop

    # PAE
    mov eax, cr4
    or eax, 0x20
    mov cr4, eax
    # CR3 = PML4
    mov eax, 0x90000
    mov cr3, eax
    # EFER.LME
    mov ecx, 0xC0000080
    rdmsr
    or eax, 0x100
    wrmsr
    # CR0.PG | CR0.PE
    mov eax, cr0
    or eax, 0x80000001
    mov cr0, eax
    # far jump to 64-bit code (selector 0x18)
    .byte 0xEA
    .long lm64_entry
    .word 0x18

# ===========================================================================
# 64-bit long mode: BootConfig + UEFI-style memory map, then jump
# ===========================================================================
    .code64
lm64_entry:
    mov ax, 0x20
    mov ds, ax
    mov es, ax
    mov ss, ax
    xor eax, eax
    mov fs, ax
    mov gs, ax
    mov rsp, 0x9F000
    cld

    # zero BootConfig (BOOTCFG_QWORDS qwords at 0x6000)
    mov rdi, 0x6000
    xor eax, eax
    mov ecx, {BOOTCFG_QWORDS}
    rep stosq

    # All offsets and ABI constants are compile-time checked against boot-abi.
    mov rax, {ABI_MAGIC}
    mov qword ptr [0x6000 + {OFF_MAGIC}], rax
    mov dword ptr [0x6000 + {OFF_VERSION}], {ABI_VERSION}
    mov dword ptr [0x6000 + {OFF_SOURCE}], {SOURCE_BIOS}

    mov eax, dword ptr [rip + fb_phys]
    mov qword ptr [0x6000 + {OFF_VIDEO_FB}], rax
    mov eax, dword ptr [rip + fb_size]
    mov qword ptr [0x6000 + {OFF_VIDEO_SIZE}], rax
    mov eax, dword ptr [rip + fb_stride]
    mov dword ptr [0x6000 + {OFF_VIDEO_STRIDE}], eax
    mov eax, dword ptr [rip + fb_width]
    mov dword ptr [0x6000 + {OFF_VIDEO_WIDTH}], eax
    mov eax, dword ptr [rip + fb_height]
    mov dword ptr [0x6000 + {OFF_VIDEO_HEIGHT}], eax
    mov eax, dword ptr [rip + fb_format]
    mov dword ptr [0x6000 + {OFF_VIDEO_FORMAT}], eax

    mov qword ptr [0x6000 + {OFF_MM_PTR}], 0x96000
    mov dword ptr [0x6000 + {OFF_MM_DESC_SIZE}], 40
    mov dword ptr [0x6000 + {OFF_MM_DESC_VERSION}], 1

    mov eax, dword ptr [rip + acpi_rsdp]
    mov qword ptr [0x6000 + {OFF_ACPI_RSDP}], rax
    mov qword ptr [0x6000 + {OFF_KERNEL_BASE}], {ABI_KERNEL_BASE}
    # BootConfig.kernel_entry is the physical entry (high VMA - PHYS_MAP_BASE)
    mov rax, qword ptr [rip + kernel_entry]
    mov rcx, {ABI_PHYS_MAP_BASE}
    sub rax, rcx
    mov qword ptr [0x6000 + {OFF_KERNEL_ENTRY}], rax

    movzx eax, byte ptr [rip + boot_irq_mode]
    mov dword ptr [0x6000 + {OFF_IRQ_MODE}], eax
    movzx eax, byte ptr [rip + boot_post_action]
    mov dword ptr [0x6000 + {OFF_POST_ACTION}], eax
    movzx eax, byte ptr [rip + boot_ps2_mode]
    mov dword ptr [0x6000 + {OFF_PS2_MODE}], eax
    movzx eax, byte ptr [rip + boot_serial_raw]
    mov dword ptr [0x6000 + {OFF_FLAGS}], eax
    mov rax, qword ptr [rip + initrd_base]
    mov qword ptr [0x6000 + {OFF_INITRD_BASE}], rax
    mov rax, qword ptr [rip + initrd_size]
    mov qword ptr [0x6000 + {OFF_INITRD_SIZE}], rax

    # initrd aligned physical span [initrd_lo, initrd_hi) for E820 carving
    mov rcx, qword ptr [rip + initrd_base]
    mov qword ptr [rip + initrd_lo], rcx
    test rcx, rcx
    jz .Linitrd_hi_zero
    add rcx, qword ptr [rip + initrd_size]
    add rcx, 0xFFF
    and rcx, -4096
    mov qword ptr [rip + initrd_hi], rcx
    jmp .Linitrd_hi_done
.Linitrd_hi_zero:
    mov qword ptr [rip + initrd_hi], 0
.Linitrd_hi_done:

    # --- convert E820 at 0x5400 into UEFI descriptors at 0x96000 ---
    mov r8, 0x5400
    movzx r9d, word ptr [rip + e820_count]
    mov r10, 0x96000
    xor r11d, r11d
    mov r12, 0x04000000
    mov r13d, dword ptr [rip + kernel_mem_end]
    xor r14d, r14d

.Lmap_loop:
    cmp r14d, r9d
    jae .Lmap_done
    mov rax, qword ptr [r8]
    mov rdx, qword ptr [r8 + 8]
    mov ecx, dword ptr [r8 + 16]
    add r8, 24
    inc r14d
    test rdx, rdx
    jz .Lmap_loop

    mov rbx, rax
    add rbx, rdx
    jnc .Lmap_noovf
    mov rbx, -1
.Lmap_noovf:
    xor edi, edi
    cmp ecx, 1
    jne .Lmap_t3
    mov edi, 7
    jmp .Lmap_mapped
.Lmap_t3:
    cmp ecx, 3
    jne .Lmap_t4
    mov edi, 9
    jmp .Lmap_mapped
.Lmap_t4:
    cmp ecx, 4
    jne .Lmap_t5
    mov edi, 10
    jmp .Lmap_mapped
.Lmap_t5:
    cmp ecx, 5
    jne .Lmap_mapped
    mov edi, 8
.Lmap_mapped:
    cmp edi, 7
    jne .Lmap_lowdone
    mov rsi, 0x100000
    cmp rax, rsi
    jae .Lmap_lowdone
    mov rax, rsi
.Lmap_lowdone:
    cmp rax, rbx
    jae .Lmap_loop

    # part A: [rax, min(rbx, r12))
    mov rsi, rbx
    cmp rsi, r12
    jbe .Lmap_partA
    mov rsi, r12
.Lmap_partA:
    cmp rax, rsi
    jae .Lmap_partB
    mov rdx, rax
    mov rcx, rsi
    mov esi, edi
    call emit_desc
.Lmap_partB:
    # kernel image: [max(rax, r12), min(rbx, r13)) as LoaderCode
    mov rdx, rax
    cmp rdx, r12
    jae .Lmap_pb1
    mov rdx, r12
.Lmap_pb1:
    mov rcx, rbx
    cmp rcx, r13
    jbe .Lmap_pb2
    mov rcx, r13
.Lmap_pb2:
    cmp rdx, rcx
    jae .Lmap_partC
    mov esi, 1
    call emit_desc
.Lmap_partC:
    # part C above kernel: [max(rax, r13), rbx), carving initrd out as LoaderData
    cmp qword ptr [rip + initrd_size], 0
    je .Lmap_partC_plain

    # part C1: [max(rax, r13), min(rbx, initrd_lo)) with the region's type edi
    mov rdx, rax
    cmp rdx, r13
    jae .Lmap_pc1_lo
    mov rdx, r13
.Lmap_pc1_lo:
    mov rcx, rbx
    mov r15, qword ptr [rip + initrd_lo]
    cmp rcx, r15
    jbe .Lmap_pc1_hi
    mov rcx, r15
.Lmap_pc1_hi:
    cmp rdx, rcx
    jae .Lmap_partD
    mov esi, edi
    call emit_desc

.Lmap_partD:
    # part D: initrd span [max(rax, initrd_lo), min(rbx, initrd_hi)) as type 2
    mov rdx, rax
    mov rcx, qword ptr [rip + initrd_lo]
    cmp rdx, rcx
    jae .Lmap_pd_lo
    mov rdx, rcx
.Lmap_pd_lo:
    mov rcx, rbx
    mov r15, qword ptr [rip + initrd_hi]
    cmp rcx, r15
    jbe .Lmap_pd_hi
    mov rcx, r15
.Lmap_pd_hi:
    cmp rdx, rcx
    jae .Lmap_partE
    mov esi, 2
    call emit_desc

.Lmap_partE:
    # part E: [max(rax, initrd_hi), rbx) with the region's type edi
    mov rdx, rax
    mov rcx, qword ptr [rip + initrd_hi]
    cmp rdx, rcx
    jae .Lmap_pe_lo
    mov rdx, rcx
.Lmap_pe_lo:
    cmp rdx, rbx
    jae .Lmap_loop
    mov rcx, rbx
    mov esi, edi
    call emit_desc
    jmp .Lmap_loop

.Lmap_partC_plain:
    mov rdx, rax
    cmp rdx, r13
    jae .Lmap_pc1_plain
    mov rdx, r13
.Lmap_pc1_plain:
    cmp rdx, rbx
    jae .Lmap_loop
    mov rcx, rbx
    mov esi, edi
    call emit_desc
    jmp .Lmap_loop

.Lmap_done:
    mov rax, r11
    imul rax, rax, 40
    mov qword ptr [0x6040], rax

    lea rsi, [rip + msg_lm]
    call puts64

    mov rdi, 0x6000
    mov rax, qword ptr [0x6060]
    test rax, rax
    jz .Llm_halt
    call rax
.Llm_halt:
    cli
    hlt
    jmp .Llm_halt

# RDX = start, RCX = end, ESI = EFI memory type.
# Aligns to 4 KiB, appends a 40-byte descriptor at [R10], bumps R10/R11.
# Preserves RAX, RBX, RCX, RDI, R8..R14.
emit_desc:
    add rdx, 0xFFF
    and rdx, -4096
    and rcx, -4096
    cmp rdx, rcx
    jae .Lemit_skip
    mov dword ptr [r10], esi
    mov dword ptr [r10 + 4], 0
    mov qword ptr [r10 + 8], rdx
    mov qword ptr [r10 + 16], rdx
    mov r15, rcx
    sub r15, rdx
    add r15, 0xFFF
    shr r15, 12
    mov qword ptr [r10 + 24], r15
    mov qword ptr [r10 + 32], 0
    add r10, 40
    inc r11
.Lemit_skip:
    ret

# RSI = NUL-terminated string; COM1 only. Clobbers RAX, RBX, RDX, RSI.
puts64:
    push rbx
.Lp64_next:
    lodsb
    test al, al
    jz .Lp64_done
    mov bl, al
    mov dx, 0x3FD
.Lp64_wait:
    in al, dx
    test al, 0x20
    jz .Lp64_wait
    mov dx, 0x3F8
    mov al, bl
    out dx, al
    jmp .Lp64_next
.Lp64_done:
    pop rbx
    ret

# ===========================================================================
# GDT and data
# ===========================================================================
.balign 8
gdt:
    .quad 0
    .quad 0x00CF9A000000FFFF
    .quad 0x00CF92000000FFFF
    .quad 0x00AF9A000000FFFF
    .quad 0x00CF92000000FFFF
    .quad 0x00009A000000FFFF
    .quad 0x000092000000FFFF
gdt_end:
gdt_desc:
    .word gdt_end - gdt - 1
    .long gdt

boot_drive: .byte 0
boot_irq_mode: .byte 0
boot_post_action: .byte 0
boot_ps2_mode: .byte 0
boot_serial_raw: .byte 0
fc_count: .word 0
fc_index: .word 0
fc_namelen: .word 0
fc_key: .word 0
fc_nameptr: .word 0
.balign 4
fc_size: .long 0
str_fw_mode: .asciz "opt/snakeos/mode"
str_fw_action: .asciz "opt/snakeos/action"
str_fw_ps2: .asciz "opt/snakeos/ps2"
str_fw_serial: .asciz "opt/snakeos/serial"
e820_count: .word 0
mode_ptr: .word 0
mode_list_seg: .word 0
cur_mode: .word 0
best_mode: .word 0
ph_index: .word 0
phentsize: .word 0
phnum: .word 0
.balign 4
best_score: .long 0
fb_phys: .long 0
fb_size: .long 0
fb_stride: .long 0
fb_width: .long 0
fb_height: .long 0
fb_format: .long 0
phoff: .long 0
lookup_name: .word 0
.balign 4
file_lba: .long 0
file_size: .long 0
seg_lba: .long 0
max_file_end: .long 0
kernel_mem_end: .long 0
kernel_cd_lba: .long 0
kernel_size: .long 0
iso_blocks: .long 0
iso_dir_lba: .long 0
iso_dir_size: .long 0
iso_dir_off: .long 0
rd_cur_lba: .long 0
rd_dest: .long 0
rd_count: .long 0
rd_batch: .long 0
cur_file_pos: .long 0
cur_dst: .long 0
cur_remain: .long 0
cur_want: .long 0
cur_insec: .long 0
seg_off: .long 0
seg_dst: .long 0
seg_filesz: .long 0
seg_memsz: .long 0
dev_is_disk: .byte 0
rd_tries: .byte 0
hop_zero: .byte 0
dev_batch_max: .word 32
.balign 4
dap_buf: .space 16
.balign 8
acpi_rsdp: .quad 0
kernel_entry: .quad 0
initrd_base: .quad 0
initrd_size: .quad 0
initrd_lo: .quad 0
initrd_hi: .quad 0
str_kernel_iso: .ascii "KERNEL.ELF"
str_initrd_iso: .ascii "INITRD.IMG"

msg_boot: .asciz "\r\n[bios] SnakeOS-rs BIOS loader (stage2)\r\n"
msg_e820: .asciz "[bios] e820 map collected, rsdp scan done\r\n"
msg_vbe: .asciz "[bios] vbe linear framebuffer set\r\n"
msg_medium_cd: .asciz "[bios] iso media: CD-ROM (2048-byte sectors)\r\n"
msg_medium_disk: .asciz "[bios] iso media: disk (512-byte sectors)\r\n"
msg_iso: .asciz "[bios] kernel.elf found in ISO-9660 volume\r\n"
msg_initrd: .asciz "[bios] initrd.img loaded at 128 MiB\r\n"
msg_initrd_missing: .asciz "[bios] initrd.img not present; booting without initrd\r\n"
msg_initrd_skip: .asciz "[bios] initrd.img unavailable (size/kernel/E820/read); booting without initrd\r\n"
msg_elf: .asciz "[bios] kernel.elf loaded\r\n"
msg_pm: .asciz "[bios] entering 32-bit protected mode\r\n"
msg_lm: .asciz "[bios] long mode, boot config ready; entering kernel\r\n"
msg_vbefail: .asciz "[bios] FATAL: no usable VBE 32-bpp linear mode\r\n"
msg_elfbad: .asciz "[bios] FATAL: bad kernel.elf header\r\n"
msg_isobad: .asciz "[bios] FATAL: kernel.elf not found in ISO-9660 volume\r\n"
msg_diskerr: .asciz "[bios] FATAL: disk read error\r\n"    "#,
    BOOTCFG_QWORDS = const BOOTCFG_QWORDS,
    ABI_MAGIC = const ABI_MAGIC,
    ABI_VERSION = const ABI_VERSION,
    SOURCE_BIOS = const SOURCE_BIOS,
    OFF_MAGIC = const OFF_MAGIC,
    OFF_VERSION = const OFF_VERSION,
    OFF_SOURCE = const OFF_SOURCE,
    OFF_VIDEO_FB = const OFF_VIDEO_FB,
    OFF_VIDEO_SIZE = const OFF_VIDEO_SIZE,
    OFF_VIDEO_STRIDE = const OFF_VIDEO_STRIDE,
    OFF_VIDEO_WIDTH = const OFF_VIDEO_WIDTH,
    OFF_VIDEO_HEIGHT = const OFF_VIDEO_HEIGHT,
    OFF_VIDEO_FORMAT = const OFF_VIDEO_FORMAT,
    OFF_MM_PTR = const OFF_MM_PTR,
    OFF_MM_DESC_SIZE = const OFF_MM_DESC_SIZE,
    OFF_MM_DESC_VERSION = const OFF_MM_DESC_VERSION,
    OFF_ACPI_RSDP = const OFF_ACPI_RSDP,
    OFF_KERNEL_BASE = const OFF_KERNEL_BASE,
    OFF_KERNEL_ENTRY = const OFF_KERNEL_ENTRY,
    OFF_IRQ_MODE = const OFF_IRQ_MODE,
    OFF_POST_ACTION = const OFF_POST_ACTION,
    POST_ACTION_USER_INIT = const boot_abi::POST_ACTION_USER_INIT,
    POST_ACTION_USER_ELF = const boot_abi::POST_ACTION_USER_ELF,
    OFF_PS2_MODE = const OFF_PS2_MODE,
    OFF_FLAGS = const OFF_FLAGS,
    OFF_INITRD_BASE = const OFF_INITRD_BASE,
    OFF_INITRD_SIZE = const OFF_INITRD_SIZE,
    BIOS_INITRD_BASE_U32 = const BIOS_INITRD_BASE_U32,
    INITRD_MAX_SIZE_U32 = const INITRD_MAX_SIZE_U32,
    POST_ACTION_INITRD_SHELL = const boot_abi::POST_ACTION_INITRD_SHELL,
    ABI_KERNEL_BASE = const ABI_KERNEL_BASE,
    ABI_PHYS_MAP_BASE = const ABI_PHYS_MAP_BASE,
);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
