//! SnakeOS-rs BIOS stage 1: a 512-byte real-mode boot sector.
//!
//! Loaded by the firmware at 0x0000:0x7C00 with `DL` = boot drive. It reads
//! stage 2 (sectors 1..31 of the boot image) to 0x0000:0x8000 one sector at a
//! time using the classic INT 13h CHS read, then far-jumps to it.
//!
//! This file is a Rust `global_asm!` block so the project-local rustc, lld and
//! objcopy can assemble and link it without any external assembler. It is
//! linked by `bios/stage1.ld` at 0x7C00 and turned into a raw 512-byte binary.

#![no_std]
#![allow(dead_code)]

use core::arch::global_asm;

global_asm!(
    r#"
    .section .stage1, "ax"
    .code16
    .global stage1_entry
stage1_entry:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7C00
    cld
    sti
    mov byte ptr [boot_drive], dl

    mov word ptr [lba], 1
    mov word ptr [dest], 0x8000
    mov cx, 31
.Lload:
    push cx
    mov ax, word ptr [lba]
    call read_sector
    pop cx
    jc .Lerror
    inc word ptr [lba]
    add word ptr [dest], 512
    loop .Lload

    mov dl, byte ptr [boot_drive]
    .byte 0xEA
    .word 0x8000
    .word 0x0000

.Lerror:
    mov si, offset err_msg
    call print
.Lhalt:
    cli
    hlt
    jmp .Lhalt

read_sector:
    push ax
    push bx
    push cx
    push dx
    xor dx, dx
    mov cx, 18
    div cx
    mov bx, dx
    xor dx, dx
    mov cx, 2
    div cx
    mov ch, al
    mov dh, dl
    mov cl, bl
    inc cl
    mov dl, byte ptr [boot_drive]
    mov bx, word ptr [dest]
    mov ax, 0x0201
    int 0x13
    pop dx
    pop cx
    pop bx
    pop ax
    ret

print:
    push ax
    push bx
.Lp:
    lodsb
    test al, al
    jz .Ld
    mov ah, 0x0E
    mov bx, 0x0007
    int 0x10
    jmp .Lp
.Ld:
    pop bx
    pop ax
    ret

boot_drive: .byte 0
lba: .word 0
dest: .word 0
err_msg: .asciz "SnakeOS BIOS stage1: disk read error"

    .org 510
    .word 0xAA55
    "#
);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
