/* The kernel lives in the top 2 GB of the address space. It may be loaded at
   any 2 MB border; tools/mkimage turns this file into a flat image. */
ENTRY(_start)
KERNEL_BASE = 0xffffffff80000000;
PHDRS { text PT_LOAD FLAGS(5); rodata PT_LOAD FLAGS(4); data PT_LOAD FLAGS(6); }
SECTIONS {
  . = KERNEL_BASE;
  __text_start = .;
  .text : { KEEP(*(.head)) *(.text .text.*) } :text
  . = ALIGN(4096);
  __rodata_start = .;
  .rodata : { *(.rodata .rodata.*) } :rodata
  .eh_frame : { *(.eh_frame) *(.eh_frame_hdr) } :rodata
  . = ALIGN(4096);
  __data_start = .;
  .data : { *(.data .data.*) *(.got .got.*) } :data
  . = ALIGN(16);
  __bss_start = .;
  .bss : { *(.bss .bss.*) *(COMMON) } :data
  . = ALIGN(4096);
  __kernel_end = .;
  __image_size = . - KERNEL_BASE;
  /DISCARD/ : { *(.comment) *(.note.*) }
}
