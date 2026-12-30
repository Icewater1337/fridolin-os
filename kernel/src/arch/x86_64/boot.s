// Entry from the virtual machine's direct kernel start (the PVH protocol):
// 32-bit protected mode, paging off, ebx = address of the start information.
.section .note.pvh, "a", @note
.balign 4
.long 4
.long 8
.long 18
.asciz "Xen"
.quad pvh_start

.section .boot, "awx"
// Entry from our loader, in the 64 bits of the firmware: rdi = address of the same
// start information, below 4 GB. Back to 32 bits first, so that nothing is left of
// how the firmware had set up the processor.
.code64
.global uefi_start
uefi_start:
    cli
    cld
    movl %edi, %ebx
    lgdt boot_gdtr
    pushq $0x18
    leaq 1f(%rip), %rax
    pushq %rax
    lretq
.code32
1:  movl $0x10, %eax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movl $0x11, %eax            // paging off
    movl %eax, %cr0
    movl $0xc0000080, %ecx      // and the 64 bits with it
    xorl %eax, %eax
    xorl %edx, %edx
    wrmsr
    movl %eax, %cr4

.global pvh_start
pvh_start:
    cld
    cli
    movl %ebx, %esi
    movl $boot_pml4, %eax
    movl %eax, %cr3
    movl %cr4, %eax
    orl $0x6a0, %eax            // PAE, PGE, OSFXSR, OSXMMEXCPT
    movl %eax, %cr4
    movl $0xc0000080, %ecx      // EFER: SCE, LME, NXE
    rdmsr
    orl $0x901, %eax
    wrmsr
    movl $0x80010033, %eax      // PG, WP, NE, ET, MP, PE
    movl %eax, %cr0
    lgdt boot_gdtr
    ljmp $0x08, $1f
.code64
1:  movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    xorl %eax, %eax
    movw %ax, %fs
    movw %ax, %gs
    movl %esi, %edi
    movabsq $boot_stack_top, %rsp
    xorl %ebp, %ebp
    movabsq $x86_start, %rax
    pushq $0
    jmpq *%rax

// Further processors come here from their 16-bit start.
.code32
ap32:
    movl $0x10, %eax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movl $boot_pml4, %eax
    movl %eax, %cr3
    movl %cr4, %eax
    orl $0x6a0, %eax
    movl %eax, %cr4
    movl $0xc0000080, %ecx
    rdmsr
    orl $0x901, %eax
    wrmsr
    movl $0x80010033, %eax
    movl %eax, %cr0
    ljmp $0x08, $1f
.code64
1:  movabsq $ap64, %rax
    jmpq *%rax

.balign 8
boot_gdt:
    .quad 0
    .quad 0x00af9b000000ffff
    .quad 0x00cf93000000ffff
    .quad 0x00cf9b000000ffff
boot_gdtr:
    .word 31
    .quad boot_gdt

// First page tables: 4 GB, seen at 0, at the direct map and at the kernel's base.
.section .boot.data, "aw"
.balign 4096
boot_pml4:
    .quad boot_pdpt + 3
    .fill 255, 8, 0
    .quad boot_pdpt + 3
    .fill 254, 8, 0
    .quad boot_pdpt_hi + 3
boot_pdpt:
    .quad boot_pd + 3
    .quad boot_pd + 0x1003
    .quad boot_pd + 0x2003
    .quad boot_pd + 0x3003
    .fill 508, 8, 0
boot_pdpt_hi:
    .fill 510, 8, 0
    .quad boot_pd + 3
    .quad 0
boot_pd:
    .set addr, 0
    .rept 2048
    .quad addr + 0x83
    .set addr, addr + 0x200000
    .endr

.section .bss
.balign 4096
.global boot_stack
boot_stack:
    .skip 65536
boot_stack_top:

.section .text
// ---- the start of a further processor ----
// The piece from x86_ap_first to x86_ap_last is copied to a page of the first
// megabyte. The processor starts there with cs = its address / 16.
.code16
.global x86_ap_first
x86_ap_first:
    cli
    cld
    lgdtl %cs:(ap_gdtr - x86_ap_first)
    movl %cr0, %eax
    orb $1, %al
    movl %eax, %cr0
    ljmpl $0x18, $ap32
ap_gdtr:
    .word 31
    .long boot_gdt
