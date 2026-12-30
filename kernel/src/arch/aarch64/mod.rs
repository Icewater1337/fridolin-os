//! 64-bit ARM: start, memory, traps, clocks, the serial port.
macro_rules! sysreg {
    ($n:literal) => {{
        let v: usize;
        #[allow(unused_unsafe)]
        unsafe {
            core::arch::asm!(concat!("mrs {}, ", $n), out(reg) v, options(nostack))
        };
        v
    }};
}
mod calls;
mod machine;
pub mod pte;
mod sig;
pub use calls::{call_number, epoll_event, epoll_event_from, stat_bytes, EPOLL_EVENT_SIZE, O_DIRECT, O_DIRECTORY, O_LARGEFILE, O_NOFOLLOW};
pub use machine::{has_serial, clocks_init, console_flush, console_put, cpuinfo, cycles, enable_line, hardware_random, hwcaps, idle, irq_off, now, power_off, restart, set_timer, stop_others, wall_clock};
pub use sig::{pop_signal, push_signal, RED_ZONE};

use super::{PhysAddr, USER_TOP};
use crate::errno::*;
use crate::mm::{frame, pagetable::PageTable, space, user, PAGE};
use crate::proc::{self, Thread};
use crate::sched;
use crate::smp::{self, Cpu};
use crate::sync::{Global, Var};
use core::arch::{asm, global_asm};

global_asm!(include_str!("boot.s"));
global_asm!(include_str!("aes.s"));

pub const NAME: &str = "ARM64";
pub const PLATFORM: &str = "aarch64";
pub const ELF_MACHINE: u16 = 183;
pub const USER_ROOT_ENTRIES: usize = 256;
const DIRECT: usize = 0xffff_8000_0000_0000;
const KERNEL_BASE: usize = 0xffff_ffff_8000_0000;
static LOADED_AT: Var<usize> = Var::new(0);

#[inline]
pub fn phys_to_virt(pa: PhysAddr) -> usize {
    pa + DIRECT
}
#[inline]
pub fn virt_to_phys(va: usize) -> PhysAddr {
    if va >= KERNEL_BASE {
        va - KERNEL_BASE + LOADED_AT.get()
    } else {
        va - DIRECT
    }
}

#[repr(C)]
pub struct TrapFrame {
    pub x: [usize; 31],
    pub sp: usize,
    pub pc: usize,
    pub pstate: usize,
    pub nr: usize,
    pub first: usize, // x0 as the call was made
    pub unused: [usize; 2],
}
impl TrapFrame {
    pub fn pc(&self) -> usize {
        self.pc
    }
    pub fn set_pc(&mut self, v: usize) {
        self.pc = v
    }
    pub fn sp(&self) -> usize {
        self.sp
    }
    pub fn call(&self) -> usize {
        self.nr
    }
    pub fn args(&self) -> [usize; 6] {
        [self.first, self.x[1], self.x[2], self.x[3], self.x[4], self.x[5]]
    }
    pub fn set_ret(&mut self, v: usize) {
        self.x[0] = v
    }
    /// Back to the instruction that made the system call.
    pub fn restart_call(&mut self) {
        self.x[0] = self.first;
        self.pc -= 4;
    }
    /// The state a new program starts with.
    pub fn start(&mut self, entry: usize, sp: usize) {
        *self = TrapFrame { pc: entry, sp, ..unsafe { core::mem::zeroed() } };
    }
}

extern "C" {
    fn arm_vectors();
    fn arm_ap_entry();
    fn arm_thread_start();
    fn arm_switch(save: *mut usize, sp: usize);
    fn arm_fpu_save(p: *mut u8);
    fn arm_fpu_load(p: *const u8);
    fn arm_ucopy(dst: usize, src: usize, len: usize) -> usize;
    fn arm_uzero(dst: usize, len: usize) -> usize;
    fn arm_uload(p: usize, seen: *mut u32) -> usize;
    fn arm_ucmpxchg(p: usize, old: u32, new: u32, seen: *mut u32) -> usize;
    fn arm_ucopy_fixup();
    static __ucopy_start: u8;
    static __ucopy_end: u8;
    static __text_start: u8;
    static __rodata_start: u8;
    static __data_start: u8;
    static __kernel_end: u8;
}

