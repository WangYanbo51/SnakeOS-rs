/* SnakeOS-rs kernel: fixed-address ET_EXEC linked in the higher half.
 *
 * Virtual addresses are `PHYS_MAP_BASE + physical`, i.e. the kernel image is
 * mapped at 0xFFFF8000_04000000 while the loaders place its bytes at physical
 * 0x04000000 (p_paddr = p_vaddr - PHYS_MAP_BASE). The entry stub switches to
 * the kernel's own bootstrap page tables before calling into Rust code.
 * Identity-mapped: p_vaddr == p_paddr + PHYS_MAP_BASE for every PT_LOAD
 * segment. The kernel stack lives in its own `.stack` input section with a
 * one-page unmapped guard immediately below it inside `.bss`. */
ENTRY(_start)

KERNEL_PHYS_BASE = 0x04000000;
PHYS_MAP_BASE = 0xFFFF800000000000;
KERNEL_VMA = PHYS_MAP_BASE + KERNEL_PHYS_BASE;

SECTIONS
{
    . = KERNEL_VMA;

    .text : AT(ADDR(.text) - PHYS_MAP_BASE) {
        __text_start = .;
        KEEP(*(.text.entry))
        *(.text .text.*)
        *(.ltext .ltext.*)
        . = ALIGN(4096);
        __text_end = .;
    }

    .rodata ALIGN(4096) : AT(ADDR(.rodata) - PHYS_MAP_BASE) {
        __rodata_start = .;
        *(.rodata .rodata.* .srodata .srodata.*)
        *(.lrodata .lrodata.*)
        . = ALIGN(4096);
        __rodata_end = .;
    }

    .data ALIGN(4096) : AT(ADDR(.data) - PHYS_MAP_BASE) {
        __data_start = .;
        *(.data .data.* .sdata .sdata.* .gnu.linkonce.d.*)
        *(.ldata .ldata.*)
        *(.got .got.* .got.plt .data.rel.ro .data.rel.ro.*)
        . = ALIGN(4096);
        __data_end = .;
    }

    .bss ALIGN(4096) : AT(ADDR(.bss) - PHYS_MAP_BASE) {
        __bss_start = .;
        *(.bss .bss.* .sbss .sbss.*)
        *(.lbss .lbss.*)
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

    .snakeos.build 0 (INFO) : { KEEP(*(.snakeos.build)) }

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.note .note.*)
    }
}