.global x86_ap_last
x86_ap_last:
.code64
ap64:
    movq x86_ap_root(%rip), %rax
    movq %rax, %cr3
    movq x86_ap_stack(%rip), %rsp
    movq x86_ap_id(%rip), %rdi
    xorl %eax, %eax
    movw %ax, %fs
    movw %ax, %gs
    xorl %ebp, %ebp
    pushq $0
    jmp x86_ap_start

// ---- system calls ----
.global x86_syscall_entry
.balign 16
x86_syscall_entry:
    swapgs
    movq %rsp, %gs:8
    movq %gs:0, %rsp
    pushq $0x2b
    pushq %gs:8
    pushq %r11
    pushq $0x33
    pushq %rcx
    pushq %rax
    pushq $0x100
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rax
    pushq %r8
    pushq %r9
    pushq %r10
    pushq %r11
    pushq %rbx
    pushq %rbp
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq %rsp, %rdi
    xorl %ebp, %ebp
    call x86_syscall
    testb %al, %al
    jz x86_trap_return
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbp
    popq %rbx
    popq %r11
    popq %r10
    popq %r9
    popq %r8
    popq %rax
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    movq 40(%rsp), %rsp
    swapgs
    sysretq

// ---- exceptions and interrupts ----
.balign 16
trap_common:
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rax
    pushq %r8
    pushq %r9
    pushq %r10
    pushq %r11
    pushq %rbx
    pushq %rbp
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    cld
    testb $3, 144(%rsp)
    jnz 2f
    // The way back itself failed: the program's gs was already in place.
    cmpq $x86_iret, 136(%rsp)
    jne 1f
2:  swapgs
1:  movq %rsp, %rdi
    call x86_trap
.global x86_trap_return
x86_trap_return:
    testb $3, 144(%rsp)
    jz 1f
    swapgs
1:  popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbp
    popq %rbx
    popq %r11
    popq %r10
    popq %r9
    popq %r8
    popq %rax
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    addq $16, %rsp
x86_iret:
    iretq

// One 16-byte stub for each of the 256 vectors.
.global x86_trap_stubs
.balign 16
x86_trap_stubs:
    .set vec, 0
    .rept 256
    .balign 16
    .if (vec == 8) || (vec == 10) || (vec == 11) || (vec == 12) || (vec == 13) || (vec == 14) || (vec == 17) || (vec == 21) || (vec == 29) || (vec == 30)
    .else
    pushq $0
    .endif
    pushq $vec
    jmp trap_common
    .set vec, vec + 1
    .endr

// ---- thread switch: x86_switch(save_old_sp, new_sp) ----
.global x86_switch
.balign 16
x86_switch:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq %rsp, (%rdi)
    movq %rsi, %rsp
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbx
    popq %rbp
    ret

.global x86_thread_start
x86_thread_start:
    movq %rsp, %rdi
    xorl %ebp, %ebp
    call x86_thread_begin
    jmp x86_trap_return

// ---- copies to and from programs: (dst, src, len) -> bytes not copied ----
// A fault anywhere between __ucopy_start and __ucopy_end continues at the fixup.
.global x86_ucopy
.balign 16
__ucopy_start:
x86_ucopy:
    movq %rdx, %rcx
    cmpb $0, x86_fast_rep(%rip)
    je 1f
    rep movsb
    movq %rcx, %rax
    ret
1:  cmpq $32, %rcx
    jb 3f
2:  movq (%rsi), %rax
    movq 8(%rsi), %r8
    movq 16(%rsi), %r9
    movq 24(%rsi), %r10
    movq %rax, (%rdi)
    movq %r8, 8(%rdi)
    movq %r9, 16(%rdi)
    movq %r10, 24(%rdi)
    addq $32, %rsi
    addq $32, %rdi
    subq $32, %rcx
    cmpq $32, %rcx
    jae 2b
3:  cmpq $8, %rcx
    jb 5f
4:  movq (%rsi), %rax
    movq %rax, (%rdi)
    addq $8, %rsi
    addq $8, %rdi
    subq $8, %rcx
    cmpq $8, %rcx
    jae 4b
5:  testq %rcx, %rcx
    jz 7f
6:  movb (%rsi), %al
    movb %al, (%rdi)
    incq %rsi
    incq %rdi
    decq %rcx
    jnz 6b
7:  xorl %eax, %eax
    ret
