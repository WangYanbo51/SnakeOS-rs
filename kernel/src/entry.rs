//! Kernel entry: reached from the loader with `rdi = &BootConfig`, interrupts
//! off, still on the firmware's boot-services stack. The first instructions
//! switch to the kernel's own 64 KiB stack, which lives in its own page-aligned
//! `.stack` section inside the kernel image. `kernel/linker.ld` leaves one
//! unmapped guard page immediately below it (see `paging.rs`).

use core::arch::global_asm;

#[repr(C, align(4096))]
pub struct Stack([u8; 64 * 1024]);

#[no_mangle]
#[link_section = ".stack"]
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
