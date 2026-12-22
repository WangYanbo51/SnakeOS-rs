//! SnakeOS-rs hybrid MBR boot sector.
//!
//! The first 512 bytes of `SnakeOS.iso` carry this real-mode boot code, a
//! partition table and the `0x55AA` signature, so the same ISO-9660 image can
//! be written to a USB stick or a hard disk (`dd`) and booted by legacy BIOS
//! firmware. It has one job: read `BIOSBOOT.IMG` (stage 2, stored once in the
//! ISO-9660 volume) from its fixed 512-byte LBA into linear 0x8000 through
//! INT 13h AH=42h and jump to it with the BIOS drive number in DL.
//!
//! `tools/mkbios.py` compiles this file to a flat binary (linked at 0x7C00)
//! and `tools/mkiso.py` patches the `bios_lba` / `bios_sectors` fields that
//! follow the `SNKMBR\x01\x00` marker, then appends the partition table and
//! the boot signature. The image is loaded by the BIOS at 0x0000:0x7C00.

#![no_std]

use core::arch::global_asm;

global_asm!(
    r#"
    .section .mbr, "ax"

    .code16
    .global mbr_entry
mbr_entry:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7C00
    cld
    sti
    mov byte ptr [mbr_drive], dl

    call serial_init
    mov si, offset msg_mbr
    call puts

    mov eax, dword ptr [bios_lba]
    mov dword ptr [cur_lba], eax
    movzx eax, word ptr [bios_sectors]
    mov dword ptr [remain], eax
    mov dword ptr [cur_dst], 0x8000
    mov word ptr [dap_buf + 0], 16

.Lrd_loop:
    cmp dword ptr [remain], 0
    je .Lrd_done
    mov eax, dword ptr [remain]
    cmp eax, 64
    jbe .Lrd_batch_ok
    mov eax, 64
.Lrd_batch_ok:
    mov word ptr [cur_batch], ax
    mov word ptr [dap_buf + 2], ax
    mov edx, dword ptr [cur_dst]
    mov bx, dx
    and bx, 0xF
    mov word ptr [dap_buf + 4], bx
    shr edx, 4
    mov word ptr [dap_buf + 6], dx
    mov edx, dword ptr [cur_lba]
    mov dword ptr [dap_buf + 8], edx
    mov dword ptr [dap_buf + 12], 0
    mov byte ptr [rd_tries], 4
.Lrd_retry:
    mov ah, 0x42
    mov dl, byte ptr [mbr_drive]
    mov si, offset dap_buf
    int 0x13
    jnc .Lrd_ok
    xor ah, ah
    mov dl, byte ptr [mbr_drive]
    int 0x13
    dec byte ptr [rd_tries]
    jnz .Lrd_retry
    mov si, offset msg_err
    call puts
.Lhalt:
    cli
    hlt
    jmp .Lhalt

.Lrd_ok:
    movzx eax, word ptr [cur_batch]
    add dword ptr [cur_lba], eax
    shl eax, 9
    add dword ptr [cur_dst], eax
    movzx eax, word ptr [cur_batch]
    sub dword ptr [remain], eax
    jmp .Lrd_loop

.Lrd_done:
    # Jump to stage 2 at 0x0000:0x8000 with DL = BIOS boot drive.
    mov dl, byte ptr [mbr_drive]
    .byte 0xEA
    .word 0x8000
    .word 0x0000

# ---------------------------------------------------------------------------
# serial + console helpers (COM1 at 115200 8N1, plus BIOS teletype)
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
# data (patched by tools/mkiso.py)
# ---------------------------------------------------------------------------
    .balign 4
patch_magic:
    .ascii "SNKMBR"
    .byte 1, 0
bios_lba:
    .long 0
bios_sectors:
    .word 0
    .balign 4
mbr_drive: .byte 0
rd_tries: .byte 0
cur_batch: .word 0
cur_lba: .long 0
remain: .long 0
cur_dst: .long 0
dap_buf: .space 16
msg_mbr: .asciz "[mbr] SnakeOS-rs hybrid boot\r\n"
msg_err: .asciz "[mbr] FATAL: disk read error\r\n"
    "#,
);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
