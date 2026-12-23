/* Linker script for SnakeOS user programs (stage 7.0 skeleton).
 *
 * Static non-PIE ELF64 ET_EXEC loaded at USER_BASE (0x40_0000, see
 * src/user-abi/src/layout.rs). Code/rodata are one R-X PT_LOAD segment and
 * data/bss a separate RW- segment (W^X: never W+X; the loader in stage 7d
 * rejects writable+executable segments).
 */
OUTPUT_FORMAT("elf64-x86-64")
ENTRY(_start)

PHDRS
{
    text PT_LOAD FLAGS(5); /* PF_R | PF_X */
    data PT_LOAD FLAGS(6); /* PF_R | PF_W */
}

SECTIONS
{
    . = 0x400000;

    .text : {
        *(.text._start)
        *(.text .text.*)
        *(.rodata .rodata.*)
    } :text

    . = ALIGN(4096);

    .data : {
        *(.data .data.*)
        *(.bss .bss.*)
        *(COMMON)
    } :data

    /DISCARD/ : {
        *(.eh_frame*)
        *(.comment*)
        *(.note*)
    }
}
