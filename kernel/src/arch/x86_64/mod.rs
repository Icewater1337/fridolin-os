//! x86-64: start, memory, traps, clocks, the serial port.
mod acpi;
pub mod bucket;
mod calls;
pub mod inside;
mod machine;
pub mod pte;
mod sig;
pub mod svm;
pub use calls::{call_number, epoll_event, epoll_event_from, stat_bytes, EPOLL_EVENT_SIZE, O_DIRECT, O_DIRECTORY, O_LARGEFILE, O_NOFOLLOW};
pub use inside::{be_thrifty, give_way, inside};
pub use machine::*;
pub use sig::{pop_signal, push_signal, RED_ZONE};

use super::{PhysAddr, USER_TOP};
use crate::errno::*;
use crate::mm::{frame, pagetable::PageTable, space, PAGE};
use crate::proc::{self, Thread};
use crate::sched;
use crate::smp::{self, Cpu};
use crate::sync::{Global, Var};
use core::arch::{asm, global_asm};

global_asm!(include_str!("boot.s"), options(att_syntax));
global_asm!(include_str!("aes.s"), options(att_syntax));

pub const NAME: &str = "x86-64";
pub const PLATFORM: &str = "x86_64";
pub const ELF_MACHINE: u16 = 62;
pub const USER_ROOT_ENTRIES: usize = 256;
const DIRECT: usize = 0xffff_8000_0000_0000;
const KERNEL_BASE: usize = 0xffff_ffff_8000_0000;

#[inline]
pub fn phys_to_virt(pa: PhysAddr) -> usize {
    pa + DIRECT
}
#[inline]
pub fn virt_to_phys(va: usize) -> PhysAddr {
    if va >= KERNEL_BASE {
        va - KERNEL_BASE
    } else {
        va - DIRECT
    }
}

#[repr(C)]
pub struct TrapFrame {
    pub r15: usize,
    pub r14: usize,
    pub r13: usize,
    pub r12: usize,
    pub rbp: usize,
    pub rbx: usize,
    pub r11: usize,
    pub r10: usize,
    pub r9: usize,
    pub r8: usize,
    pub rax: usize,
    pub rcx: usize,
    pub rdx: usize,
    pub rsi: usize,
    pub rdi: usize,
    pub vec: usize,
    pub err: usize, // for system calls: their number
    pub rip: usize,
    pub cs: usize,
    pub rflags: usize,
    pub rsp: usize,
    pub ss: usize,
}
impl TrapFrame {
    pub fn pc(&self) -> usize {
        self.rip
    }
    pub fn set_pc(&mut self, v: usize) {
        self.rip = v
    }
    pub fn sp(&self) -> usize {
        self.rsp
    }
    pub fn call(&self) -> usize {
        self.err
    }
    pub fn args(&self) -> [usize; 6] {
        [self.rdi, self.rsi, self.rdx, self.r10, self.r8, self.r9]
    }
    pub fn set_ret(&mut self, v: usize) {
        self.rax = v
    }
    /// Back to the instruction that made the system call.
    pub fn restart_call(&mut self) {
        self.rax = self.err;
        self.rip -= 2;
    }
    /// The state a new program starts with.
    pub fn start(&mut self, entry: usize, sp: usize) {
        *self = TrapFrame { rip: entry, rsp: sp, cs: 0x33, ss: 0x2b, rflags: 0x202, ..unsafe { core::mem::zeroed() } };
    }
}

extern "C" {
    fn x86_syscall_entry();
    fn x86_trap_stubs();
    fn x86_thread_start();
    fn x86_switch(save: *mut usize, sp: usize);
    fn x86_ucopy(dst: usize, src: usize, len: usize) -> usize;
    fn x86_uzero(dst: usize, len: usize) -> usize;
    fn x86_uload(p: usize, seen: *mut u32) -> usize;
    fn x86_ucmpxchg(p: usize, old: u32, new: u32, seen: *mut u32) -> usize;
    fn x86_ucopy_fixup();
    static __ucopy_start: u8;
    static __ucopy_end: u8;
    static __text_start: u8;
    static __rodata_start: u8;
    static __data_start: u8;
    static __kernel_end: u8;
    static x86_ap_first: u8;
    static x86_ap_last: u8;
}
#[no_mangle]
static mut x86_fast_rep: u8 = 0;

pub fn cpuid(leaf: u32, sub: u32) -> [u32; 4] {
    let r = core::arch::x86_64::__cpuid_count(leaf, sub);
    [r.eax, r.ebx, r.ecx, r.edx]
}
pub unsafe fn wrmsr(m: u32, v: u64) {
    asm!("wrmsr", in("ecx") m, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack));
}
unsafe fn rdmsr(m: u32) -> u64 {
    let (a, d): (u32, u32);
    asm!("rdmsr", in("ecx") m, out("eax") a, out("edx") d, options(nostack));
    (d as u64) << 32 | a as u64
}

