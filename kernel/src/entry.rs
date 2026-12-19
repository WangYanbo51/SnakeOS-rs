//! Kernel entry: reached from the loader with `rdi = &BootConfig`, interrupts
//! off, still on the firmware's boot-services stack. The first instructions
//! switch to the kernel's own 64 KiB stack (in .bss, part of the image and
//! therefore reported as LoaderCode to the kernel's memory-map consumer).

use core::arch::global_asm;

#[repr(C, align(16))]
pub struct Stack([u8; 64 * 1024]);

#[no_mangle]
static mut KERNEL_STACK: Stack = Stack([0; 64 * 1024]);

global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
    .type _start, @function
_start:
    cli
    cld
    lea rsp, [rip + KERNEL_STACK + 65536]
    xor ebp, ebp
    call kmain
.Lhalt:
    cli
    hlt
    jmp .Lhalt
    .size _start, . - _start
    "#
);