/// A processor's own part.
pub struct PerCpu {
    number: Var<usize>, // as the machine names it
    part: Var<usize>,   // its part of the interrupt controller
    stack: Var<usize>,  // where it starts
    kept: Var<u64>,     // address space number that went on when all started anew
}
impl PerCpu {
    pub const fn new() -> PerCpu {
        PerCpu { number: Var::new(0), part: Var::new(0), stack: Var::new(0), kept: Var::new(0) }
    }
}
#[inline]
pub fn this_cpu() -> *const Cpu {
    sysreg!("tpidr_el1") as *const Cpu
}

// ---- floating point and vector registers ----
pub fn fpu_init(_: *mut u8) {}
/// The registers of the running thread, for its new child.
pub fn fpu_copy(p: *mut u8) {
    unsafe { arm_fpu_save(p) };
}
/// A new program starts with clean registers.
pub fn fpu_reset() {
    let p = sched::current().fpu.ptr();
    unsafe {
        core::ptr::write_bytes(p, 0, 528);
        arm_fpu_load(p);
    }
}

// ---- threads ----
/// The thread pointer. Programs change it without asking.
pub struct Tls(Var<usize>);
impl Tls {
    pub fn new() -> Tls {
        Tls(Var::new(0))
    }
    /// For the child of the running thread.
    pub fn copy(&self) -> Tls {
        Tls(Var::new(sysreg!("tpidr_el0")))
    }
    fn save(&self) {
        self.0.set(sysreg!("tpidr_el0"));
    }
    fn load(&self) {
        unsafe { asm!("msr tpidr_el0, {}", in(reg) self.0.get(), options(nostack)) };
    }
    pub fn reset(&self) {
        self.0.set(0);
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
        n.x[0] = 0;
        if let Some(s) = sp {
            n.sp = s;
        }
        if let Some(v) = tls {
            t.tls.0.set(v);
        }
        let s = (at as *mut usize).sub(12);
        core::ptr::write_bytes(s, 0, 12);
        *s.add(11) = arm_thread_start as *const () as usize;
        s as usize
    }
}
#[no_mangle]
extern "C" fn arm_thread_begin(f: &mut TrapFrame) {
    sched::after_switch();
    if f.pc == 0 {
        proc::kernel_job();
        crate::exec::init(f);
    }
    proc::before_user(f);
    smp::leave();
}
unsafe fn load(t: &Thread) {
    use_root(t.root.get());
    if t.is_idle() {
        return;
    }
    t.tls.load();
    // After a short sleep the registers are often still there.
    let (c, me) = (smp::me(), t as *const Thread as usize);
    if c.fpu.replace(me) != me || t.fpu_cpu.get() != c.id.get() {
        arm_fpu_load(t.fpu.ptr());
        t.fpu_cpu.set(c.id.get());
    }
}
pub unsafe fn switch(old: &Thread, new: &Thread) {
    old.check_stack();
    if old.state.get() != sched::State::Dead && !old.is_idle() {
        arm_fpu_save(old.fpu.ptr());
        old.tls.save();
    }
    load(new);
    arm_switch(&old.ksp as *const _ as *mut usize, new.ksp.get());
}