// ---- processor tables ----
#[repr(C, packed)]
struct Tss {
    r0: u32,
    rsp0: u64,
    rsp12: [u64; 2],
    r1: u64,
    ist: [u64; 7],
    r2: [u16; 5],
    iomap: u16,
}
/// A processor's own part. The first three have a fixed place.
#[repr(C)]
pub struct PerCpu {
    stack_top: Var<usize>, // %gs:0
    user_sp: Var<usize>,   // %gs:8
    this: Var<usize>,      // %gs:16, the address of all this
    number: Var<u32>,      // of its interrupt controller
    fault_stack: Var<usize>,
    whose: Var<u32>, // the cell whose program or bucket ran here last, plus one
    tss: Global<Tss>,
    gdt: Global<[u64; 10]>,
}
impl PerCpu {
    pub const fn new() -> PerCpu {
        PerCpu {
            stack_top: Var::new(0),
            user_sp: Var::new(0),
            this: Var::new(0),
            number: Var::new(0),
            fault_stack: Var::new(0),
            whose: Var::new(0),
            tss: Global::new(Tss { r0: 0, rsp0: 0, rsp12: [0; 2], r1: 0, ist: [0; 7], r2: [0; 5], iomap: 104 }),
            gdt: Global::new(GDT),
        }
    }
}
#[inline]
pub fn this_cpu() -> *const Cpu {
    let p;
    unsafe { asm!("mov {}, gs:[16]", out(reg) p, options(nostack, preserves_flags)) };
    p
}
const GDT: [u64; 10] = [
    0,
    0x00cf9b000000ffff, // 0x08
    0x00af9b000000ffff, // 0x10 kernel code
    0x00cf93000000ffff, // 0x18 kernel data
    0x00cffb000000ffff, // 0x20 32-bit programs, unused
    0x00cff3000000ffff, // 0x28 program data
    0x00affb000000ffff, // 0x30 program code
    0,
    0,
    0,
];
#[repr(align(16))]
struct Idt([[u64; 2]; 256]);
static IDT: Global<Idt> = Global::new(Idt([[0; 2]; 256]));
#[repr(align(16))]
#[allow(dead_code)]
struct FaultStack([u8; 16384]);
/// For double faults, when the ordinary stack cannot be trusted. The other
/// processors get theirs when they start.
static FAULT_STACK: Global<FaultStack> = Global::new(FaultStack([0; 16384]));

unsafe fn tables(c: &Cpu) {
    let a = &c.arch;
    a.this.set(c as *const Cpu as usize);
    let tss = a.tss.get() as *const _ as u64;
    a.tss.get().ist[0] = a.fault_stack.get() as u64 + 16384;
    let g = a.gdt.get();
    g[8] = 103 | (tss & 0xffffff) << 16 | 0x89 << 40 | (tss >> 24 & 0xff) << 56;
    g[9] = tss >> 32;
    let gdtr = (79u128) | (g.as_ptr() as u128) << 16;
    asm!("lgdt [{}]", in(reg) &gdtr);
    asm!("push 0x10", "lea {t}, [rip + 2f]", "push {t}", "retfq", "2:",
         "mov ds, {d:x}", "mov es, {d:x}", "mov ss, {d:x}", "mov fs, {z:x}", "mov gs, {z:x}",
         t = out(reg) _, d = in(reg) 0x18, z = in(reg) 0);
    asm!("ltr {:x}", in(reg) 0x40);
    for v in (0..256usize).filter(|_| c.id.get() == 0) {
        let h = x86_trap_stubs as *const () as u64 + 16 * v as u64;
        let dpl = if v == 3 { 3 } else { 0 };
        let ist = if v == 8 || v == 2 { 1 } else { 0 };
        IDT.get().0[v] = [h & 0xffff | 0x10 << 16 | ist << 32 | (0x8e | dpl << 5) << 40 | (h >> 16 & 0xffff) << 48, h >> 32];
    }
    let idtr = (4095u128) | (IDT.get() as *const _ as u128) << 16;
    asm!("lidt [{}]", in(reg) &idtr);
    wrmsr(0xc0000101, c as *const Cpu as u64);
    wrmsr(0xc0000102, 0);
    wrmsr(0xc0000081, 0x0023_0010 << 32); // STAR
    wrmsr(0xc0000082, x86_syscall_entry as *const () as u64); // LSTAR
    wrmsr(0xc0000084, 0x47700); // flags cleared on entry
}

// ---- features ----
static SMAP: Var<bool> = Var::new(false);
static XSIZE: Var<usize> = Var::new(0);
static XMASK: Var<u64> = Var::new(0);
static KEYS: Var<bool> = Var::new(false);
/// Can the processor forget what it has learned about jumps?
static BARRIER: Var<bool> = Var::new(false);

