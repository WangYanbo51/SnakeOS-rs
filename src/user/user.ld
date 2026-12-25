/* Linker script for SnakeOS user programs (stage 7.0 skeleton).
 *
 * Static non-PIE ELF64 ET_EXEC loaded at USER_BASE (0x40_0000, see
 * src/user-abi/src/layout.rs). Code/rodata are one R-X PT_LOAD segment and
 * data/bss a separate RW- segment (W^X: never W+X; the loader in stage 8
 * rejects writable+executable segments). Entry point e_entry is entered with
 * rsp % 16 == 0 and must point to an assembly _start trampoline (see
 * snake_user_libc::entry!) rather than a plain Rust function body.
 */
OUTPUT_FORMAT("elf64-x86-64")
ENTRY(_start)

PHDRS
{
    text PT_LOAD FLAGS(5); /* PF_R | PF_X */
    data PT_LOAD FLAGS(6); /* PF_R | PF_W */
    note PT_NOTE FLAGS(4); /* PF_R: SnakeOS ELF ABI note */
}

SECTIONS
{
    . = 0x400000;

    .text : {
        KEEP(*(.text.exec_pad)) /* optional entry offset for the exec fixture */
        *(.text._start)
        *(.text .text.*)
        *(.rodata .rodata.*)
    } :text

    /* SnakeOS ELF ABI note (PT_NOTE): namesz=8 "SnakeOS\0", descsz=4, type=1,
     * desc = USER_ABI_VERSION (little-endian u32) -> 24 bytes, 4-byte aligned.
     * Only read at file offsets p_offset/p_filesz; p_vaddr is NOT mapped.
     * Placed right after .text so its address stays below initial_brk.
     * Keep in sync with src/user-abi/src/layout.rs (ABI_NOTE_NAME /
     * ABI_NOTE_TYPE), lib.rs (USER_ABI_VERSION) and tools/mkuser.py
     * (checked by scripts/check_fixtures.py). */
    . = ALIGN(4);
    .note.snakeos.abi : {
        LONG(8);                /* namesz */
        LONG(4);                /* descsz */
        LONG(1);                /* type: NT_SNAKEOS_ABI */
        LONG(0x6B616E53);       /* "Snak" */
        LONG(0x00534F65);       /* "eOS\0" */
        LONG(1);                /* desc: USER_ABI_VERSION */
    } :note

    . = ALIGN(4096);

    .data : {
        *(.data .data.*)
        *(.got .got.*) /* Keep static GOT entries out of PT_NOTE. */
    } :data
    .bss (NOLOAD) : {
        *(.bss .bss.*)
        *(COMMON)
    } :data


    /DISCARD/ : {
        *(.eh_frame*)
        *(.comment*)
        *(.note*)
    }
}