// ---- traps ----
fn exception(f: &mut TrapFrame, sig: i32, code: i32, addr: usize) {
    if f.pstate & 15 != 0 {
        panic!("exception (reason {:#x}) at {:#x}, address {:#x}", sysreg!("esr_el1"), f.pc, addr);
    }
    crate::signal::fault(crate::signal::Info::fault(sig, code, addr));
}
fn page_fault(f: &mut TrapFrame, esr: usize, code: bool) {
    use crate::signal::*;
    let user = f.pstate & 15 == 0;
    let copy = !user && (&raw const __ucopy_start as usize..&raw const __ucopy_end as usize).contains(&f.pc);
    let far = sysreg!("far_el1");
    // The top byte of a program's address does not count.
    let va = if far >> 55 & 1 == 0 { far & 0x00ff_ffff_ffff_ffff } else { far };
    let want = if code {
        space::X
    } else if esr & 0x140 == 0x40 {
        space::W // but cache maintenance only reads
    } else {
        space::R
    };
    let r = match esr & 0x3c {
        0x04 | 0x08 | 0x0c if va < USER_TOP && (user || copy) => space::serve(va, want),
        0x00 | 0x04 | 0x08 | 0x0c => Err(space::Fault::NotMapped),
        _ if copy => Err(space::Fault::Denied),
        _ => return exception(f, SIGBUS, if esr & 0x3f == 0x21 { 1 } else { 2 }, far),
    };
    let Err(e) = r else { return };
    if copy {
        if matches!(e, space::Fault::NoMemory) {
            proc::out_of_memory();
        }
        f.pc = arm_ucopy_fixup as *const () as usize;
        return;
    }
    let (sig, code) = match e {
        space::Fault::NotMapped => (SIGSEGV, 1),
        space::Fault::Denied => (SIGSEGV, 2),
        space::Fault::NoMemory if user => {
            proc::out_of_memory();
            return;
        }
        _ => (SIGBUS, 2),
    };
    exception(f, sig, code, far);
}
/// `kind`: 0 to 7 from the kernel, 8 to 11 from 64-bit programs; of four the
/// first is an exception, the second an interrupt.
#[no_mangle]
extern "C" fn arm_trap(f: &mut TrapFrame, kind: usize) {
    use crate::signal::*;
    let esr = sysreg!("esr_el1");
    if kind == 5 || kind == 9 {
        // In the kernel only an idle thread is interrupted, which has left the
        // lock. A message from another processor alone does not need it.
        if machine::interrupt() {
            if kind == 9 {
                proc::before_user(f);
            }
            smp::leave();
        }
        return;
    }
    if kind >= 8 {
        smp::enter();
    }
    match (kind, esr >> 26 & 63) {
        (8, 0x15) => crate::syscall::handle(f),
        (8, 0x24) | (4, 0x25) => page_fault(f, esr, false),
        (8, 0x20) => page_fault(f, esr, true),
        (8, 0x22) => exception(f, SIGBUS, 1, f.pc),
        (8, 0x26) => exception(f, SIGBUS, 1, f.sp),
        (8, 0x2c) => exception(f, SIGFPE, 7, f.pc),
        (8, 0x30..=0x35) => exception(f, SIGTRAP, 2, f.pc),
        (8, 0x3c) => exception(f, SIGTRAP, 1, f.pc),
        (8, _) => exception(f, SIGILL, 1, f.pc),
        (11, _) => exception(f, SIGBUS, 3, 0),
        _ => panic!("exception {} (reason {:#x}) at {:#x}, address {:#x}, stack {:p}", kind, esr, f.pc, sysreg!("far_el1"), f),
    }
    if kind >= 8 {
        proc::before_user(f);
        smp::leave();
    }
}

// ---- memory ----
static ROOT: Global<Option<PageTable>> = Global::new(None);
/// What stands in for a program's half while none runs.
static EMPTY: Var<usize> = Var::new(0);
static FINAL: Var<usize> = Var::new(0); // the kernel's own tables
// Address space numbers. The number of a table is kept in its last entry,
// which is outside every program's reach and marked as unused; together with
// the generation, because after 65535 of them all start anew.
static GENERATION: Var<u64> = Var::new(1);
static NUMBER: Var<u64> = Var::new(0);
static MANY: Var<u64> = Var::new(0);

