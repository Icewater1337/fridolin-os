//! AMD's support for virtual machines, as volume 2 of the AMD64 Architecture
//! Programmer's Manual describes it, chapter 15. This file knows the
//! processor's side: the control block of a virtual processor, and the way in
//! and out. What the machine is made of is in `bucket.rs`.
use super::*;
use core::arch::global_asm;

const EFER: u32 = 0xc000_0080;
const VM_CR: u32 = 0xc001_0114;
const VM_HSAVE_PA: u32 = 0xc001_0117;
pub const EFER_SVME: u64 = 1 << 12;

/// Offsets in the control block.
pub mod at {
    pub const INTERCEPT_CR: usize = 0x00;
    pub const INTERCEPT_DR: usize = 0x04;
    pub const INTERCEPT_EXCEPTIONS: usize = 0x08;
    pub const INTERCEPT_1: usize = 0x0c;
    pub const INTERCEPT_2: usize = 0x10;
    pub const IO_MAP: usize = 0x40;
    pub const MSR_MAP: usize = 0x48;
    pub const ASID: usize = 0x58;
    pub const FLUSH: usize = 0x5c;
    pub const VIRTUAL_INTERRUPT: usize = 0x60;
    pub const SHADOW: usize = 0x68;
    pub const EXIT: usize = 0x70;
    pub const INFO_1: usize = 0x78;
    pub const INFO_2: usize = 0x80;
    pub const INFO_EVENT: usize = 0x88;
    pub const NESTED: usize = 0x90;
    pub const EVENT: usize = 0xa8;
    pub const NESTED_ROOT: usize = 0xb0;
    pub const NEXT_RIP: usize = 0xc8;
    // The state of the machine.
    pub const ES: usize = 0x400;
    pub const CS: usize = 0x410;
    pub const SS: usize = 0x420;
    pub const DS: usize = 0x430;
    pub const FS: usize = 0x440;
    pub const GS: usize = 0x450;
    pub const GDTR: usize = 0x460;
    pub const LDTR: usize = 0x470;
    pub const IDTR: usize = 0x480;
    pub const TR: usize = 0x490;
    pub const CPL: usize = 0x4cb;
    pub const EFER: usize = 0x4d0;
    pub const CR4: usize = 0x548;
    pub const CR3: usize = 0x550;
    pub const CR0: usize = 0x558;
    pub const DR7: usize = 0x560;
    pub const DR6: usize = 0x568;
    pub const RFLAGS: usize = 0x570;
    pub const RIP: usize = 0x578;
    pub const RSP: usize = 0x5d8;
    pub const RAX: usize = 0x5f8;
    pub const PAT: usize = 0x668;
}
/// Why the machine stopped.
pub mod exit {
    pub const WRITE_CR8: u64 = 0x18;
    pub const DEBUG: u64 = 0x41;
    pub const ALIGNMENT: u64 = 0x51;
    pub const BROKEN: u64 = 0x52;
    pub const INTERRUPT: u64 = 0x60; // or an NMI, or one for the firmware ...
    pub const INIT: u64 = 0x63;
    pub const RDPMC: u64 = 0x6f;
    pub const CPUID: u64 = 0x72;
    pub const INVD: u64 = 0x76;
    pub const HLT: u64 = 0x78;
    pub const IO: u64 = 0x7b;
    pub const MSR: u64 = 0x7c;
    pub const TASK_SWITCH: u64 = 0x7d;
    pub const SHUTDOWN: u64 = 0x7f;
    pub const CALL: u64 = 0x81;
    pub const ICEBP: u64 = 0x88;
    pub const WBINVD: u64 = 0x89;
    pub const XSETBV: u64 = 0x8d;
    pub const PAGE: u64 = 0x400;
    pub const REFUSED: u64 = u64::MAX;
}

/// What this processor can do: how many machines it can keep apart, and its
/// list of features. None if it has no such support, or the firmware locked it.
pub fn able() -> Option<(u32, u32)> {
    if cpuid(0x8000_0000, 0)[0] < 0x8000_000a || cpuid(0x8000_0001, 0)[2] & 4 == 0 || unsafe { rdmsr(VM_CR) } & 1 << 4 != 0 {
        return None;
    }
    let [_, asids, _, features] = cpuid(0x8000_000a, 0);
    (features & 1 != 0).then_some((asids, features)) // with a second set of page tables
}
/// Switches it on for this processor. `save` is a page it needs for itself.
pub unsafe fn enable(save: PhysAddr) {
    wrmsr(EFER, rdmsr(EFER) | EFER_SVME);
    wrmsr(VM_HSAVE_PA, save as u64);
}

