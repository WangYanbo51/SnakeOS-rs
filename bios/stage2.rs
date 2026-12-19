//! SnakeOS-rs BIOS stage 2: real-mode setup, then 32-bit and 64-bit trampoline.
//!
//! Linked at 0x8000 and loaded there by stage 1 (sectors 1..31 of the boot
//! image). It performs the same job as the UEFI loader, using only BIOS
//! services and its own page tables:
//!
//!   1. real mode: serial init, A20, E820 memory map, ACPI RSDP scan,
//!      VBE 32-bpp linear framebuffer selection, read `kernel.elf` from the
//!      boot image (sector 32 onwards) to 0x10000,
//!   2. 32-bit protected mode: copy PT_LOAD segments to their physical
//!      addresses, zero BSS, build identity page tables for the first 4 GiB
//!      with 2 MiB pages, enable PAE + LME + paging,
//!   3. 64-bit long mode: convert the E820 map into UEFI-style
//!      `EFI_MEMORY_DESCRIPTOR`s (carving the kernel image out as LoaderCode),
//!      fill `BootConfig` at 0x6000, and call the kernel entry with
//!      `rdi = &BootConfig`, interrupts off.
//!
//! Memory map used while booting (all below 1 MiB, identity mapped):
//!   0x5000 VBE controller info      0x5200 VBE mode info
//!   0x5400 E820 entries (24 B each) 0x6000 BootConfig
//!   0x8000 stage 2                  0x10000 kernel ELF staging (up to 0x70000)
//!   0x70000 UEFI-format memory map  0x90000 page tables (24 KiB)
//!   0x9F000 64-bit stack top

#![no_std]
#![allow(dead_code)]

use core::arch::global_asm;

