//! x86-64: start, memory, traps, clocks, the serial port.
mod calls;
mod machine;
pub mod pte;
mod sig;
pub use calls::{call_number, epoll_event, epoll_event_from, stat_bytes, EPOLL_EVENT_SIZE, O_DIRECT, O_DIRECTORY, O_LARGEFILE, O_NOFOLLOW};
pub use machine::*;
pub use sig::{pop_signal, push_signal, RED_ZONE};

use super::{PhysAddr, USER_TOP};
use crate::errno::*;
use crate::mm::{frame, pagetable::PageTable, space, PAGE};
use crate::proc::{self, Thread};
use crate::sched;
use crate::sync::{Global, Var};
use core::arch::{asm, global_asm};

global_asm!(include_str!("boot.s"), options(att_syntax));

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
    fn x86_ucmpxchg(p: usize, old: u32, new: u32, seen: *mut u32) -> usize;
    fn x86_ucopy_fixup();
    static __ucopy_start: u8;
    static __ucopy_end: u8;
    static __text_start: u8;
    static __rodata_start: u8;
    static __data_start: u8;
    static __kernel_end: u8;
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
#[repr(C)]
struct Cpu {
    stack_top: usize, // %gs:0
    user_sp: usize,   // %gs:8
}
static CPU: Global<Cpu> = Global::new(Cpu { stack_top: 0, user_sp: 0 });
static TSS: Global<Tss> = Global::new(Tss { r0: 0, rsp0: 0, rsp12: [0; 2], r1: 0, ist: [0; 7], r2: [0; 5], iomap: 104 });
static GDT: Global<[u64; 10]> = Global::new([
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
]);
#[repr(align(16))]
struct Idt([[u64; 2]; 256]);
static IDT: Global<Idt> = Global::new(Idt([[0; 2]; 256]));
#[repr(align(16))]
#[allow(dead_code)]
struct FaultStack([u8; 16384]);
static FAULT_STACK: Global<FaultStack> = Global::new(FaultStack([0; 16384]));

unsafe fn tables() {
    let tss = TSS.get() as *const _ as u64;
    TSS.get().ist[0] = FAULT_STACK.get() as *const _ as u64 + 16384;
    let g = GDT.get();
    g[8] = 103 | (tss & 0xffffff) << 16 | 0x89 << 40 | (tss >> 24 & 0xff) << 56;
    g[9] = tss >> 32;
    let gdtr = (79u128) | (g.as_ptr() as u128) << 16;
    asm!("lgdt [{}]", in(reg) &gdtr);
    asm!("push 0x10", "lea {t}, [rip + 2f]", "push {t}", "retfq", "2:",
         "mov ds, {d:x}", "mov es, {d:x}", "mov ss, {d:x}", "mov fs, {z:x}", "mov gs, {z:x}",
         t = out(reg) _, d = in(reg) 0x18, z = in(reg) 0);
    asm!("ltr {:x}", in(reg) 0x40);
    for v in 0..256usize {
        let h = x86_trap_stubs as *const () as u64 + 16 * v as u64;
        let dpl = if v == 3 { 3 } else { 0 };
        let ist = if v == 8 || v == 2 { 1 } else { 0 };
        IDT.get().0[v] = [h & 0xffff | 0x10 << 16 | ist << 32 | (0x8e | dpl << 5) << 40 | (h >> 16 & 0xffff) << 48, h >> 32];
    }
    let idtr = (4095u128) | (IDT.get() as *const _ as u128) << 16;
    asm!("lidt [{}]", in(reg) &idtr);
    wrmsr(0xc0000101, CPU.get() as *const _ as u64);
    wrmsr(0xc0000102, 0);
    wrmsr(0xc0000081, 0x0023_0010 << 32); // STAR
    wrmsr(0xc0000082, x86_syscall_entry as *const () as u64); // LSTAR
    wrmsr(0xc0000084, 0x47700); // flags cleared on entry
}

// ---- features ----
static SMAP: Var<bool> = Var::new(false);
static XSIZE: Var<usize> = Var::new(0);
static XMASK: Var<u64> = Var::new(0);
pub static EMULATED: Var<bool> = Var::new(false);

