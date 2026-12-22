SECTIONS {
  . = 0x7C00;
  .mbr : { *(.mbr) }
  /DISCARD/ : {
    *(.text*) *(.rodata*) *(.data*) *(.bss*)
    *(.comment) *(.note*) *(.llvm_addrsig) *(.debug*)
  }
}
