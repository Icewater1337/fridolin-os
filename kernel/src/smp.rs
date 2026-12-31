//! Several processors under one lock.
//!
//! Programs run on all processors at once. Kernel code runs on one at a time:
//! whoever enters the kernel takes the lock, and leaves it on the way back to
//! a program or when there is nothing to do. With interrupts off in the
//! kernel, all of its code may go on believing that it is alone between two
//! places where it sleeps.
//!
//! Only two things happen without the lock: waiting for it, and answering
//! `ask`. Both touch nothing but this processor's own state.
use crate::arch;
use crate::proc::Thread;
use crate::sync::{Global, Var, HELD};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};

pub const MAX: usize = 64;

/// What each processor has of its own. All but `asked` belongs to the holder
/// of the lock.
#[repr(C)]
pub struct Cpu {
    pub arch: arch::PerCpu, // first: the assembler code knows its place
    pub id: Var<usize>,
    pub current: Global<Option<Arc<Thread>>>,
    pub last: Global<Option<Arc<Thread>>>, // ran before, not let go yet
    pub idle: Global<Option<Arc<Thread>>>, // runs when nothing else does
    pub waiting: Var<bool>,                // for an interrupt, with nothing to do
    pub kicked: Var<bool>,                 // an interrupt is on its way there
    pub resched: Var<bool>,
    pub slice_end: Var<u64>,
    pub armed: Var<u64>,  // when its timer rings
    pub toll: Var<u64>,   // nanoseconds that setting it takes
    pub root: Var<usize>, // the page tables in use
    pub fpu: Var<usize>,  // the thread whose registers are loaded
    pub switches: Var<u64>,
    pub queued_ns: Var<u64>, // time spent waiting for the lock
    asked: AtomicBool,
}
impl Cpu {
    const fn new() -> Cpu {
        Cpu {
            arch: arch::PerCpu::new(),
            id: Var::new(0),
            current: Global::new(None),
            last: Global::new(None),
            idle: Global::new(None),
            waiting: Var::new(false),
            kicked: Var::new(false),
            resched: Var::new(false),
            slice_end: Var::new(0),
            armed: Var::new(u64::MAX),
            toll: Var::new(0),
            root: Var::new(0),
            fpu: Var::new(0),
            switches: Var::new(0),
            queued_ns: Var::new(0),
            asked: AtomicBool::new(false),
        }
    }
}
static CPUS: [Cpu; MAX] = [const { Cpu::new() }; MAX];
static COUNT: AtomicUsize = AtomicUsize::new(1);

#[inline]
pub fn me() -> &'static Cpu {
    unsafe { &*arch::this_cpu() }
}
pub fn cpu(id: usize) -> &'static Cpu {
    &CPUS[id]
}
/// The processors that run, numbered from 0 without gaps.
pub fn all() -> &'static [Cpu] {
    &CPUS[..COUNT.load(Acquire)]
}
pub fn count() -> usize {
    COUNT.load(Acquire)
}
/// One bit for each of them.
pub fn all_mask() -> u64 {
    u64::MAX >> (64 - count())
}
fn others() -> impl Iterator<Item = &'static Cpu> {
    let id = me().id.get();
    all().iter().filter(move |c| c.id.get() != id)
}
/// Does another processor run a program with these page tables?
pub fn others_use(root: usize) -> bool {
    others().any(|c| c.root.get() == root)
}

// ---- the lock ----
static TAKEN: AtomicBool = AtomicBool::new(true); // the first processor starts with it
/// The number plus one of a processor that has waited too long.
static URGENT: AtomicUsize = AtomicUsize::new(0);
const TOO_LONG: u64 = 100_000;
/// Then something hangs, and it is better to say so and start again. Emulated
/// machines on a busy computer stand still for seconds.
const FOR_EVER: u64 = 60_000_000_000;

/// `stay=N`: tells when somebody had the lock for more than N microseconds.
pub static STAY: Var<u64> = Var::new(0);
static SINCE: Var<u64> = Var::new(0);