unsafe fn features() {
    // "TCGTCGTCGTCG": copies in one instruction are slow there.
    let hv = cpuid(1, 0)[2] >> 31 != 0 && cpuid(0x4000_0000, 0)[1..] == [0x5447_4354, 0x4354_4743, 0x4743_5447];
    let l7 = cpuid(7, 0);
    KEYS.set(l7[2] & 1 << 3 != 0);
    let top = cpuid(0x8000_0000, 0)[0];
    let more = if top >= 0x8000_0008 { cpuid(0x8000_0008, 0)[1] } else { 0 };
    BARRIER.set(more & 1 << 12 != 0);
    if more & 1 << 15 != 0 {
        // The two halves of a core do not learn about jumps from each other.
        wrmsr(0x48, 2);
    }
    if top >= 0x8000_0021 && cpuid(0x8000_0021, 0)[0] & 1 << 8 != 0 {
        // What programs and machines taught it does not count in the kernel.
        wrmsr(0xc000_0080, rdmsr(0xc000_0080) | 1 << 21);
    }
    x86_fast_rep = (!hv && l7[1] & 1 << 9 != 0) as u8;
    if !inside() {
        // The kinds of memory that page tables can name: the usual ones, and as the
        // fifth "write combining" for the screen.
        wrmsr(0x277, 0x0007_0401_0007_0406);
    }
    let mut cr4: usize;
    asm!("mov {}, cr4", out(reg) cr4);
    assert!(cpuid(1, 0)[2] & 1 << 26 != 0, "this processor has no XSAVE; in QEMU use -cpu max or -cpu host");
    cr4 |= 1 << 18;
    if l7[1] & 1 << 7 != 0 {
        cr4 |= 1 << 20; // the kernel never runs program pages
    }
    if l7[1] & 1 << 20 != 0 {
        cr4 |= 1 << 21; // and touches them only on purpose
        SMAP.set(true);
    }
    if l7[2] & 1 << 2 != 0 {
        cr4 |= 1 << 11; // UMIP
    }
    asm!("mov cr4, {}", in(reg) cr4);
    // x87, SSE, AVX and, where present, the three parts of AVX-512.
    let can = cpuid(0xd, 0);
    let mut mask = (can[0] as u64) & 7;
    if can[0] & 0xe0 == 0xe0 {
        mask |= 0xe0;
    }
    asm!("xsetbv", in("ecx") 0, in("eax") mask as u32, in("edx") 0);
    let size = cpuid(0xd, 0)[1] as usize;
    assert!(size <= PAGE, "register state of {} bytes", size);
    XMASK.set(mask);
    XSIZE.set(size);
}

// ---- floating point and vector registers ----
pub fn fpu_init(p: *mut u8) {
    unsafe {
        *(p as *mut u16) = 0x37f;
        *(p.add(24) as *mut u32) = 0x1f80;
    }
}
fn xsave(p: *mut u8) {
    unsafe { asm!("xsave64 [{}]", in(reg) p, in("eax") u32::MAX, in("edx") u32::MAX, options(nostack)) }
}
fn xrstor(p: *const u8) {
    unsafe { asm!("xrstor64 [{}]", in(reg) p, in("eax") u32::MAX, in("edx") u32::MAX, options(nostack)) }
}
unsafe fn xsetbv(v: u64) {
    asm!("xsetbv", in("ecx") 0, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack));
}
/// Memory keys are used by nobody here. A machine could still leave something
/// in their register for the next one.
fn no_keys() {
    if KEYS.get() {
        unsafe {
            asm!("mov {t}, cr4", "bts {t}, 22", "mov cr4, {t}", "wrpkru", "btr {t}, 22", "mov cr4, {t}",
                 t = out(reg) _, in("eax") 0, in("ecx") 0, in("edx") 0, options(nostack));
        }
    }
}
/// The registers of the running thread, for its new child.
pub fn fpu_copy(p: *mut u8) {
    xsave(p);
}
/// A new program starts with clean registers.
pub fn fpu_reset() {
    let t = sched::current();
    unsafe { core::ptr::write_bytes(t.fpu.ptr(), 0, PAGE) };
    fpu_init(t.fpu.ptr());
    xrstor(t.fpu.ptr());
}

