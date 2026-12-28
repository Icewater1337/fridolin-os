// Entry with the boot protocol for flat ARM images: memory management off,
// x0 = address of the device tree, loaded at a 2 MB border.
.macro mmu_on // needs the first tables in x5 and x7; changes x1 to x3
    ldr x1, =0x04ff             // 0: ordinary memory, 1: devices
    msr mair_el1, x1
    // 48-bit addresses on both sides, 4 KB pages, cached walks, 16-bit
    // address space numbers, top byte of program addresses ignored.
    ldr x1, =0x30b5103510
    mrs x2, id_aa64mmfr0_el1
    and x2, x2, #7
    mov x3, #5
    cmp x2, x3
    csel x2, x2, x3, lo
    orr x1, x1, x2, lsl #32
    msr tcr_el1, x1
    msr ttbr0_el1, x5
    msr ttbr1_el1, x7
    dsb sy
    isb
    tlbi vmalle1
    ic iallu
    dsb sy
    isb
    ldr x1, =0x3455d99d         // memory management and caches on
    msr sctlr_el1, x1
    isb
.endm

.section .head, "ax"
.global _start
_start:
    b boot
    .long 0
    .quad 0                     // offset from the 2 MB border
    .quad __image_size
    .quad 0xa                   // little endian, 4 KB pages, anywhere in memory
    .quad 0, 0, 0
    .ascii "ARM\x64"
    .long 0
boot:
    msr daifset, #15
    mov x19, x0
    adr x20, _start             // where we really are
    // Clear what is not in the image.
    ldr x1, =__bss_start
    ldr x2, =__kernel_end
    ldr x3, =_start
    sub x4, x20, x3
    add x1, x1, x4
    add x2, x2, x4
