OUTPUT_ARCH(riscv)
ENTRY(_start)
MEMORY { RAM (rwx) : ORIGIN = 0x80000000, LENGTH = 128K }
SECTIONS {
  .text : { *(.text.entry) *(.text*) } > RAM
  .rodata : { *(.rodata*) *(.srodata*) } > RAM
  .data : { *(.data*) } > RAM
  .sdata : {
    __global_pointer$ = . + 0x800;
    *(.sdata*)
  } > RAM
  .bss (NOLOAD) : { *(.sbss*) *(.bss*) *(COMMON) } > RAM
  . = ALIGN(16);
  __stack_top = ORIGIN(RAM) + LENGTH(RAM);
}