global_asm!(
    r#"
    .section .stage2, "ax"

# ===========================================================================
# 16-bit real mode
# ===========================================================================
    .code16
    .global stage2_entry
stage2_entry:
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
    call collect_e820
    mov si, offset msg_e820
    call puts
    call find_rsdp
    call setup_vbe
    call load_kernel_elf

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
# Read kernel.elf (sector 32 onwards) to 0x10000 and inspect its headers
# ---------------------------------------------------------------------------
load_kernel_elf:
    pushad
    mov eax, 32
    mov edi, 0x10000
    mov ecx, 1
    call read_lba_phys

    mov ax, 0x1000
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

    mov eax, dword ptr es:[0x24]
    test eax, eax
    jnz .Lelf_bad
    mov eax, dword ptr es:[0x20]
    mov dword ptr [phoff], eax
    movzx eax, word ptr es:[0x36]
    mov word ptr [phentsize], ax
    movzx eax, word ptr es:[0x38]
    mov word ptr [phnum], ax

    movzx eax, word ptr [phentsize]
    movzx ecx, word ptr [phnum]
    imul eax, ecx
    add eax, dword ptr [phoff]
    cmp eax, 0x10000
    ja .Lelf_bad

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
    add eax, dword ptr [phoff]
    mov bx, ax
    cmp dword ptr es:[bx], 1
    jne .Lph_next
    mov eax, dword ptr es:[bx + 8]
    add eax, dword ptr es:[bx + 0x20]
    cmp eax, dword ptr [max_file_end]
    jbe .Lph_mem
    mov dword ptr [max_file_end], eax
.Lph_mem:
    mov eax, dword ptr es:[bx + 0x18]
    add eax, dword ptr es:[bx + 0x28]
    cmp eax, dword ptr [kernel_mem_end]
    jbe .Lph_next
    mov dword ptr [kernel_mem_end], eax
.Lph_next:
    inc word ptr [ph_index]
    jmp .Lph_loop
.Lph_done:
    xor ax, ax
    mov es, ax

    mov eax, dword ptr [max_file_end]
    add eax, 511
    shr eax, 9
    mov dword ptr [kernel_sectors], eax
    cmp eax, 768
    ja .Lelf_bad
    mov ecx, eax
    dec ecx
    jz .Lelf_loaded
    mov eax, 33
    mov edi, 0x10200
    call read_lba_phys
.Lelf_loaded:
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

# EAX = start LBA, EDI = destination physical address, ECX = sector count
read_lba_phys:
    pushad
    mov dword ptr [rd_cur_lba], eax
    mov dword ptr [rd_dest], edi
    mov dword ptr [rd_count], ecx
.Lrd_loop:
    cmp dword ptr [rd_count], 0
    je .Lrd_done
    mov byte ptr [rd_tries], 4
.Lrd_retry:
    mov eax, dword ptr [rd_cur_lba]
    xor edx, edx
    mov ecx, 18
    div ecx
    mov ebx, edx
    xor edx, edx
    mov ecx, 2
    div ecx
    mov ch, al
    mov dh, dl
    mov cl, bl
    inc cl
    mov dl, byte ptr [boot_drive]
    mov eax, dword ptr [rd_dest]
    mov bx, ax
    and bx, 0xF
    shr eax, 4
    mov es, ax
    mov ax, 0x0201
    int 0x13
    jnc .Lrd_ok
    xor ah, ah
    mov dl, byte ptr [boot_drive]
    int 0x13
    dec byte ptr [rd_tries]
    jnz .Lrd_retry
    mov si, offset msg_diskerr
    call puts
    jmp halt
.Lrd_ok:
    inc dword ptr [rd_cur_lba]
    add dword ptr [rd_dest], 512
    dec dword ptr [rd_count]
    jmp .Lrd_loop
.Lrd_done:
    xor ax, ax
    mov es, ax
    popad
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

    mov dword ptr [seg_index], 0
    mov ebp, dword ptr [phoff]
    add ebp, 0x10000
.Lseg_loop:
    mov eax, dword ptr [seg_index]
    cmp ax, word ptr [phnum]
    jae .Lseg_done
    movzx edx, word ptr [phentsize]
    imul eax, edx
    lea ebx, [ebp + eax]
    cmp dword ptr [ebx], 1
    jne .Lseg_next
    mov edi, dword ptr [ebx + 0x18]
    mov eax, dword ptr [ebx + 0x08]
    lea esi, [eax + 0x10000]
    mov ecx, dword ptr [ebx + 0x20]
    rep movsb
    mov ecx, dword ptr [ebx + 0x28]
    sub ecx, dword ptr [ebx + 0x20]
    xor eax, eax
    rep stosb
.Lseg_next:
    inc dword ptr [seg_index]
    jmp .Lseg_loop
.Lseg_done:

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

    # zero BootConfig (104 bytes at 0x6000)
    mov rdi, 0x6000
    xor eax, eax
    mov ecx, 13
    rep stosq

    # magic "SNKABI01", version 2, boot_source = 1 (BIOS)
    mov rax, 0x31304942414B4E53
    mov qword ptr [0x6000], rax
    mov dword ptr [0x6008], 2
    mov dword ptr [0x600C], 1

    mov eax, dword ptr [rip + fb_phys]
    mov qword ptr [0x6010], rax
    mov eax, dword ptr [rip + fb_size]
    mov qword ptr [0x6018], rax
    mov eax, dword ptr [rip + fb_stride]
    mov dword ptr [0x6020], eax
    mov eax, dword ptr [rip + fb_width]
    mov dword ptr [0x6024], eax
    mov eax, dword ptr [rip + fb_height]
    mov dword ptr [0x6028], eax
    mov eax, dword ptr [rip + fb_format]
    mov dword ptr [0x602C], eax

    mov qword ptr [0x6038], 0x70000
    mov dword ptr [0x6048], 40
    mov dword ptr [0x604C], 1

    mov eax, dword ptr [rip + acpi_rsdp]
    mov qword ptr [0x6050], rax
    mov qword ptr [0x6058], 0x04000000
    # BootConfig.kernel_entry is the physical entry (high VMA - PHYS_MAP_BASE)
    mov rax, qword ptr [rip + kernel_entry]
    mov rcx, 0xFFFF800000000000
    sub rax, rcx
    mov qword ptr [0x6060], rax

    # --- convert E820 at 0x5400 into UEFI descriptors at 0x70000 ---
    mov r8, 0x5400
    movzx r9d, word ptr [rip + e820_count]
    mov r10, 0x70000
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
    mov rsi, 0x100000000
    cmp rax, rsi
    jae .Lmap_loop
    cmp rbx, rsi
    jbe .Lmap_noclamp
    mov rbx, rsi
.Lmap_noclamp:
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
    # part C: [max(rax, r13), rbx)
    mov rdx, rax
    cmp rdx, r13
    jae .Lmap_pc1
    mov rdx, r13
.Lmap_pc1:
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
gdt_end:
gdt_desc:
    .word gdt_end - gdt - 1
    .long gdt

boot_drive: .byte 0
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
max_file_end: .long 0
kernel_sectors: .long 0
kernel_mem_end: .long 0
seg_index: .long 0
rd_cur_lba: .long 0
rd_dest: .long 0
rd_count: .long 0
rd_tries: .byte 0
.balign 8
acpi_rsdp: .quad 0
kernel_entry: .quad 0

msg_boot: .asciz "\r\n[bios] SnakeOS-rs BIOS loader (stage2)\r\n"
msg_e820: .asciz "[bios] e820 map collected, rsdp scan done\r\n"
msg_vbe: .asciz "[bios] vbe linear framebuffer set\r\n"
msg_elf: .asciz "[bios] kernel.elf staged\r\n"
msg_pm: .asciz "[bios] entering 32-bit protected mode\r\n"
msg_lm: .asciz "[bios] long mode, boot config ready; entering kernel\r\n"
msg_vbefail: .asciz "[bios] FATAL: no usable VBE 32-bpp linear mode\r\n"
msg_elfbad: .asciz "[bios] FATAL: bad kernel.elf header\r\n"
msg_diskerr: .asciz "[bios] FATAL: disk read error\r\n"
    "#
);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
