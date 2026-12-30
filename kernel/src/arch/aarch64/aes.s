// AES with 256 bits, with the processor's own instructions. The registers belong
// to the program that runs: they are put back.
.arch_extension fp
.arch_extension simd
.arch_extension aes

// arm_aes(round keys, block): encrypts one block in its place
.global arm_aes
arm_aes:
    stp q0, q1, [sp, #-32]!
    ldr q0, [x1]
    .rept 13
    ldr q1, [x0], #16
    aese v0.16b, v1.16b
    aesmc v0.16b, v0.16b
    .endr
    ldr q1, [x0], #16
    aese v0.16b, v1.16b
    ldr q1, [x0]
    eor v0.16b, v0.16b, v1.16b
    str q0, [x1]
    ldp q0, q1, [sp], #32
    ret

// XTS (IEEE 1619): each block is combined with a number before and after, which
// doubles from block to block. Eight at a time.
.macro xts name, step, mix
.global \name
\name:
    sub sp, sp, #288
    stp q0, q1, [sp, #128]
    stp q2, q3, [sp, #160]
    stp q4, q5, [sp, #192]
    stp q6, q7, [sp, #224]
    stp q16, q17, [sp, #256]
    ldp x9, x10, [x1]
    mov x13, #0x87
1:
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7
    stp x9, x10, [sp, #16 * \n]
    ldr q\n, [x2], #16
    // Twice the number: what falls out at the top comes back in below.
    and x11, x13, x10, asr #63
    extr x10, x10, x9, #63
    eor x9, x11, x9, lsl #1
    .endr
    mov x14, sp
    .irp v, v0.16b, v1.16b, v2.16b, v3.16b, v4.16b, v5.16b, v6.16b, v7.16b
    ldr q17, [x14], #16
    eor \v, \v, v17.16b
    .endr
    mov x12, x0
    .rept 13
    ldr q16, [x12], #16
    .irp v, v0.16b, v1.16b, v2.16b, v3.16b, v4.16b, v5.16b, v6.16b, v7.16b
    \step \v, v16.16b
    \mix \v, \v
    .endr
    .endr
    ldp q16, q17, [x12]
    mov x14, sp
    .irp v, v0.16b, v1.16b, v2.16b, v3.16b, v4.16b, v5.16b, v6.16b, v7.16b
    \step \v, v16.16b
    eor \v, \v, v17.16b
    .endr
    .irp v, v0.16b, v1.16b, v2.16b, v3.16b, v4.16b, v5.16b, v6.16b, v7.16b
    ldr q17, [x14], #16
    eor \v, \v, v17.16b
    .endr
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7
    str q\n, [x3], #16
    .endr
    subs x4, x4, #1
    b.ne 1b
    ldp q0, q1, [sp, #128]
    ldp q2, q3, [sp, #160]
    ldp q4, q5, [sp, #192]
    ldp q6, q7, [sp, #224]
    ldp q16, q17, [sp, #256]
    add sp, sp, #288
    ret
.endm
// (round keys, first number, from, to, times eight blocks)
xts arm_seal, aese, aesmc
xts arm_open, aesd, aesimc
