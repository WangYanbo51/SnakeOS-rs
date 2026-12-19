//! Kernel entry: reached from the loader at the low physical alias of `_start`
//! (`PHYS_MAP_BASE + _start` minus the direct-map offset) with `rdi = &BootConfig`
//! and interrupts off, still on the firmware's boot-services stack.
//!
//! The kernel is linked in the higher half (`0xFFFF8000_04000000`), so the
//! first instructions build a minimal bootstrap page table in `.bss` that maps
//! - physical 0..4 GiB at the low identity addresses (loader page tables'
//!   replacement; needed for `BootConfig`, the memory map and early code), and
//! - the same physical 0..4 GiB at `PHYS_MAP_BASE` (high direct map), which
//!   covers the kernel image and the bootstrap tables themselves.
//!
//! Then it loads CR3, jumps to the high-half alias of `_start_high`, switches
//! to the kernel's 64 KiB stack (high address) and calls `kmain`. `kmain`
//! later builds the final address space (`paging::init`) with W^X permissions,
//! full RAM direct map and without the low identity RAM alias.

use core::arch::global_asm;

#[repr(C, align(4096))]
pub struct Stack([u8; 64 * 1024]);

#[no_mangle]
#[link_section = ".stack"]
static mut KERNEL_STACK: Stack = Stack([0; 64 * 1024]);

global_asm!(
    r#"
    .section .bss
    .balign 4096
BOOT_PML4:
    .space 4096
BOOT_PDPT_LOW:
    .space 4096
BOOT_PDPT_HIGH:
    .space 4096
BOOT_PD_LOW:
    .space 16384

    .section .text.entry, "ax"
    .global _start
    .type _start, @function
_start:
    cli
    cld
    # While executing at the low physical alias, RIP-relative `lea` of a
    # symbol yields its low physical address (link offset + low RIP).
    lea r8, [rip + BOOT_PML4]
    lea r9, [rip + BOOT_PDPT_LOW]
    lea r10, [rip + BOOT_PDPT_HIGH]
    lea r11, [rip + BOOT_PD_LOW]

    # PML4[0] -> low PDPT, PML4[256] -> high PDPT (present | writable).
    mov rax, r9
    or rax, 3
    mov qword ptr [r8], rax
    mov rax, r10
    or rax, 3
    mov qword ptr [r8 + 2048], rax

    # Low PDPT[0..3] and high PDPT[0..3] both point at the same four PDs,
    # which cover physical 0..4 GiB with 2 MiB pages.
    xor ecx, ecx
1:
    mov rax, rcx
    shl rax, 12
    add rax, r11
    or rax, 3
    mov qword ptr [r9 + rcx * 8], rax
    mov qword ptr [r10 + rcx * 8], rax
    inc rcx
    cmp rcx, 4
    jb 1b

    # 2048 leaves x 2 MiB = 4 GiB: physical = i * 2 MiB, flags P|RW|PS
    # (0x83: executable during bootstrap, W^X is installed by paging::init).
    xor ecx, ecx
    xor eax, eax
2:
    mov rdx, rax
    or rdx, 0x83
    mov qword ptr [r11 + rcx * 8], rdx
    add rax, 0x200000
    inc rcx
    cmp rcx, 2048
    jb 2b

    # Switch to the bootstrap page tables (physical address in r8).
    mov cr3, r8

    # Jump to the high-half alias: low alias of _start_high + PHYS_MAP_BASE.
    lea rax, [rip + _start_high]
    mov rcx, 0xFFFF800000000000
    add rax, rcx
    jmp rax
.size _start, . - _start

    .section .text.entry, "ax"
    .global _start_high
    .type _start_high, @function
_start_high:
    # Now executing high: switch to the high-half stack before calling Rust.
    lea rsp, [rip + KERNEL_STACK + 65536]
    xor ebp, ebp
    call kmain
.Lhalt:
    cli
    hlt
    jmp .Lhalt
.size _start_high, . - _start_high
    "#
);