/// The control block, a page the processor reads and writes.
pub struct Block(frame::Frame);
impl Block {
    pub fn new() -> Option<Block> {
        frame::Frame::zeroed().map(Block)
    }
    pub fn pa(&self) -> PhysAddr {
        self.0.pa()
    }
    #[inline]
    pub fn get<T: Copy>(&self, at: usize) -> T {
        unsafe { (self.0.ptr().add(at) as *const T).read_volatile() }
    }
    #[inline]
    pub fn set<T: Copy>(&self, at: usize, v: T) {
        unsafe { (self.0.ptr().add(at) as *mut T).write_volatile(v) }
    }
    pub fn segment(&self, at: usize, selector: u16, attributes: u16, limit: u32, base: u64) {
        self.set(at, selector);
        self.set(at + 2, attributes);
        self.set(at + 4, limit);
        self.set(at + 8, base);
    }
}

// x86_enter_machine(block, registers, own): runs the machine until something
// stops it. Interrupts for us stop it too; they are served right after, with
// our own segments back in place. Called and left with interrupts off.
//
// The registers: rbx rcx rdx rsi rdi rbp r8..r15. rax and rsp are in the block.
//
// The fourth argument says what need not be done, see `KNOWN` and `FREE`. For a real
// processor these are a few dozen cycles; where we are a guest ourselves each of these
// instructions is a trip out of our own machine.
global_asm!(
    r#"
.global x86_enter_machine
.balign 16
x86_enter_machine:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    pushq %rdx
    pushq %rsi
    testb $1, %cl
    jnz 1f
    movq %rdx, %rax
    vmsave %rax
1:
    testb $2, %cl
    jnz 1f
    clgi
1:
    movq %rdi, %rax
    vmload %rax
    movq %rsi, %r15
    movq 0(%r15), %rbx
    movq 8(%r15), %rcx
    movq 16(%r15), %rdx
    movq 24(%r15), %rsi
    movq 32(%r15), %rdi
    movq 40(%r15), %rbp
    movq 48(%r15), %r8
    movq 56(%r15), %r9
    movq 64(%r15), %r10
    movq 72(%r15), %r11
    movq 80(%r15), %r12
    movq 88(%r15), %r13
    movq 96(%r15), %r14
    movq 104(%r15), %r15
    // It counts only after the next instruction.
    sti
    vmrun %rax
    vmsave %rax
    pushq %r15
    movq 8(%rsp), %r15
    movq %rbx, 0(%r15)
    movq %rcx, 8(%r15)
    movq %rdx, 16(%r15)
    movq %rsi, 24(%r15)
    movq %rdi, 32(%r15)
    movq %rbp, 40(%r15)
    movq %r8, 48(%r15)
    movq %r9, 56(%r15)
    movq %r10, 64(%r15)
    movq %r11, 72(%r15)
    movq %r12, 80(%r15)
    movq %r13, 88(%r15)
    movq %r14, 96(%r15)
    popq %rax
    movq %rax, 104(%r15)
    popq %rsi
    popq %rax
    vmload %rax
    // Nothing of the machine's stays in the registers.
    xorl %ebx, %ebx
    xorl %ecx, %ecx
    xorl %edx, %edx
    xorl %esi, %esi
    xorl %edi, %edi
    xorl %ebp, %ebp
    xorl %r8d, %r8d
    xorl %r9d, %r9d
    xorl %r10d, %r10d
    xorl %r11d, %r11d
    xorl %r12d, %r12d
    xorl %r13d, %r13d
    xorl %r14d, %r14d
    xorl %r15d, %r15d
    stgi
    nop
    nop
    cli
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbx
    popq %rbp
    ret
"#,
    options(att_syntax)
);
/// Our own state is saved already, and has not changed.
pub const KNOWN: usize = 1;
/// No signal comes that cannot be held up with `cli` (an NMI).
pub const FREE: usize = 2;
extern "C" {
    pub fn x86_enter_machine(block: usize, registers: *mut [u64; 14], own: usize, how: usize);
}