// ---- threads ----
pub struct Tls {
    pub fs: Var<u64>,
    pub gs: Var<u64>,
}
impl Tls {
    pub fn new() -> Tls {
        Tls { fs: Var::new(0), gs: Var::new(0) }
    }
    pub fn copy(&self) -> Tls {
        Tls { fs: Var::new(self.fs.get()), gs: Var::new(self.gs.get()) }
    }
    pub fn load(&self) {
        unsafe {
            wrmsr(0xc0000100, self.fs.get());
            wrmsr(0xc0000102, self.gs.get());
        }
    }
    pub fn reset(&self) {
        self.fs.set(0);
        self.gs.set(0);
        self.load();
    }
}
/// Lays out the kernel stack of a new thread so that the first switch to it
/// ends in the program, right behind the clone call.
pub fn new_stack_frame(t: &Thread, f: &TrapFrame, sp: Option<usize>, tls: Option<usize>) -> usize {
    let at = t.stack_top() - core::mem::size_of::<TrapFrame>();
    unsafe {
        core::ptr::copy_nonoverlapping(f, at as *mut TrapFrame, 1);
        let n = &mut *(at as *mut TrapFrame);
        n.rax = 0;
        if let Some(s) = sp {
            n.rsp = s;
        }
        if let Some(v) = tls {
            t.tls.fs.set(v as u64);
        }
        let s = at as *mut usize;
        *s.sub(1) = x86_thread_start as *const () as usize;
        for i in 2..8 {
            *s.sub(i) = 0;
        }
        s.sub(7) as usize
    }
}
/// Before the way back to the program. The processor refuses an address that
/// cannot exist not in the program but on the way there, still in the kernel.
/// Emulated processors do not check that.
fn before_user(f: &mut TrapFrame) {
    loop {
        proc::before_user(f);
        if (f.rip as isize) << 16 >> 16 == f.rip as isize {
            return;
        }
        crate::signal::fault(crate::signal::Info::fault(crate::signal::SIGSEGV, 0x80, 0));
    }
}
#[no_mangle]
extern "C" fn x86_thread_begin(f: &mut TrapFrame) {
    sched::after_switch();
    if f.cs == 0 {
        proc::kernel_job();
        crate::exec::init(f);
    }
    before_user(f);
    smp::leave();
}
unsafe fn load(t: &Thread) {
    let top = t.stack_top();
    let c = smp::me();
    c.arch.stack_top.set(top);
    c.arch.tss.get().rsp0 = top as u64;
    use_root(t.root.get());
    if t.is_idle() {
        return;
    }
    if t.proc.pid > 0 {
        runs_for(t.proc.cell_id()); // the kernel's own threads learn from nobody
    }
    t.tls.load();
    // After a short sleep the registers are often still there.
    let me = t as *const Thread as usize;
    if c.fpu.replace(me) != me || t.fpu_cpu.get() != c.id.get() {
        xrstor(t.fpu.ptr());
        t.fpu_cpu.set(c.id.get());
    }
}
/// A program or a machine of this cell runs here from now on. It must not be led
/// astray by what the processor has learned about jumps from somebody else.
fn runs_for(cell: u16) {
    let whose = &smp::me().arch.whose;
    if whose.replace(cell as u32 + 1) != cell as u32 + 1 && BARRIER.get() {
        unsafe { wrmsr(0x49, 1) };
    }
}
/// `i` if it is below `n`, else 0: also while the processor still guesses how a
/// comparison before this ended. For numbers that come from programs.
#[inline]
pub fn below(i: usize, n: usize) -> usize {
    let r;
    unsafe { asm!("cmp {i}, {n}", "sbb {r}, {r}", "and {r}, {i}", i = in(reg) i, n = in(reg) n, r = out(reg) r, options(pure, nomem, nostack)) };
    r
}
pub unsafe fn switch(old: &Thread, new: &Thread) {
    old.check_stack();
    bucket::home();
    if old.state.get() != sched::State::Dead && !old.is_idle() {
        xsave(old.fpu.ptr());
    }
    load(new);
    x86_switch(&old.ksp as *const _ as *mut usize, new.ksp.get());
}

// ---- traps ----
fn exception(f: &mut TrapFrame, sig: i32, code: i32, addr: usize) {
    if f.cs & 3 == 0 {
        panic!("exception {} (error {:#x}) at {:#x}, address {:#x}", f.vec, f.err, f.rip, addr);
    }
    crate::signal::fault(crate::signal::Info::fault(sig, code, addr));
}
fn page_fault(f: &mut TrapFrame) {
    let va: usize;
    unsafe { asm!("mov {}, cr2", out(reg) va) };
    if SMAP.get() {
        // It may have come from a copy; whoever runs next must not inherit
        // the permission. The way back restores it.
        unsafe { asm!("clac", options(nostack)) };
    }
    let want = if f.err & 2 != 0 {
        space::W
    } else if f.err & 16 != 0 {
        space::X
    } else {
        space::R
    };
    let user = f.cs & 3 != 0;
    let copy = (&raw const __ucopy_start as usize..&raw const __ucopy_end as usize).contains(&f.rip);
    let r = if va < USER_TOP && (user || copy) {
        space::serve(va, want)
    } else {
        Err(space::Fault::NotMapped)
    };
    let Err(e) = r else { return };
    if copy && !user {
        if matches!(e, space::Fault::NoMemory) {
            proc::out_of_memory();
        }
        f.rip = x86_ucopy_fixup as *const () as usize;
        return;
    }
    let (sig, code) = match e {
        space::Fault::NotMapped => (crate::signal::SIGSEGV, 1),
        space::Fault::Denied => (crate::signal::SIGSEGV, 2),
        space::Fault::NoMemory if user => {
            proc::out_of_memory();
            return;
        }
        _ => (crate::signal::SIGBUS, 2),
    };
    exception(f, sig, code, va);
}
#[no_mangle]
extern "C" fn x86_trap(f: &mut TrapFrame) {
    use crate::signal::*;
    match f.vec {
        // Another processor waits for this answer, and holds the lock.
        ASK => {
            eoi();
            return smp::answer();
        }
        2 => stop(),
        _ => {}
    }
    let user = f.cs & 3 != 0;
    // In the kernel only an idle thread is interrupted, which has left the
    // lock. A fault there comes from a copy, with the lock held.
    let enter = user || matches!(f.vec, TIMER_VECTOR | SERIAL_VECTOR | KICK | 255 | LINES..LINES_END);
    if enter {
        smp::enter();
    }
    match f.vec {
        14 => page_fault(f),
        TIMER_VECTOR => {
            eoi();
            crate::time::tick();
        }
        SERIAL_VECTOR => {
            eoi();
            serial_interrupt();
        }
        KICK => eoi(),
        LINES..LINES_END => {
            eoi();
            crate::dev::pci::interrupt(f.vec);
        }
        255 => {}
        0 => exception(f, SIGFPE, 1, f.rip),
        1 => exception(f, SIGTRAP, 2, f.rip),
        3 => exception(f, SIGTRAP, 1, f.rip),
        6 => exception(f, SIGILL, 2, f.rip),
        16 | 19 => exception(f, SIGFPE, 7, f.rip),
        17 => exception(f, SIGBUS, 1, 0),
        8 => double_fault(f),
        _ => exception(f, SIGSEGV, 0x80, 0),
    }
    if user {
        before_user(f);
    }
    if enter {
        smp::leave();
    }
}
/// True if the short way back (sysret) is good enough.
#[no_mangle]
extern "C" fn x86_syscall(f: &mut TrapFrame) -> bool {
    smp::enter();
    crate::syscall::handle(f);
    before_user(f);
    smp::leave();
    f.rip == f.rcx && f.rflags == f.r11 && f.rip < USER_TOP && f.rflags & 0x10100 == 0
}