#[inline]
pub fn barrier() {
    unsafe { asm!("dsb ishst", options(nostack)) };
}
/// Programs and the kernel have tables of their own here.
pub fn share_kernel_half(_: &mut [u64; 512]) {}
pub fn kernel_root() -> usize {
    EMPTY.get()
}
fn slot(root: usize) -> &'static mut u64 {
    unsafe { &mut *((phys_to_virt(root) + 511 * 8) as *mut u64) }
}
fn new_number() -> u64 {
    let many = MANY.get();
    loop {
        NUMBER.set(NUMBER.get() + 1);
        if NUMBER.get() > many {
            NUMBER.set(1);
            GENERATION.set(GENERATION.get() + 1);
            // What runs elsewhere right now keeps its number: that processor
            // goes on filling its memory of entries under it.
            // The number stays taken until all start anew again, also when
            // that program sleeps in the meantime: it comes back with it.
            for c in smp::all() {
                c.arch.kept.set(0);
                if c.id.get() != smp::me().id.get() {
                    let s = slot(c.root.get());
                    c.arch.kept.set(*s >> 1 & 0xffff);
                    *s = (GENERATION.get() << 16 | c.arch.kept.get()) << 1;
                }
            }
            // Nor may this processor go on filling its memory under the number
            // of the program before: the empty tables have number 0, which
            // nobody else gets.
            unsafe { asm!("dsb ishst", "msr ttbr0_el1, {}", "isb", "tlbi vmalle1is", "dsb ish", "isb", in(reg) EMPTY.get(), options(nostack)) };
        }
        let n = NUMBER.get();
        if !smp::all().iter().any(|c| c.arch.kept.get() == n) {
            return n;
        }
    }
}
pub fn kernel_tables() -> usize {
    FINAL.get()
}
/// All processors forget everything, the kernel's own memory included.
pub fn forget_all() {
    unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack)) };
}
pub fn use_root(root: usize) {
    if smp::me().root.replace(root) == root {
        return;
    }
    let s = slot(root);
    if *s >> 17 != GENERATION.get() {
        let number = new_number();
        *s = (GENERATION.get() << 16 | number) << 1;
    }
    let v = root as u64 | (*s >> 1 & 0xffff) << 48;
    unsafe { asm!("dsb ishst", "msr ttbr0_el1, {}", "isb", in(reg) v, options(nostack)) };
}
pub fn tlb_flush(root: usize, start: usize, end: usize) {
    let s = *slot(root);
    if s >> 17 != GENERATION.get() {
        return barrier(); // nothing of it is cached
    }
    let id = (s >> 1 & 0xffff) << 48;
    unsafe {
        asm!("dsb ishst", options(nostack));
        if end - start <= 64 * PAGE {
            for va in (start..end).step_by(PAGE) {
                asm!("tlbi vae1is, {}", in(reg) id | (va >> 12) as u64, options(nostack));
            }
        } else {
            asm!("tlbi aside1is, {}", in(reg) id, options(nostack));
        }
        asm!("dsb ish", "isb", options(nostack));
    }
}
/// An entry now allows more than before.
pub fn tlb_more(root: usize, va: usize) {
    tlb_flush(root, va, va + PAGE);
}
/// For `membarrier`: everything written elsewhere is seen from here on, code
/// included. Entries of page tables are forgotten without asking.
pub fn answer() {
    unsafe { asm!("dsb ish", "isb", options(nostack)) };
}
/// New entries must have arrived before the program goes on.
#[inline]
pub fn tlb_added() {
    unsafe { asm!("dsb ishst", "isb", options(nostack)) };
}
/// Code was written as data: bring the two caches together.
pub fn sync_code(pa: usize) {
    let ctr = sysreg!("ctr_el0");
    let va = phys_to_virt(pa);
    unsafe {
        if ctr >> 28 & 1 == 0 {
            for a in (va..va + PAGE).step_by(4 << (ctr >> 16 & 15)) {
                asm!("dc cvau, {}", in(reg) a, options(nostack));
            }
        }
        asm!("dsb ish", options(nostack));
        if ctr >> 29 & 1 == 0 {
            if ctr >> 14 & 3 == 3 {
                for a in (va..va + PAGE).step_by(4 << (ctr & 15)) {
                    asm!("ic ivau, {}", in(reg) a, options(nostack));
                }
            } else {
                asm!("ic ialluis", options(nostack));
            }
        }
        asm!("dsb ish", "isb", options(nostack));
    }
}

extern "C" {
    fn arm_aes(keys: *const u128, block: *mut u128);
    fn arm_seal(keys: *const u128, number: *const u128, from: *const u8, to: *mut u8, times: usize);
    fn arm_open(keys: *const u128, number: *const u128, from: *const u8, to: *mut u8, times: usize);
}
pub fn has_aes() -> bool {
    sysreg!("id_aa64isar0_el1") >> 4 & 15 != 0
}
/// Encrypts one block.
pub fn aes(keys: &[u128; 15], block: &mut u128) {
    unsafe { arm_aes(keys.as_ptr(), block) }
}
/// Encrypts or decrypts pieces of 128 bytes in a row.
pub fn xts(keys: &[u128; 15], number: &u128, from: *const u8, to: *mut u8, times: usize, seal: bool) {
    unsafe { if seal { arm_seal(keys.as_ptr(), number, from, to, times) } else { arm_open(keys.as_ptr(), number, from, to, times) } }
}
/// The checksum CRC-32C, which the processor computes by itself.
pub fn crc32c(start: u32, data: &[u8]) -> u32 {
    let mut c = !start;
    let (words, rest) = data.as_chunks::<8>();
    unsafe {
        for w in words {
            asm!(".arch_extension crc", "crc32cx {0:w}, {0:w}, {1:x}", inout(reg) c, in(reg) u64::from_le_bytes(*w), options(nomem, nostack));
        }
        for b in rest {
            asm!(".arch_extension crc", "crc32cb {0:w}, {0:w}, {1:w}", inout(reg) c, in(reg) *b as u32, options(nomem, nostack));
        }
    }
    !c
}

