/* The kernel lives in the top 2 GB of the address space and is loaded at 1 MB. */
ENTRY(pvh_start)
KERNEL_BASE = 0xffffffff80000000;
PHDRS { note PT_NOTE FLAGS(4); boot PT_LOAD FLAGS(7); text PT_LOAD FLAGS(5); rodata PT_LOAD FLAGS(4); data PT_LOAD FLAGS(6); }
SECTIONS {
  . = 0x100000;
  .note.pvh : { KEEP(*(.note.pvh)) } :boot :note
  .boot : { *(.boot) . = ALIGN(4096); *(.boot.data) } :boot
  . = ALIGN(4096);
  . += KERNEL_BASE;
  __text_start = .;
  .text : AT(ADDR(.text) - KERNEL_BASE) { *(.text .text.*) } :text
  . = ALIGN(4096);
  __rodata_start = .;
  .rodata : AT(ADDR(.rodata) - KERNEL_BASE) { *(.rodata .rodata.*) } :rodata
  .eh_frame : AT(ADDR(.eh_frame) - KERNEL_BASE) { *(.eh_frame) *(.eh_frame_hdr) } :rodata
  . = ALIGN(4096);
  __data_start = .;
  .data : AT(ADDR(.data) - KERNEL_BASE) { *(.data .data.*) *(.got .got.*) } :data
  .bss : AT(ADDR(.bss) - KERNEL_BASE) { *(.bss .bss.*) *(COMMON) } :data
  . = ALIGN(4096);
  __kernel_end = .;
  /DISCARD/ : { *(.comment) *(.note.gnu*) }
}