#[inline]
pub fn enter() {
    if URGENT.load(Relaxed) != 0 || TAKEN.swap(true, Acquire) {
        enter_slowly();
    }
    if STAY.get() != 0 {
        SINCE.set(arch::now());
    }
}
#[cold]
fn stayed() {
    let long = arch::now().saturating_sub(SINCE.get()) / 1000;
    if long > STAY.get() {
        let t = me().current.get().as_ref().expect("a thread");
        println!("stay: {} us, process {} of cell {}, thread {}, call {} {:x?}{}", long, t.proc.pid, t.proc.cell_id(), t.tid.get(), t.last_call.get(), t.last_args.get(), if t.dying.get() { ", ending" } else { "" });
    }
}
#[cold]
fn enter_slowly() {
    let me = me();
    let mark = me.id.get() + 1;
    let t0 = arch::now();
    let (mut n, mut since) = (0u32, 0);
    loop {
        let urgent = URGENT.load(Relaxed);
        if (urgent == 0 || urgent == mark) && !TAKEN.load(Relaxed) && !TAKEN.swap(true, Acquire) {
            break;
        }
        // Who holds the lock may be waiting for an answer from here.
        answer();
        core::hint::spin_loop();
        n = n.wrapping_add(1);
        if n % 128 == 0 {
            arch::give_way(&mut since);
        }
        if n % 64 == 0 && urgent == 0 && arch::now().saturating_sub(t0) > TOO_LONG {
            let _ = URGENT.compare_exchange(0, mark, Relaxed, Relaxed);
        }
        if n % (1 << 20) == 0 && arch::now().saturating_sub(t0) > FOR_EVER && !arch::inside() {
            // Without the lock, but nobody else moves any more.
            panic!("the kernel hangs: processor {} waits for 60 s", me.id.get());
        }
    }
    if URGENT.load(Relaxed) == mark {
        URGENT.store(0, Relaxed);
    }
    me.queued_ns.set(me.queued_ns.get() + arch::now().saturating_sub(t0));
}
#[inline]
pub fn leave() {
    assert!(*HELD.get() == 0, "left the kernel with a lock held");
    if STAY.get() != 0 {
        stayed();
    }
    TAKEN.store(false, Release);
}

/// Lets a processor in that waits, if there is one.
pub fn let_in() {
    if URGENT.load(Relaxed) != 0 || STAY.get() != 0 {
        leave();
        enter();
    }
}

/// The same in the middle of long work that may also be done with a lock held.
pub fn rest() {
    if *HELD.get() == 0 {
        let_in();
    }
}

// ---- messages ----
/// Makes another processor come into the kernel, if it is not on its way.
pub fn kick(c: &Cpu) {
    if c.id.get() != me().id.get() && !c.kicked.replace(true) {
        arch::interrupt_cpu(c, arch::KICK);
    }
}
/// Makes the chosen processors run `arch::answer` and waits until they have.
pub fn ask(who: impl Fn(&Cpu) -> bool) {
    let mut mask = 0u64;
    for c in others() {
        if who(c) {
            mask |= 1 << c.id.get();
            c.asked.store(true, Release);
            arch::interrupt_cpu(c, arch::ASK);
        }
    }
    for c in others() {
        let (mut n, mut since) = (0u32, 0);
        while mask >> c.id.get() & 1 != 0 && c.asked.load(Acquire) {
            core::hint::spin_loop();
            n = n.wrapping_add(1);
            if n % 128 == 0 {
                arch::give_way(&mut since);
            }
        }
    }
}
/// Called without the lock.
pub fn answer() {
    let me = me();
    if me.asked.load(Acquire) {
        arch::answer();
        me.asked.store(false, Release);
    }
}

// ---- start ----
/// Starts the other processors, one after the other. Each has a stack: that of
/// its idle thread.
pub fn start_others(want: usize) {
    for id in 1..want {
        let c = cpu(id);
        c.id.set(id);
        c.root.set(arch::kernel_root());
        let stack = c.idle.get().as_ref().expect("idle thread").stack_top();
        if !arch::start_cpu(c, stack) {
            println!("processor {} does not start", id);
            return;
        }
        // It counts itself in once its own state is set up.
        let t0 = arch::now();
        while COUNT.load(Acquire) == id {
            core::hint::spin_loop();
            if arch::now().saturating_sub(t0) > 2_000_000_000 {
                println!("processor {} does not answer", id);
                return;
            }
        }
    }
}
/// The first shared code a further processor runs.
pub fn join() -> ! {
    let c = me();
    *c.current.get() = c.idle.get().clone();
    COUNT.store(c.id.get() + 1, Release);
    enter();
    crate::sched::idle()
}