static PAN: Var<bool> = Var::new(false);
#[inline]
fn with_access<T>(f: impl FnOnce() -> T) -> T {
    let s = PAN.get();
    unsafe {
        if s {
            asm!(".inst 0xd500409f", options(nostack));
        }
        let r = f();
        if s {
            asm!(".inst 0xd500419f", options(nostack));
        }
        r
    }
}
/// `i` if it is below `n`, else 0: also while the processor still guesses how a
/// comparison before this ended. For numbers that come from programs.
#[inline]
pub fn below(i: usize, n: usize) -> usize {
    let r;
    unsafe { asm!("cmp {i}, {n}", "csel {r}, {i}, xzr, lo", "hint #20", i = in(reg) i, n = in(reg) n, r = out(reg) r, options(pure, nomem, nostack)) };
    r
}
/// Copies between kernel and program. Returns the bytes not copied.
pub fn copy_user(dst: usize, src: usize, len: usize) -> usize {
    with_access(|| unsafe { arm_ucopy(dst, src, len) })
}
pub fn zero_user(dst: usize, len: usize) -> usize {
    with_access(|| unsafe { arm_uzero(dst, len) })
}
/// A number in one piece, whatever other threads do to it meanwhile.
pub fn load_user(p: usize) -> Res<u32> {
    user::check(p, 4)?;
    if p % 4 != 0 {
        return Err(EINVAL);
    }
    let mut v = 0;
    if with_access(|| unsafe { arm_uload(p, &mut v) }) == 0 {
        Ok(v)
    } else {
        Err(EFAULT)
    }
}
pub fn cmpxchg_user(p: usize, old: u32, new: u32) -> Res<u32> {
    user::check(p, 4)?;
    if p % 4 != 0 {
        return Err(EINVAL);
    }
    let mut seen = 0;
    if with_access(|| unsafe { arm_ucmpxchg(p, old, new, &mut seen) }) == 0 {
        Ok(seen)
    } else {
        Err(EFAULT)
    }
}

/// Programs without a way back from a signal handler of their own use the
/// two instructions here, as they would use Linux's page of helpers.
pub const RETURN_PAGE: usize = USER_TOP - PAGE;
pub fn prepare_program(s: &space::Space) -> Res<()> {
    use space::{MapRequest, Tag, R, W, X};
    s.map(MapRequest { addr: RETURN_PAGE, len: PAGE, prot: R | W, shared: false, fixed: true, no_replace: false, low: false, back: None, tag: Tag::Helpers })?;
    user::put(RETURN_PAGE, [0xd280_1168u32, 0xd400_0001])?; // mov x8, #139; svc #0
    s.protect(RETURN_PAGE, PAGE, R | X)?;
    Ok(())
}

/// The machine's description, the "flattened device tree".
struct Tree<'a>(&'a [u8]);
impl Tree<'_> {
    fn be(&self, o: usize) -> usize {
        u32::from_be_bytes(self.0[o..o + 4].try_into().unwrap()) as usize
    }
    /// Calls `f` with the node, the name and the place of every property.
    fn each(&self, mut f: impl FnMut(&[u8], &[u8], &[u8])) {
        let (mut o, names) = (self.be(8), self.be(12));
        let text = |s: usize| {
            let n = self.0[s..].iter().position(|&b| b == 0).unwrap();
            &self.0[s..s + n]
        };
        let mut node: &[u8] = b"";
        loop {
            match self.be(o) {
                1 => {
                    node = text(o + 4);
                    o += 4 + (node.len() + 4) / 4 * 4;
                }
                3 => {
                    let len = self.be(o + 4);
                    f(node, text(names + self.be(o + 8)), &self.0[o + 12..o + 12 + len]);
                    o += 12 + len.next_multiple_of(4);
                }
                2 | 4 => o += 4,
                _ => return,
            }
        }
    }
}

