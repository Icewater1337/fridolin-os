/* Three parts, each with its own rights, and the list of addresses to correct. */
ENTRY(start)
PHDRS { text PT_LOAD FLAGS(5); rodata PT_LOAD FLAGS(4); data PT_LOAD FLAGS(6); dynamic PT_DYNAMIC; }
SECTIONS {
  . = 0x1000;
  .text : { *(.text .text.*) } :text
  . = ALIGN(4096);
  .rodata : { *(.rodata .rodata.*) } :rodata
  .rela.dyn : { *(.rela .rela.*) } :rodata
  .dynsym : { *(.dynsym) } :rodata
  .dynstr : { *(.dynstr) } :rodata
  .hash : { *(.hash) } :rodata
  .gnu.hash : { *(.gnu.hash) } :rodata
  . = ALIGN(4096);
  .data : { *(.data.rel.ro .data.rel.ro.*) *(.got .got.*) *(.data .data.*) } :data
  .dynamic : { *(.dynamic) } :data :dynamic
  .bss : { *(.bss .bss.*) *(COMMON) } :data
  /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}