1:  stp xzr, xzr, [x1], #16
    cmp x1, x2
    b.lo 1b
    // First tables: 512 GB as they are, seen at 0 and at the direct map, and
    // 1 GB from the kernel's place at the kernel's address.
    adrp x5, boot_l0
    adrp x6, boot_l1
    adrp x7, boot_l0_hi
    adrp x8, boot_l1_hi
    adrp x9, boot_l2_hi
    orr x10, x6, #3
    str x10, [x5]
    str x10, [x7, #256 * 8]
    orr x10, x8, #3
    str x10, [x7, #511 * 8]
    orr x10, x9, #3
    str x10, [x8, #510 * 8]
    mov x10, #0x705             // block, used, shareable, device memory
    str x10, [x6]
    mov x10, #0x701             // ordinary memory
    mov x11, #1
2:  orr x12, x10, x11, lsl #30
    str x12, [x6, x11, lsl #3]
    add x11, x11, #1
    cmp x11, #512
    b.lo 2b
    mov x11, #0
3:  add x12, x20, x11, lsl #21
    orr x12, x12, x10
    str x12, [x9, x11, lsl #3]
    add x11, x11, #1
    cmp x11, #512
    b.lo 3b
    mmu_on
    ldr x1, =4f
    br x1
4:  msr spsel, #1
    ldr x1, =boot_stack_top
    mov sp, x1
    mov x29, xzr
    mov x30, xzr
    mov x0, x19
    mov x1, x20
    b arm_start
    .ltorg

// A further processor: memory management off, x0 = its number. It uses the
// first tables for its first steps, too.
.global arm_ap_entry
arm_ap_entry:
    msr daifset, #15
    mov x19, x0
    adrp x5, boot_l0
    adrp x7, boot_l0_hi
    mmu_on
    ldr x1, =5f
    br x1
5:  msr spsel, #1
    ldr x1, =arm_ap_root
    ldr x1, [x1]
    msr ttbr1_el1, x1
    isb
    tlbi vmalle1
    dsb nsh
    isb
    // Its own stack; for finding that one, a small one that the processors
    // use one after the other.
    ldr x1, =ap_stack_top
    mov sp, x1
    mov x29, xzr
    mov x30, xzr
    mov x0, x19
    bl arm_ap_stack
    mov sp, x0
    mov x0, x19
    mov x30, xzr
    b arm_ap_start
    .ltorg

.section .bss
.balign 4096
boot_l0: .skip 4096
boot_l1: .skip 4096
boot_l0_hi: .skip 4096
boot_l1_hi: .skip 4096
boot_l2_hi: .skip 4096
boot_stack: .skip 65536
boot_stack_top: .skip 4096
ap_stack_top:

.section .text
// ---- exceptions and interrupts: 16 kinds, 128 bytes each ----
.balign 2048
.global arm_vectors
arm_vectors:
    .set kind, 0
    .rept 16
    .balign 128
    sub sp, sp, #304
    stp x0, x1, [sp]
    mov x1, #kind
    b trap_common
    .set kind, kind + 1
    .endr
.balign 128
trap_common:
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    mrs x9, sp_el0
    mrs x10, elr_el1
    mrs x11, spsr_el1
    stp x30, x9, [sp, #240]
    stp x10, x11, [sp, #256]
    stp x8, x0, [sp, #272]      // the number and first value of a call
    mov x0, sp
    mov x29, xzr
    bl arm_trap
.global arm_trap_return
arm_trap_return:
    ldp x10, x11, [sp, #256]
    ldp x30, x9, [sp, #240]
    msr sp_el0, x9
    msr elr_el1, x10
    msr spsr_el1, x11
    ldp x0, x1, [sp]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    add sp, sp, #304
    eret

// ---- thread switch: arm_switch(save_old_sp, new_sp) ----
.global arm_switch
.balign 16
arm_switch:
    sub sp, sp, #96
    stp x19, x20, [sp]
    stp x21, x22, [sp, #16]
    stp x23, x24, [sp, #32]
    stp x25, x26, [sp, #48]
    stp x27, x28, [sp, #64]
    stp x29, x30, [sp, #80]
    mov x9, sp
    str x9, [x0]
    mov sp, x1
    ldp x19, x20, [sp]
    ldp x21, x22, [sp, #16]
    ldp x23, x24, [sp, #32]
    ldp x25, x26, [sp, #48]
    ldp x27, x28, [sp, #64]
    ldp x29, x30, [sp, #80]
    add sp, sp, #96
    ret
.global arm_thread_start
arm_thread_start:
    mov x0, sp
    bl arm_thread_begin
    b arm_trap_return

// ---- floating point and vector registers ----
.arch_extension fp
.arch_extension simd
.global arm_fpu_save
arm_fpu_save:
    stp q0, q1, [x0]
    stp q2, q3, [x0, #32]
    stp q4, q5, [x0, #64]
    stp q6, q7, [x0, #96]
    stp q8, q9, [x0, #128]
    stp q10, q11, [x0, #160]
    stp q12, q13, [x0, #192]
    stp q14, q15, [x0, #224]
    stp q16, q17, [x0, #256]
    stp q18, q19, [x0, #288]
    stp q20, q21, [x0, #320]
    stp q22, q23, [x0, #352]
    stp q24, q25, [x0, #384]
    stp q26, q27, [x0, #416]
    stp q28, q29, [x0, #448]
    stp q30, q31, [x0, #480]
    mrs x1, fpsr
    mrs x2, fpcr
    add x0, x0, #512
    stp w1, w2, [x0]
    ret
.global arm_fpu_load
arm_fpu_load:
    ldp q0, q1, [x0]
    ldp q2, q3, [x0, #32]
    ldp q4, q5, [x0, #64]
    ldp q6, q7, [x0, #96]
    ldp q8, q9, [x0, #128]
    ldp q10, q11, [x0, #160]
    ldp q12, q13, [x0, #192]
    ldp q14, q15, [x0, #224]
    ldp q16, q17, [x0, #256]
    ldp q18, q19, [x0, #288]
    ldp q20, q21, [x0, #320]
    ldp q22, q23, [x0, #352]
    ldp q24, q25, [x0, #384]
    ldp q26, q27, [x0, #416]
    ldp q28, q29, [x0, #448]
    ldp q30, q31, [x0, #480]
    add x0, x0, #512
    ldp w1, w2, [x0]
    msr fpsr, x1
    msr fpcr, x2
    ret

// ---- copies to and from programs: (dst, src, len) -> bytes not copied ----
// A fault anywhere between __ucopy_start and __ucopy_end continues at the
// fixup; x9 holds what is left.
.balign 16
.global __ucopy_start
__ucopy_start:
.global arm_ucopy
arm_ucopy:
    mov x9, x2
1:  cmp x9, #64
    b.lo 2f
    ldp x3, x4, [x1]
    ldp x5, x6, [x1, #16]
    ldp x7, x8, [x1, #32]
    ldp x10, x11, [x1, #48]
    stp x3, x4, [x0]
    stp x5, x6, [x0, #16]
    stp x7, x8, [x0, #32]
    stp x10, x11, [x0, #48]
    add x1, x1, #64
    add x0, x0, #64
    sub x9, x9, #64
    b 1b
2:  cmp x9, #8
    b.lo 3f
    ldr x3, [x1]
    str x3, [x0]
    add x1, x1, #8
    add x0, x0, #8
    sub x9, x9, #8
    b 2b
3:  cbz x9, 4f
    ldrb w3, [x1], #1
    strb w3, [x0], #1
    sub x9, x9, #1
    b 3b
4:  mov x0, xzr
    ret
.global arm_uzero
arm_uzero:                      // (dst, len)
    mov x9, x1
1:  cmp x9, #16
    b.lo 2f
    stp xzr, xzr, [x0], #16
    sub x9, x9, #16
    b 1b
2:  cbz x9, 3f
    strb wzr, [x0], #1
    sub x9, x9, #1
    b 2b
3:  mov x0, xzr
    ret
// (ptr, out *value) -> 0, or not 0 after a fault
.global arm_uload
arm_uload:
    mov x9, #1
    ldar w4, [x0]
    str w4, [x1]
    mov x0, xzr
    ret
// (ptr, expected, new, out *old) -> 0, or not 0 after a fault
.global arm_ucmpxchg
arm_ucmpxchg:
    mov x9, #1
1:  ldaxr w4, [x0]
    cmp w4, w1
    b.ne 2f
    stlxr w5, w2, [x0]
    cbnz w5, 1b
    b 3f
2:  clrex
3:  str w4, [x3]
    mov x0, xzr
    ret
.global __ucopy_end
__ucopy_end:
.global arm_ucopy_fixup
arm_ucopy_fixup:
    mov x0, x9
    ret

// ---- memory routines ----
.global memcpy
.balign 16
memcpy:
    mov x3, x0
memcpy_go:
    subs x2, x2, #64
    b.lo 2f
1:  ldp x4, x5, [x1]
    ldp x6, x7, [x1, #16]
    ldp x8, x9, [x1, #32]
    ldp x10, x11, [x1, #48]
    add x1, x1, #64
    stp x4, x5, [x3]
    stp x6, x7, [x3, #16]
    stp x8, x9, [x3, #32]
    stp x10, x11, [x3, #48]
    add x3, x3, #64
    subs x2, x2, #64
    b.hs 1b
2:  add x2, x2, #64
3:  cmp x2, #8
    b.lo 4f
    ldr x4, [x1], #8
    str x4, [x3], #8
    sub x2, x2, #8
    b 3b
4:  cbz x2, 5f
    ldrb w4, [x1], #1
    strb w4, [x3], #1
    sub x2, x2, #1
    b 4b
5:  ret

.global memmove
.balign 16
memmove:
    mov x3, x0
    sub x4, x0, x1
    cmp x4, x2
    b.hs memcpy_go
    // overlapping, destination above source: copy backwards
    add x1, x1, x2
    add x3, x3, x2
1:  cmp x2, #16
    b.lo 2f
    ldp x4, x5, [x1, #-16]!
    stp x4, x5, [x3, #-16]!
    sub x2, x2, #16
    b 1b
2:  cbz x2, 3f
    ldrb w4, [x1, #-1]!
    strb w4, [x3, #-1]!
    sub x2, x2, #1
    b 2b
3:  ret

.global memset
.balign 16
memset:
    mov x3, x0
    and w1, w1, #255
    mov x4, #0x0101010101010101
    mul x1, x1, x4
    subs x2, x2, #64
    b.lo 2f
1:  stp x1, x1, [x3]
    stp x1, x1, [x3, #16]
    stp x1, x1, [x3, #32]
    stp x1, x1, [x3, #48]
    add x3, x3, #64
    subs x2, x2, #64
    b.hs 1b
2:  add x2, x2, #64
3:  cmp x2, #8
    b.lo 4f
    str x1, [x3], #8
    sub x2, x2, #8
    b 3b
4:  cbz x2, 5f
    strb w1, [x3], #1
    sub x2, x2, #1
    b 4b
5:  ret
