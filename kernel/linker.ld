/* SnakeOS-rs kernel: fixed-address ET_EXEC at KERNEL_BASE (64 MiB).
 * Identity mapped: p_vaddr == p_paddr for every PT_LOAD segment.
 * The loader validates and enforces all of this. */
ENTRY(_start)

KERNEL_BASE = 0x04000000;

SECTIONS
{
    . = KERNEL_BASE;

    .text : {
        KEEP(*(.text.entry))
        *(.text .text.*)
    }

    .rodata : ALIGN(4096) {
        *(.rodata .rodata.*)
    }

    .data : ALIGN(4096) {
        *(.data .data.*)
    }

    .bss : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        __bss_end = .;
    }

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.note .note.*)
    }
}
