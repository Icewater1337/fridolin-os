// AES with 256 bits, with the processor's own instructions. The registers belong
// to the program that runs: they are put back.

// x86_aes(round keys, block): encrypts one block in its place
.global x86_aes
x86_aes:
    subq $40, %rsp
    movups %xmm0, (%rsp)
    movups %xmm1, 16(%rsp)
    movups (%rsi), %xmm0
    movups (%rdi), %xmm1
    pxor %xmm1, %xmm0
    .set r, 16
    .rept 13
    movups r(%rdi), %xmm1
    aesenc %xmm1, %xmm0
    .set r, r + 16
    .endr
    movups 224(%rdi), %xmm1
    aesenclast %xmm1, %xmm0
    movups %xmm0, (%rsi)
    movups (%rsp), %xmm0
    movups 16(%rsp), %xmm1
    addq $40, %rsp
    ret

// XTS (IEEE 1619): each block is combined with a number before and after, which
// doubles from block to block. Eight at a time.
.macro xts name, step, last
.global \name
\name:
    pushq %rbp
    movq %rsp, %rbp
    subq $320, %rsp
    andq $-16, %rsp
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10
    movaps %xmm\n, 128 + 16 * \n(%rsp)
    .endr
    movups (%rsi), %xmm9
1:
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7
    movaps %xmm9, 16 * \n(%rsp)
    movups 16 * \n(%rdx), %xmm\n
    pxor %xmm9, %xmm\n
    // Twice the number: what falls out at the top of each half goes on elsewhere.
    pshufd $0x13, %xmm9, %xmm10
    paddq %xmm9, %xmm9
    psrad $31, %xmm10
    pand xts_carry(%rip), %xmm10
    pxor %xmm10, %xmm9
    .endr
    movups (%rdi), %xmm8
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7
    pxor %xmm8, %xmm\n
    .endr
    .irp r, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13
    movups 16 * \r(%rdi), %xmm8
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7
    \step %xmm8, %xmm\n
    .endr
    .endr
    movups 224(%rdi), %xmm8
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7
    \last %xmm8, %xmm\n
    pxor 16 * \n(%rsp), %xmm\n
    movups %xmm\n, 16 * \n(%rcx)
    .endr
    addq $128, %rdx
    addq $128, %rcx
    decq %r8
    jnz 1b
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10
    movaps 128 + 16 * \n(%rsp), %xmm\n
    .endr
    leave
    ret
.endm
// (round keys, first number, from, to, times eight blocks)
xts x86_seal, aesenc, aesenclast
xts x86_open, aesdec, aesdeclast
.balign 16
xts_carry:
    .long 0x87, 0, 1, 0