/// An exception whose own report failed. What the processor could not reach is
/// long past, so this shows all that it needed.
fn double_fault(f: &TrapFrame) -> ! {
    // One of them speaks.
    static SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    while SEEN.swap(true, core::sync::atomic::Ordering::AcqRel) {
        machine::irq_off();
        unsafe { asm!("hlt") };
    }
    let (cr2, cr3, cr4): (usize, usize, usize);
    unsafe { asm!("mov {}, cr2", "mov {}, cr3", "mov {}, cr4", out(reg) cr2, out(reg) cr3, out(reg) cr4) };
    println!("double fault: flags {:#x} cs {:#x} ss {:#x} cr2 {:#x} cr3 {:#x} (ours {:#x}) cr4 {:#x}", f.rflags, f.cs, f.ss, cr2, cr3, kernel_root(), cr4);
    for (name, va) in [("stack", f.rsp - 8), ("cr2", cr2), ("gates", IDT.get() as *const _ as usize), ("segments", smp::me().arch.gdt.get().as_ptr() as usize)] {
        crate::print!("{} {:#x}:", name, va);
        let mut t = cr3 & !0xfff;
        for level in (0..4).rev() {
            let e = unsafe { *((phys_to_virt(t) as *const usize).add(va >> (12 + 9 * level) & 511)) };
            crate::print!(" {:#x}", e);
            if e & 1 == 0 || e & 0x80 != 0 {
                break;
            }
            t = e & 0xf_ffff_ffff_f000;
        }
        println!();
    }
    for v in (0..256usize).filter(|v| matches!(*v, 8 | 10..=14 | TIMER_VECTOR | SERIAL_VECTOR | KICK | ASK) || machine::waiting(*v)) {
        let g = IDT.get().0[v];
        println!("gate {}: {:#x} {:#x} {}", v, g[0], g[1], if machine::waiting(v) { "asked for or being served" } else { "" });
    }
    panic!("double fault at {:#x}, stack {:#x}", f.rip, f.rsp)
}

// ---- memory ----
static ROOT: Global<Option<PageTable>> = Global::new(None);
pub fn share_kernel_half(t: &mut [u64; 512]) {
    if let Some(r) = ROOT.get() {
        let k = unsafe { &*(phys_to_virt(r.root) as *const [u64; 512]) };
        t[256..].copy_from_slice(&k[256..]);
    }
}
pub fn kernel_root() -> usize {
    ROOT.get().as_ref().map_or(0, |r| r.root)
}
pub fn kernel_tables() -> usize {
    kernel_root()
}
/// All processors forget everything, the kernel's own memory included.
pub fn forget_all() {
    FORGET.set((usize::MAX, 0, 0));
    answer();
    smp::ask(|_| true);
}
pub fn use_root(root: usize) {
    if smp::me().root.replace(root) != root {
        unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack)) };
    }
}
/// What the others are to forget, see `ask`.
static FORGET: Var<(usize, usize, usize)> = Var::new((0, 0, 0));
pub fn answer() {
    let (root, start, end) = FORGET.get();
    if root == usize::MAX {
        // A change of this bit also ends what is kept for all tables.
        return unsafe { asm!("mov {t}, cr4", "xor {t}, 0x80", "mov cr4, {t}", "xor {t}, 0x80", "mov cr4, {t}", t = out(reg) _) };
    }
    flush_here(root, start, end);
}
/// Makes all processors forget what they know about a range. A processor that
/// does not use these tables has nothing of them cached.
pub fn tlb_flush(root: usize, start: usize, end: usize) {
    bucket::forget(root, start, end);
    flush_here(root, start, end);
    if smp::others_use(root) {
        FORGET.set((root, start, end));
        smp::ask(|c| c.root.get() == root);
    }
}
/// An entry now allows more than before. Who still has the old one faults
/// once, which also makes it forget.
pub fn tlb_more(root: usize, va: usize) {
    flush_here(root, va, va + PAGE);
}
fn flush_here(root: usize, start: usize, end: usize) {
    if root != smp::me().root.get() {
        return;
    }
    if end - start <= 32 * PAGE {
        for va in (start..end).step_by(PAGE) {
            unsafe { asm!("invlpg [{}]", in(reg) va, options(nostack)) };
        }
    } else {
        unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack)) };
    }
}
/// New entries are seen without any action on this processor.
#[inline]
pub fn tlb_added() {}
/// Nothing special in a program's memory here.
pub fn prepare_program(_: &space::Space) -> Res<()> {
    Ok(())
}
/// Code and data caches are one here.
#[inline]
pub fn sync_code(_pa: usize) {}

