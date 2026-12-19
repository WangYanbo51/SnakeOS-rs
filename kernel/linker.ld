/* SnakeOS-rs kernel: fixed-address ET_EXEC at KERNEL_BASE (64 MiB).
 * Identity mapped: p_vaddr == p_paddr for every PT_LOAD segment.
 * The loader validates and enforces all of this.
 *
 * Section symbols are consumed by kernel/src/paging.rs to give each region
 * its exact page-table permissions (R-X / R-- / RW- NX). The kernel stack
 * lives in its own `.stack` input section with a one-page unmapped guard
 * immediately below it inside `.bss`. */
ENTRY(_start)

KERNEL_BASE = 0x04000000;

SECTIONS
{
    . = KERNEL_BASE;

    .text : {
        __text_start = .;
        KEEP(*(.text.entry))
        *(.text .text.*)
        . = ALIGN(4096);
        __text_end = .;
    }

    .rodata : ALIGN(4096) {
        __rodata_start = .;
        *(.rodata .rodata.* .srodata .srodata.*)
        . = ALIGN(4096);
        __rodata_end = .;
    }

    .data : ALIGN(4096) {
        __data_start = .;
        *(.data .data.* .sdata .sdata.* .gnu.linkonce.d.*)
        *(.got .got.* .got.plt .data.rel.ro .data.rel.ro.*)
        . = ALIGN(4096);
        __data_end = .;
    }

    .bss : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.* .sbss .sbss.*)
        *(COMMON)
        . = ALIGN(4096);

        /* One-page stack guard: loader zeroes it, page table leaves it
         * non-present. */
        __stack_guard_start = .;
        . += 4096;
        __stack_guard_end = .;

        __stack_bottom = .;
        KEEP(*(.stack))
        . = ALIGN(4096);
        __stack_top = .;
        __bss_end = .;
    }

    __kernel_end = .;

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.note .note.*)
    }
}