unsafe fn features() {
    let hv = cpuid(1, 0)[2] >> 31 != 0 && cpuid(0x4000_0000, 0)[1..] == [0x5447_4354, 0x4354_4743, 0x4743_5447];
    EMULATED.set(hv); // "TCGTCGTCGTCG"
    let l7 = cpuid(7, 0);
    x86_fast_rep = (!hv && l7[1] & 1 << 9 != 0) as u8;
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
#[no_mangle]
extern "C" fn x86_thread_begin(f: &mut TrapFrame) {
    sched::after_switch();
    if f.cs == 0 {
        crate::exec::init(f);
    }
    proc::before_user(f);
}
unsafe fn load(t: &Thread) {
    let top = t.stack_top();
    CPU.get().stack_top = top;
    TSS.get().rsp0 = top as u64;
    t.tls.load();
    use_root(t.root.get());
    xrstor(t.fpu.ptr());
}
pub unsafe fn switch(old: &Thread, new: &Thread) {
    old.check_stack();
    if old.state.get() != sched::State::Dead {
        xsave(old.fpu.ptr());
    }
    load(new);
    x86_switch(&old.ksp as *const _ as *mut usize, new.ksp.get());
}
pub fn enter_first(t: &Thread) -> ! {
    unsafe {
        let f: TrapFrame = core::mem::zeroed();
        t.ksp.set(new_stack_frame(t, &f, None, None));
        load(t);
        let mut unused = 0;
        x86_switch(&mut unused, t.ksp.get());
    }
    unreachable!()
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
        match sched::current().space() {
            Some(s) => {
                let r = s.inner.lock().fault(va, want);
                r
            }
            None => Err(space::Fault::NotMapped),
        }
    } else {
        Err(space::Fault::NotMapped)
    };
    let Err(e) = r else { return };
    if copy && !user {
        f.rip = x86_ucopy_fixup as *const () as usize;
        return;
    }
    let (sig, code) = match e {
        space::Fault::NotMapped => (crate::signal::SIGSEGV, 1),
        space::Fault::Denied => (crate::signal::SIGSEGV, 2),
        space::Fault::PastEnd => (crate::signal::SIGBUS, 2),
        space::Fault::NoMemory if user => {
            println!("out of memory: ending process {}", sched::current().proc.pid);
            proc::exit_group(&sched::current().proc, crate::signal::SIGKILL);
            return;
        }
        space::Fault::NoMemory => (crate::signal::SIGBUS, 2),
    };
    exception(f, sig, code, va);
}
#[no_mangle]
extern "C" fn x86_trap(f: &mut TrapFrame) {
    use crate::signal::*;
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
        255 => {}
        0 => exception(f, SIGFPE, 1, f.rip),
        1 => exception(f, SIGTRAP, 2, f.rip),
        3 => exception(f, SIGTRAP, 1, f.rip),
        6 => exception(f, SIGILL, 2, f.rip),
        16 | 19 => exception(f, SIGFPE, 7, f.rip),
        17 => exception(f, SIGBUS, 1, 0),
        8 => panic!("double fault at {:#x}, stack {:#x}", f.rip, f.rsp),
        _ => exception(f, SIGSEGV, 0x80, 0),
    }
    if f.cs & 3 != 0 {
        proc::before_user(f);
    }
}
/// True if the short way back (sysret) is good enough.
#[no_mangle]
extern "C" fn x86_syscall(f: &mut TrapFrame) -> bool {
    crate::syscall::handle(f);
    proc::before_user(f);
    f.rip == f.rcx && f.rflags == f.r11 && f.rip < USER_TOP && f.rflags & 0x10100 == 0
}

// ---- memory ----
static ROOT: Global<Option<PageTable>> = Global::new(None);
static ACTIVE: Var<usize> = Var::new(0);
pub fn share_kernel_half(t: &mut [u64; 512]) {
    if let Some(r) = ROOT.get() {
        let k = unsafe { &*(phys_to_virt(r.root) as *const [u64; 512]) };
        t[256..].copy_from_slice(&k[256..]);
    }
}
pub fn kernel_root() -> usize {
    ROOT.get().as_ref().map_or(0, |r| r.root)
}
pub fn use_root(root: usize) {
    if ACTIVE.replace(root) != root {
        unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack)) };
    }
}
pub fn tlb_flush(root: usize, start: usize, end: usize) {
    if root != ACTIVE.get() {
        return; // nothing of it is cached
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
        machine::serial_init();
        tables();
        features();
        let r32 = |a: usize| *(phys_to_virt(a) as *const u32);
        let r64 = |a: usize| *(phys_to_virt(a) as *const u64) as usize;
        assert!(r32(info) == 0x336e_c578, "not started by the PVH protocol");
        let (nmod, modlist, cmdline, maps, nmaps) = (r32(info + 12), r64(info + 16), r64(info + 24), r64(info + 40), r32(info + 48));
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
                ranges.push(r64(e), r64(e) + r64(e + 8));
                top = top.max(r64(e) + r64(e + 8));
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
        frame::init(low.get(), top);
        // Final tables: the kernel's code is read-only, its data not executable.
        let pt = PageTable::new().expect("memory");
        pt.map_kernel(DIRECT, 0, top.max(FOUR).next_multiple_of(2 << 20), pte::Kernel::Data);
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
        machine::clocks_init();
        let img = core::slice::from_raw_parts(phys_to_virt(image.0) as *const u8, image.1);
        crate::start(crate::Boot { cmdline: alloc::string::String::from_utf8_lossy(&line[..n]).into_owned(), image: img })
    }
}
/// A short list that needs no heap.
mod alloc_free {
    #[derive(Clone, Copy)]
    pub struct List([(usize, usize); 64], usize);
    impl List {
        pub fn new() -> List {
            List([(0, 0); 64], 0)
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
    let mut bp: usize;
    unsafe { asm!("mov {}, rbp", out(reg) bp) };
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