extern "C" {
    fn x86_aes(keys: *const u128, block: *mut u128);
    fn x86_seal(keys: *const u128, number: *const u128, from: *const u8, to: *mut u8, times: usize);
    fn x86_open(keys: *const u128, number: *const u128, from: *const u8, to: *mut u8, times: usize);
}
pub fn has_aes() -> bool {
    cpuid(1, 0)[2] >> 25 & 1 != 0
}
/// Encrypts one block.
pub fn aes(keys: &[u128; 15], block: &mut u128) {
    unsafe { x86_aes(keys.as_ptr(), block) }
}
/// Encrypts or decrypts pieces of 128 bytes in a row.
pub fn xts(keys: &[u128; 15], number: &u128, from: *const u8, to: *mut u8, times: usize, seal: bool) {
    unsafe { if seal { x86_seal(keys.as_ptr(), number, from, to, times) } else { x86_open(keys.as_ptr(), number, from, to, times) } }
}
/// The checksum CRC-32C, which the processor computes by itself.
pub fn crc32c(start: u32, data: &[u8]) -> u32 {
    let mut c = !start as u64;
    let (words, rest) = data.as_chunks::<8>();
    unsafe {
        for w in words {
            asm!("crc32 {}, {}", inout(reg) c, in(reg) u64::from_le_bytes(*w), options(nomem, nostack));
        }
        for b in rest {
            asm!("crc32 {:e}, {}", inout(reg) c, in(reg_byte) *b, options(nomem, nostack));
        }
    }
    !(c as u32)
}

#[inline]
fn with_access<T>(f: impl FnOnce() -> T) -> T {
    let s = SMAP.get();
    unsafe {
        if s {
            asm!("stac", options(nostack));
        }
        let r = f();
        if s {
            asm!("clac", options(nostack));
        }
        r
    }
}
/// Copies between kernel and program. Returns the bytes not copied.
pub fn copy_user(dst: usize, src: usize, len: usize) -> usize {
    with_access(|| unsafe { x86_ucopy(dst, src, len) })
}
pub fn zero_user(dst: usize, len: usize) -> usize {
    with_access(|| unsafe { x86_uzero(dst, len) })
}
/// A number in one piece, whatever other threads do to it meanwhile.
pub fn load_user(p: usize) -> Res<u32> {
    crate::mm::user::check(p, 4)?;
    let mut v = 0;
    if with_access(|| unsafe { x86_uload(p, &mut v) }) == 0 {
        Ok(v)
    } else {
        Err(EFAULT)
    }
}
pub fn cmpxchg_user(p: usize, old: u32, new: u32) -> Res<u32> {
    crate::mm::user::check(p, 4)?;
    let mut seen = 0;
    if with_access(|| unsafe { x86_ucmpxchg(p, old, new, &mut seen) }) == 0 {
        Ok(seen)
    } else {
        Err(EFAULT)
    }
}