/// The devices' memory at `pa`, for the kernel.
pub fn map_device(pa: usize, len: usize) -> usize {
    const BIG: usize = 2 << 20;
    let start = pa & !(BIG - 1);
    let end = (pa + len).next_multiple_of(BIG);
    ROOT.get().as_ref().expect("page tables").map_kernel(DIRECT + start, start, end - start, pte::Kernel::Device);
    unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack)) };
    phys_to_virt(pa)
}
/// No screen there yet.
pub fn map_picture(pa: usize, len: usize) -> usize {
    map_device(pa, len)
}
/// One plain instruction each: a virtual machine has to be able to see from
/// it what is meant.
#[inline]
pub unsafe fn device_read(a: usize, size: usize) -> u32 {
    let v: u32;
    match size {
        1 => asm!("ldrb {:w}, [{}]", "dmb oshld", out(reg) v, in(reg) a, options(nostack, preserves_flags)),
        2 => asm!("ldrh {:w}, [{}]", "dmb oshld", out(reg) v, in(reg) a, options(nostack, preserves_flags)),
        _ => asm!("ldr {:w}, [{}]", "dmb oshld", out(reg) v, in(reg) a, options(nostack, preserves_flags)),
    }
    v
}
#[inline]
pub unsafe fn device_write(a: usize, size: usize, v: u32) {
    match size {
        1 => asm!("dmb osh", "strb {:w}, [{}]", in(reg) v, in(reg) a, options(nostack, preserves_flags)),
        2 => asm!("dmb osh", "strh {:w}, [{}]", in(reg) v, in(reg) a, options(nostack, preserves_flags)),
        _ => asm!("dmb osh", "str {:w}, [{}]", in(reg) v, in(reg) a, options(nostack, preserves_flags)),
    }
}
/// The PCI bus as the device tree tells: window, free addresses, and the
/// interrupt of each (slot and pin).
struct Bus {
    base: usize,
    len: usize,
    free: (usize, usize),
    lines: [(usize, usize, usize); 16],
    count: usize,
}
static BUS: Global<Bus> = Global::new(Bus { base: 0, len: 0, free: (0, 0), lines: [(0, 0, 0); 16], count: 0 });
pub fn pci_host() -> Option<crate::dev::pci::Host> {
    let b = BUS.get();
    (b.base != 0).then_some(crate::dev::pci::Host { base: b.base, buses: b.len >> 20, free: b.free })
}
pub fn message_line() -> Option<usize> {
    None // needs a further part of the interrupt controller; the lines will do
}
pub fn message(_line: usize) -> (u64, u32) {
    unreachable!()
}
pub fn pci_line(slot: usize, pin: usize) -> usize {
    let b = BUS.get();
    b.lines[..b.count].iter().find(|l| l.0 == slot % 4 && l.1 == pin).map_or(0, |l| l.2)
}
/// What a message from another processor is about.
pub const KICK: usize = 0;
pub const ASK: usize = 1;
pub fn interrupt_cpu(c: &Cpu, what: usize) {
    machine::send(c.arch.number.get(), what);
}
static COUNT: Var<usize> = Var::new(1);
pub fn cpu_count() -> usize {
    if let Some(n) = crate::option("numbers").and_then(|n| n.parse::<u64>().ok()) {
        MANY.set(n.clamp(smp::MAX as u64 + 2, MANY.get()));
    }
    COUNT.get()
}
// What a starting processor finds before it can find anything else.
#[no_mangle]
static mut arm_ap_root: usize = 0;
pub fn start_cpu(c: &Cpu, stack: usize) -> bool {
    c.arch.stack.set(stack);
    unsafe { arm_ap_root = FINAL.get() };
    barrier();
    machine::start(c.arch.number.get(), virt_to_phys(arm_ap_entry as *const () as usize), c.id.get())
}
/// The stack of a starting processor, for its first instructions.
#[no_mangle]
extern "C" fn arm_ap_stack(id: usize) -> usize {
    smp::cpu(id).arch.stack.get()
}
/// First Rust code of a further processor.
#[no_mangle]
extern "C" fn arm_ap_start(id: usize) -> ! {
    unsafe {
        registers(smp::cpu(id));
        // No program's half yet, and nothing left of the first tables.
        let v = EMPTY.get() as u64 | (*slot(EMPTY.get()) >> 1 & 0xffff) << 48;
        asm!("msr ttbr0_el1, {}", "isb", "tlbi vmalle1", "dsb nsh", "isb", in(reg) v);
        machine::own_part();
    }
    smp::join()
}
/// What every processor sets up for itself.
unsafe fn registers(c: &Cpu) {
    asm!("msr tpidr_el1, {}", in(reg) c);
    asm!("msr vbar_el1, {}", "msr cpacr_el1, {}", "isb", in(reg) arm_vectors as *const () as usize, in(reg) 3usize << 20);
    c.arch.number.set(sysreg!("mpidr_el1") & 0xff_00ff_ffff);
    if PAN.get() {
        asm!(".inst 0xd500419f"); // program memory is touched only on purpose
    }
}

