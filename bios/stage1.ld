SECTIONS {
  . = 0x7C00;
  .stage1 : { *(.stage1) }
  /DISCARD/ : {
    *(.text*) *(.rodata*) *(.data*) *(.bss*)
    *(.comment) *(.note*) *(.llvm_addrsig) *(.debug*)
  }
}