/// First Rust code. `info` is what the virtual machine left for us.
#[no_mangle]
extern "C" fn x86_start(info: usize) -> ! {
    unsafe {
        inside::find();
        machine::serial_init();
        let c = smp::cpu(0);
        c.arch.fault_stack.set(FAULT_STACK.get() as *const _ as usize);
        tables(c);
        features();
        let r32 = |a: usize| *(phys_to_virt(a) as *const u32);
        let r64 = |a: usize| *(phys_to_virt(a) as *const u64) as usize;
        assert!(r32(info) == 0x336e_c578, "not started by the PVH protocol");
        let (nmod, modlist, cmdline, maps, nmaps) = (r32(info + 12), r64(info + 16), r64(info + 24), r64(info + 40), r32(info + 48));
        acpi::FIRST.set(r64(info + 32));
        let image = if nmod > 0 { (r64(modlist), r64(modlist + 8)) } else { (0, 0) };
        let cut = |mut ranges: alloc_free::List, s: usize, e: usize| {
            let old = ranges;
            ranges = alloc_free::List::new();
            for &(a, b) in old.get() {
                if e <= a || s >= b {
                    ranges.push(a, b);
                } else {
                    if a < s {
                        ranges.push(a, s);
                    }
                    if e < b {
                        ranges.push(e, b);
                    }
                }
            }
            ranges
        };
        let mut ranges = alloc_free::List::new();
        let mut top = 0;
        for i in 0..nmaps as usize {
            let e = maps + i * 24;
            if r32(e + 16) == 1 {
                let (s, e) = (r64(e), r64(e) + r64(e + 8));
                ranges.push(s, e);
                top = top.max(e);
                // The highest free page below 640 KB, for the other processors' start.
                let page = e.min(0xa_0000) & !(PAGE - 1);
                if page > s.max(PAGE) && page - PAGE > AP_PAGE.get() {
                    AP_PAGE.set(page - PAGE);
                }
            }
        }
        let kernel_end = &raw const __kernel_end as usize - KERNEL_BASE;
        ranges = cut(ranges, 0, kernel_end);
        ranges = cut(ranges, crate::mm::page_down(image.0), crate::mm::page_up(image.0 + image.1));
        const FOUR: usize = 1 << 32;
        let low = cut(ranges, FOUR, usize::MAX);
        let high = cut(ranges, 0, FOUR);
        // Copy the command line before its memory is given away.
        let mut line = [0u8; 2048];
        let mut n = 0;
        if cmdline != 0 {
            while n < line.len() && *(phys_to_virt(cmdline + n) as *const u8) != 0 {
                line[n] = *(phys_to_virt(cmdline + n) as *const u8);
                n += 1;
            }
        }
        // In a bucket the program image lies above all other memory.
        frame::init(low.get(), top.max(crate::mm::page_up(image.0 + image.1)));
        // Final tables: the kernel's code is read-only, its data not executable.
        let pt = PageTable::new().expect("memory");
        // The program image is for reading only, so that no mistake changes it
        // for everybody who sees it.
        let (i0, i1) = (crate::mm::page_down(image.0), crate::mm::page_up(image.0 + image.1));
        let end = top.max(FOUR).max(i1).next_multiple_of(2 << 20);
        for (s, e, how) in [(0, i0, pte::Kernel::Data), (i0, i1, pte::Kernel::Const), (i1, end, pte::Kernel::Data)] {
            pt.map_kernel(DIRECT + s, s, e - s, how);
        }
        let (t, r, d) = (&raw const __text_start as usize, &raw const __rodata_start as usize, &raw const __data_start as usize);
        let e = &raw const __kernel_end as usize;
        pt.map_kernel(t, t - KERNEL_BASE, r - t, pte::Kernel::Code);
        pt.map_kernel(r, r - KERNEL_BASE, d - r, pte::Kernel::Const);
        pt.map_kernel(d, d - KERNEL_BASE, e - d, pte::Kernel::Data);
        use_root(pt.root);
        *ROOT.get() = Some(pt);
        for &(s, e) in high.get() {
            frame::add(s, e);
        }
        space::init();
        crate::mm::patch::init();
        machine::clocks_init();
        let img = core::slice::from_raw_parts(phys_to_virt(image.0) as *const u8, image.1);
        crate::start(crate::Boot { cmdline: alloc::string::String::from_utf8_lossy(&line[..n]).into_owned(), image: img })
    }
}
/// The devices' memory at `pa`, for the kernel. Only while the kernel starts:
/// what programs share of its tables is copied from here.
pub fn map_device(pa: usize, len: usize) -> usize {
    map(pa, len, pte::Kernel::Device)
}
/// Memory of a picture: writes to it are collected on the way.
pub fn map_picture(pa: usize, len: usize) -> usize {
    map(pa, len, pte::Kernel::Picture)
}
fn map(pa: usize, len: usize, how: pte::Kernel) -> usize {
    const BIG: usize = 2 << 20;
    let start = pa & !(BIG - 1);
    let end = (pa + len).next_multiple_of(BIG);
    let pt = ROOT.get().as_ref().expect("page tables");
    pt.map_kernel(DIRECT + start, start, end - start, how);
    unsafe { asm!("mov {t}, cr4", "xor {t}, 0x80", "mov cr4, {t}", "xor {t}, 0x80", "mov cr4, {t}", t = out(reg) _) };
    phys_to_virt(pa)
}
#[inline]
pub unsafe fn device_read(a: usize, size: usize) -> u32 {
    if inside() {
        return inside::call(inside::READ, a as u64, size as u64, 0) as u32;
    }
    let v: u32;
    match size {
        1 => asm!("movzx {:e}, byte ptr [{}]", out(reg) v, in(reg) a, options(nostack, preserves_flags)),
        2 => asm!("movzx {:e}, word ptr [{}]", out(reg) v, in(reg) a, options(nostack, preserves_flags)),
        _ => asm!("mov {:e}, [{}]", out(reg) v, in(reg) a, options(nostack, preserves_flags)),
    }
    v
}
#[inline]
pub unsafe fn device_write(a: usize, size: usize, v: u32) {
    if inside() {
        inside::call(inside::WRITE, a as u64, size as u64, v as u64);
        return;
    }
    match size {
        1 => asm!("mov [{}], {}", in(reg) a, in(reg_byte) v as u8, options(nostack, preserves_flags)),
        2 => asm!("mov [{}], {:x}", in(reg) a, in(reg) v, options(nostack, preserves_flags)),
        _ => asm!("mov [{}], {:e}", in(reg) a, in(reg) v, options(nostack, preserves_flags)),
    }
}
pub fn pci_host() -> Option<crate::dev::pci::Host> {
    if inside() {
        return None;
    }
    acpi::find();
    let (t, len) = acpi::table(b"MCFG")?;
    if len < 60 {
        return None;
    }
    let base = unsafe { (phys_to_virt(t + 44) as *const u64).read_unaligned() } as usize;
    let last = unsafe { *(phys_to_virt(t + 44 + 11) as *const u8) } as usize;
    // The firmware has given out all addresses.
    Some(crate::dev::pci::Host { base, buses: last + 1, free: (0, 0) })
}
/// Interrupts of devices have the vectors from here on.
const LINES: usize = 0x50;
const LINES_END: usize = 0x80;
pub fn message_line() -> Option<usize> {
    static NEXT: Var<usize> = Var::new(LINES);
    let n = NEXT.get();
    NEXT.set(n + 1);
    (n < LINES_END).then_some(n)
}
/// Where a device writes what to interrupt the first processor.
pub fn message(line: usize) -> (u64, u32) {
    (0xfee0_0000 | (machine::number() as u64) << 12, line as u32)
}
pub fn pci_line(_slot: usize, _pin: usize) -> usize {
    0 // every device we know can send messages
}
pub fn enable_line(line: usize) {
    if line == 0 {
        println!("a device cannot interrupt this system");
    }
}
/// What a message from another processor is about.
pub const KICK: usize = 0x42;
pub const ASK: usize = 0x43;
pub fn interrupt_cpu(c: &Cpu, what: usize) {
    machine::send(c.arch.number.get(), what as u32);
}
/// How many processors there are. Gives each its number.
pub fn cpu_count() -> usize {
    let first = machine::number();
    smp::cpu(0).arch.number.set(first);
    let mut n = 1;
    let mut found = |a| {
        if a != first && a < 255 && n < smp::MAX {
            smp::cpu(n).arch.number.set(a);
            n += 1;
        }
    };
    if inside() {
        (0..inside::facts().1).for_each(found);
    } else {
        acpi::find();
        acpi::processors(&mut found);
    }
    n
}
// What a starting processor finds before it can find anything else.
#[no_mangle]
static mut x86_ap_root: usize = 0;
#[no_mangle]
static mut x86_ap_stack: usize = 0;
#[no_mangle]
static mut x86_ap_id: usize = 0;
/// Where it starts: 16-bit code in the first megabyte.
static AP_PAGE: Var<usize> = Var::new(0);
pub fn start_cpu(c: &Cpu, stack: usize) -> bool {
    let Some(s) = frame::alloc_block(2) else { return false };
    c.arch.fault_stack.set(phys_to_virt(s));
    unsafe {
        (x86_ap_root, x86_ap_stack, x86_ap_id) = (kernel_root(), stack, c.id.get());
        let (from, to) = (&raw const x86_ap_first, &raw const x86_ap_last);
        core::ptr::copy_nonoverlapping(from, phys_to_virt(AP_PAGE.get()) as *mut u8, to as usize - from as usize);
        machine::start(c.arch.number.get(), AP_PAGE.get());
    }
    true
}
#[no_mangle]
extern "C" fn x86_ap_start(id: usize) -> ! {
    unsafe {
        tables(smp::cpu(id));
        features();
        machine::own_clock();
    }
    smp::join()
}
/// A short list that needs no heap.
mod alloc_free {
    #[derive(Clone, Copy)]
    pub struct List([(usize, usize); 192], usize);
    impl List {
        pub fn new() -> List {
            List([(0, 0); 192], 0)
        }
        pub fn push(&mut self, a: usize, b: usize) {
            self.0[self.1] = (a, b);
            self.1 += 1;
        }
        pub fn get(&self) -> &[(usize, usize)] {
            &self.0[..self.1]
        }
    }
}
pub fn hwcaps() -> (usize, usize) {
    (cpuid(1, 0)[3] as usize, 0)
}
pub fn min_signal_stack() -> usize {
    XSIZE.get() + 1024
}
pub fn backtrace() {
    let bp: usize;
    unsafe { asm!("mov {}, rbp", out(reg) bp) };
    calls(bp);
}
/// The same for a thread that does not run: where it was switched away.
pub fn backtrace_of(t: &Thread) {
    calls(t.ksp.get() + 40);
}
fn calls(mut bp: usize) {
    print!("calls:");
    for _ in 0..24 {
        if bp < DIRECT || bp % 8 != 0 {
            break;
        }
        let (next, ret) = unsafe { (*(bp as *const usize), *((bp + 8) as *const usize)) };
        print!(" {:#x}", ret);
        if next <= bp {
            break;
        }
        bp = next;
    }
    println!();
}
#[allow(unused)]
fn msr_read(m: u32) -> u64 {
    unsafe { rdmsr(m) }
}