/// First Rust code.
#[no_mangle]
extern "C" fn arm_start(tree: usize, loaded: usize) -> ! {
    unsafe {
        LOADED_AT.set(loaded);
        PAN.set(sysreg!("id_aa64mmfr1_el1") >> 20 & 15 != 0);
        registers(smp::cpu(0));
        machine::serial_init();
        // At most 65535 address space numbers; the fewer, the sooner they are
        // used again, which `numbers=` on the command line is for.
        MANY.set(if sysreg!("id_aa64mmfr0_el1") >> 4 & 15 == 2 { 0xffff } else { 0xff });
        let head = core::slice::from_raw_parts(phys_to_virt(tree) as *const u8, 8);
        assert!(head[..4] == [0xd0, 0x0d, 0xfe, 0xed], "no device tree");
        let size = u32::from_be_bytes(head[4..8].try_into().unwrap()) as usize;
        let t = Tree(core::slice::from_raw_parts(phys_to_virt(tree) as *const u8, size));
        let num = |v: &[u8]| v.iter().fold(0usize, |a, &b| a << 8 | b as usize);
        let mut ram = [(0, 0); 8];
        let mut n = 0;
        let (mut image, mut end) = (0, 0);
        let mut line = [0u8; 2048];
        let mut len = 0;
        t.each(|node, name, v| {
            if node.starts_with(b"memory@") && name == b"reg" {
                for r in v.chunks_exact(16) {
                    ram[n] = (num(&r[..8]), num(&r[..8]) + num(&r[8..]));
                    n += 1;
                }
            } else if node.starts_with(b"cpu@") && name == b"reg" {
                let number = num(v);
                if number != smp::me().arch.number.get() && COUNT.get() < smp::MAX {
                    smp::cpu(COUNT.get()).arch.number.set(number);
                    COUNT.set(COUNT.get() + 1);
                }
            } else if node.starts_with(b"pcie@") {
                let b = BUS.get();
                let cell = |i: usize| num(&v[4 * i..4 * i + 4]);
                match name {
                    b"reg" => (b.base, b.len) = (num(&v[..8]), num(&v[8..16])),
                    // Of 7 numbers each; kind 2 is memory below 4 GB.
                    b"ranges" => {
                        for i in (0..v.len() / 4).step_by(7).filter(|i| cell(*i) >> 24 & 3 == 2) {
                            let at = num(&v[4 * i + 12..4 * i + 20]);
                            b.free = (at, at + num(&v[4 * i + 20..4 * i + 28]));
                        }
                    }
                    // Of 10 numbers each: slot, pin, controller, line.
                    b"interrupt-map" => {
                        for i in (0..v.len() / 4).step_by(10).filter(|i| i + 10 <= v.len() / 4).take(16) {
                            b.lines[b.count] = (cell(i) >> 11 & 31, cell(i + 3), 32 + cell(i + 8));
                            b.count += 1;
                        }
                    }
                    _ => {}
                }
            } else if node == b"chosen" {
                match name {
                    b"linux,initrd-start" => image = num(v),
                    b"linux,initrd-end" => end = num(v),
                    b"bootargs" => {
                        len = v.iter().position(|&b| b == 0).unwrap_or(v.len()).min(line.len());
                        line[..len].copy_from_slice(&v[..len]);
                    }
                    // Chance from the machine below, 32 bytes or more.
                    b"rng-seed" => crate::random::add(v, 8 * v.len()),
                    _ => {}
                }
            }
        });
        // Free memory: everything but the kernel and the program image.
        let kernel_end = virt_to_phys(&raw const __kernel_end as usize);
        let mut free = [(0, 0); 16];
        let mut k = 0;
        let mut top = 0;
        let mut taken = [(loaded, kernel_end), (crate::mm::page_down(image), crate::mm::page_up(end))];
        taken.sort();
        for &(s, e) in &ram[..n] {
            top = top.max(e);
            let mut at = s;
            for (a, b) in taken {
                if b > at && a < e {
                    if a > at {
                        free[k] = (at, a);
                        k += 1;
                    }
                    at = b;
                }
            }
            if at < e {
                free[k] = (at, e);
                k += 1;
            }
        }
        frame::init(&free[..k], top);
        // Final tables: the kernel's code is read-only, its data not executable.
        let pt = PageTable::new().expect("memory");
        pt.map_kernel(DIRECT + 0x0800_0000, 0x0800_0000, 0x0200_0000, pte::Kernel::Device);
        for &(s, e) in &ram[..n] {
            // The program image is for reading only, so that no mistake changes
            // it for everybody who sees it.
            let e = s + (e - s).next_multiple_of(2 << 20);
            let (i0, i1) = (crate::mm::page_down(image).clamp(s, e), crate::mm::page_up(end).clamp(s, e));
            for (s, e, how) in [(s, i0, pte::Kernel::Data), (i0, i1, pte::Kernel::Const), (i1, e, pte::Kernel::Data)] {
                pt.map_kernel(DIRECT + s, s, e - s, how);
            }
        }
        let (t, r, d) = (&raw const __text_start as usize, &raw const __rodata_start as usize, &raw const __data_start as usize);
        let e = &raw const __kernel_end as usize;
        pt.map_kernel(t, virt_to_phys(t), r - t, pte::Kernel::Code);
        pt.map_kernel(r, virt_to_phys(r), d - r, pte::Kernel::Const);
        pt.map_kernel(d, virt_to_phys(d), e - d, pte::Kernel::Data);
        let none = PageTable::new().expect("memory");
        EMPTY.set(none.root);
        core::mem::forget(none);
        asm!("dsb ishst", "msr ttbr1_el1, {}", "msr ttbr0_el1, {}", "isb", "tlbi vmalle1is", "dsb ish", "isb", in(reg) pt.root, in(reg) EMPTY.get());
        FINAL.set(pt.root);
        *ROOT.get() = Some(pt);
        use_root(EMPTY.get());
        space::init();
        crate::mm::patch::init();
        clocks_init();
        let img = core::slice::from_raw_parts(phys_to_virt(image) as *const u8, end - image);
        crate::start(crate::Boot { cmdline: alloc::string::String::from_utf8_lossy(&line[..len]).into_owned(), image: img })
    }
}
pub fn min_signal_stack() -> usize {
    4720
}
pub fn backtrace() {
    let fp: usize;
    unsafe { asm!("mov {}, x29", out(reg) fp) };
    calls(fp);
}
/// The same for a thread that does not run: where it was switched away.
pub fn backtrace_of(t: &Thread) {
    calls(t.ksp.get() + 80);
}
fn calls(mut fp: usize) {
    print!("calls:");
    for _ in 0..24 {
        if fp < DIRECT || fp % 8 != 0 {
            break;
        }
        let (next, ret) = unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
        print!(" {:#x}", ret);
        if next <= fp {
            break;
        }
        fp = next;
    }
    println!();
}
/// Buckets need a hypervisor, which this processor does not have yet.
pub fn inside() -> bool {
    false
}
pub fn give_way(_: &mut u64) {}
pub fn be_thrifty() {}
/// The virtual machine has one, but nobody presses it.
pub fn watch_button() {}
pub mod bucket {
    use crate::errno::*;
    use crate::fs::file::Ops;
    use alloc::sync::Arc;
    pub fn open() -> Res<Arc<dyn Ops>> {
        Err(ENODEV)
    }
    pub fn tell() {}
}
