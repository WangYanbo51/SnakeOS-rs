SECTIONS {
  . = 0x8000;
  .stage2 : { *(.stage2) }
  /DISCARD/ : {
    *(.text*) *(.rodata*) *(.data*) *(.bss*)
    *(.comment) *(.note*) *(.llvm_addrsig) *(.debug*)
  }
}