.global x86_uzero
x86_uzero:                      // (dst, len) -> bytes not cleared
    movq %rsi, %rcx
    xorl %eax, %eax
    rep stosb
    movq %rcx, %rax
    ret
// (ptr, out *value) -> 0, or not 0 after a fault
.global x86_uload
x86_uload:
    movl $1, %ecx
    movl (%rdi), %eax
    movl %eax, (%rsi)
    xorl %eax, %eax
    ret
// (ptr, expected, new, out *old) -> 0, or not 0 after a fault
.global x86_ucmpxchg
x86_ucmpxchg:
    movq %rcx, %r8                  // the fourth argument: rcx tells of faults
    movl %esi, %eax
    movl $1, %ecx
    lock cmpxchgl %edx, (%rdi)
    movl %eax, (%r8)
    xorl %ecx, %ecx
    movq %rcx, %rax
    ret
.global __ucopy_end
__ucopy_end:
.global x86_ucopy_fixup
x86_ucopy_fixup:
    movq %rcx, %rax
    ret
.global __ucopy_start

// ---- memory routines ----
// Emulators run "rep" instructions slowly, real processors run them fast.
.global memcpy
.balign 16
memcpy:
    movq %rdi, %rax
memcpy_go:
    movq %rdx, %rcx
    cmpq $16, %rcx
    jb 5f
    cmpb $0, x86_fast_rep(%rip)
    je 1f
    cmpq $256, %rcx
    jb 1f
    rep movsb
    ret
1:  subq $32, %rcx
    jb 3f
2:  movq (%rsi), %r8
    movq 8(%rsi), %r9
    movq 16(%rsi), %r10
    movq 24(%rsi), %r11
    movq %r8, (%rdi)
    movq %r9, 8(%rdi)
    movq %r10, 16(%rdi)
    movq %r11, 24(%rdi)
    addq $32, %rsi
    addq $32, %rdi
    subq $32, %rcx
    jae 2b
3:  addq $32, %rcx
4:  cmpq $8, %rcx
    jb 5f
    movq (%rsi), %r8
    movq %r8, (%rdi)
    addq $8, %rsi
    addq $8, %rdi
    subq $8, %rcx
    jmp 4b
5:  testq %rcx, %rcx
    jz 7f
6:  movb (%rsi), %r8b
    movb %r8b, (%rdi)
    incq %rsi
    incq %rdi
    decq %rcx
    jnz 6b
7:  ret

.global memmove
.balign 16
memmove:
    movq %rdi, %rax
    movq %rdi, %rcx
    subq %rsi, %rcx
    cmpq %rdx, %rcx
    jae memcpy_go
    // overlapping, destination above source: copy backwards
    movq %rdx, %rcx
    addq %rcx, %rsi
    addq %rcx, %rdi
1:  cmpq $8, %rcx
    jb 2f
    subq $8, %rsi
    subq $8, %rdi
    movq (%rsi), %r8
    movq %r8, (%rdi)
    subq $8, %rcx
    jmp 1b
2:  testq %rcx, %rcx
    jz 4f
3:  decq %rsi
    decq %rdi
    movb (%rsi), %r8b
    movb %r8b, (%rdi)
    decq %rcx
    jnz 3b
4:  ret

.global memset
.balign 16
memset:
    movq %rdi, %r9
    movzbl %sil, %eax
    movabsq $0x0101010101010101, %r8
    imulq %r8, %rax
    movq %rdx, %rcx
    cmpb $0, x86_fast_rep(%rip)
    je 1f
    cmpq $256, %rcx
    jb 1f
    rep stosb
    movq %r9, %rax
    ret
1:  subq $64, %rcx
    jb 3f
2:  movq %rax, (%rdi)
    movq %rax, 8(%rdi)
    movq %rax, 16(%rdi)
    movq %rax, 24(%rdi)
    movq %rax, 32(%rdi)
    movq %rax, 40(%rdi)
    movq %rax, 48(%rdi)
    movq %rax, 56(%rdi)
    addq $64, %rdi
    subq $64, %rcx
    jae 2b
3:  addq $64, %rcx
4:  cmpq $8, %rcx
    jb 5f
    movq %rax, (%rdi)
    addq $8, %rdi
    subq $8, %rcx
    jmp 4b
5:  testq %rcx, %rcx
    jz 7f
6:  movb %al, (%rdi)
    incq %rdi
    decq %rcx
    jnz 6b
7:  movq %r9, %rax
    ret
