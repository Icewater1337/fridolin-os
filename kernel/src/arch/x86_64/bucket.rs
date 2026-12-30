//! Buckets: virtual machines, made of what a program has anyway. The machine's
//! memory is a part of the program's own, its processors are threads of it. So
//! everything that holds for programs holds for a bucket too: the scheduler, the
//! limits of a cell, the end of it all.
//!
//! The kernel keeps only what is needed at every moment: the way in and out, the
//! interrupt controllers and clocks of the machine's processors, and what a
//! processor says about itself. Everything else the program does (`init/machine.go`),
//! in a cell of its own: whoever breaks out of the machine is still in there. No
//! instruction is ever imitated by reading the machine's code.
use super::svm::{self, at, exit, Block};
use super::*;
use crate::fs::file::{File, Ops};
use crate::mm::frame::Frame;
use crate::mm::pagetable::PageTable;
use crate::mm::user;
use crate::time::{self, Alarm, TimerId, What};
use crate::wait::{self, WaitQueue};
use crate::sync::Mutex;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

mod pc;

/// Where the program has the machine's memory: one entry of its first page
/// table. What it maps there, the machine sees from address 0 on.
const SLOT: usize = 0x4000_0000_0000;
const SIZE: usize = 1 << 39;
const MOST: usize = 32; // processors of a machine

// What the program can ask for.
const MAKE: u32 = 0xf501; // with so many processors, and AS_PC
const START: u32 = 0xf502; // the first one, here: [address, what it finds in rbx]
const RUN: u32 = 0xf503; // a processor, until there is something to do: `Run`
const INTERRUPT: u32 = 0xf504; // the first processor, with this number; a PC: [address, data]
// Only of a PC.
const RESTART: u32 = 0xf505; // 0: all processors off; 1: as after switching on
const APIC: u32 = 0xf506; // [processor, register, write it?, value], and the answer there
const LOOK: u32 = 0xf507; // [processor]: how it is, for whoever looks for a mistake
const AS_PC: usize = 1 << 16;

/// What comes back from RUN, as numbers in the program's memory.
#[derive(Clone, Copy, Default)]
struct Run {
    cpu: u64,
    answer: u64, // to the last call
    why: u64,
    what: u64, // and a, b, c: of a call; else what is known about the end
    a: u64,
    b: u64,
    c: u64,
}
const NOTHING: u64 = 0; // a signal came, or the like: go on
const CALL: u64 = 1;
const STOPPED: u64 = 2; // the processor gave up: a fault while it told of a fault
const OUTSIDE: u64 = 3; // memory that is not there
const REFUSED: u64 = 4; // the machine's state makes no sense

const VALID: u64 = 1 << 31; // of an event for the machine
const OFFER: u64 = 1 << 8; // of an interrupt, in the field for them
const UD: u64 = 6;
const GP: u64 = 13;

pub struct Machine {
    space: u64, // of the program
    their_root: usize,
    tables: PageTable, // what the machine has of the program's memory, see `fault`
    changes: Var<u64>, // counts what processors have to forget
    cpus: Vec<Arc<Vcpu>>,
    pc: Option<pc::Whole>,
}
static ALL: Global<Vec<Weak<Machine>>> = Global::new(Vec::new());

#[derive(Clone, Copy, PartialEq, Debug)]
enum Life {
    Off,
    Halted,
    Runs,
}
/// What others want from a processor: to be off, or to start at this page.
#[derive(Clone, Copy, PartialEq)]
enum Wish {
    Off,
    Start(u64),
    PowerOn,
    PowerOff,
}
/// The numbers a processor's memory of page tables goes by.
#[derive(Clone, Copy, PartialEq)]
struct Tag {
    on: usize,
    round: u64,
    number: u32,
    changes: u64,
}
const NO_TAG: Tag = Tag { on: usize::MAX, round: 0, number: 0, changes: 0 };

struct Vcpu {
    id: usize,
    block: Block,
    regs: Global<[u64; 14]>, // rbx rcx rdx rsi rdi rbp r8..r15
    fpu: Frame,              // the machine's, while the program's are loaded
    program: Frame,          // and the other way round
    xcr0: Var<u64>,
    busy: Var<bool>, // some thread runs it
    asked: Var<bool>, // and has an answer to give
    on: Var<Option<usize>>, // in the machine right now, on this processor
    queue: WaitQueue,
    life: Var<Life>,
    wish: Var<Option<Wish>>,
    tag: Var<Tag>,
    // Its interrupt controller.
    wanted: Var<[u64; 4]>,
    served: Var<[u64; 4]>,
    offered: Var<Option<usize>>,
    nmi: Var<bool>,
    least: Var<u32>,        // "task priority"
    clock: Var<(u32, u32)>, // what to do when it rings, how to divide
    due: Var<Option<TimerId>>,
    count: Global<[u64; pc::WORDS]>, // how often it came out, and why: see `pc::KINDS`
    pc: Option<pc::Side>,
}

// ---- processors that machines run on ----
struct Host {
    own: Block, // our own state, while we are away
    _save: Frame,
    round: u64,
    next: u32,
    last: usize, // the processor of a machine that ran here last
    away: bool,  // `own` is as it was left, and `loaded` may be somebody else's
    loaded: u64, // which large registers are switched on (XCR0)
    left: u64,   // when it came out the last time
}
static HOSTS: [Global<Option<Host>>; smp::MAX] = [const { Global::new(None) }; smp::MAX];
/// How many numbers there are, and what the processors can do.
static ABLE: Var<Option<(u32, u32)>> = Var::new(None);
/// What stops a machine: all ports, and all registers of the model but a few.
static MAPS: Var<usize> = Var::new(0);

/// `svm::FREE`, if this is a virtual machine itself.
static FREE: Var<usize> = Var::new(0);

fn prepare() -> Res<()> {
    if MAPS.get() != 0 {
        return Ok(());
    }
    let can = svm::able().ok_or(ENODEV)?;
    let _all = frame::no_charge();
    let maps = frame::alloc_block(3).ok_or(ENOMEM)?;
    let bytes = unsafe { core::slice::from_raw_parts_mut(phys_to_virt(maps) as *mut u8, 8 * PAGE) };
    bytes.fill(0xff);
    // Two bits for each register. These are part of what is saved and loaded.
    for m in [0x174, 0x175, 0x176, 0x277, 0xc000_0081u32, 0xc000_0082, 0xc000_0083, 0xc000_0084, 0xc000_0100, 0xc000_0101, 0xc000_0102] {
        let n = 4 * PAGE + if m >> 31 != 0 { 2048 } else { 0 } + (m as usize & 0x1fff) / 4;
        bytes[n] &= !(3 << (m % 4 * 2));
    }
    ABLE.set(Some(can));
    MAPS.set(maps);
    FREE.set(if cpuid(1, 0)[2] >> 31 != 0 && !pc::emulated() { svm::FREE } else { 0 });
    Ok(())
}
/// This processor, made ready for machines.
fn host() -> Res<&'static mut Host> {
    let h = HOSTS[smp::me().id.get()].get();
    if h.is_none() {
        let _all = frame::no_charge();
        let (own, save) = (Block::new().ok_or(ENOMEM)?, Frame::zeroed().ok_or(ENOMEM)?);
        unsafe { svm::enable(save.pa()) };
        *h = Some(Host { own, _save: save, round: 1, next: 1, last: 0, away: false, loaded: XMASK.get(), left: 0 });
    }
    Ok(h.as_mut().unwrap())
}

/// Before another thread runs here, or the program goes on: what a trip leaves behind,
/// because the next one mostly follows at once.
pub fn home() {
    if let Some(h) = HOSTS[smp::me().id.get()].get() {
        if core::mem::replace(&mut h.away, false) && h.loaded != XMASK.get() {
            h.loaded = XMASK.get();
            unsafe { xsetbv(h.loaded) };
        }
    }
}
/// The shortest trip so far, in cycles: inside, and outside from one to the next.
static TRIP: [Var<u64>; 2] = [const { Var::new(u64::MAX) }; 2];
fn trip() -> u64 {
    TRIP[0].get().saturating_add(TRIP[1].get())
}
/// How long a machine's clocks rest at least, in nanoseconds. Each time one rings costs
/// a few trips, and they must not eat up the processor: neither when a machine asks for
/// a very fast one, nor where we are a guest ourselves and a trip takes 200
/// microseconds instead of one.
fn rest() -> u64 {
    let ns = trip() as u128 * 1_000_000_000 / machine::TSC_HZ.get().max(1) as u128;
    (100 * ns).clamp(50_000, 8_000_000) as u64
}

// ---- memory ----
/// Something changed in the page tables of a program: `tlb_flush`. Its machine
/// loses what it has of that, and gets it anew when it needs it. The processors
/// are out by the time they are asked to forget; on their way back in they take a
/// new number, under which nothing is remembered.
#[inline]
pub fn forget(root: usize, start: usize, end: usize) {
    if end > SLOT && start < SLOT + SIZE {
        for m in ALL.get().iter().filter_map(|w| w.upgrade()).filter(|m| m.their_root == root) {
            m.tables.each(start.max(SLOT) - SLOT, end.min(SLOT + SIZE) - SLOT, |_, e| *e = 0);
            m.changes.set(m.changes.get() + 1);
        }
    }
}

/// What all machines are doing.
pub fn tell() {
    for m in ALL.get().iter().filter_map(|w| w.upgrade()) {
        for v in &m.cpus {
            let (b, set) = (&v.block, |l: [u64; 4]| format!("{:x}.{:x}.{:x}.{:x}", l[3], l[2], l[1], l[0]));
            println!(
                "machine {} processor {}: {:?} on {:?} busy {} rip {:#x} flags {:#x} cr3 {:#x} wanted {} served {} offered {:?} least {} clock {:?} in {} us",
                m.space,
                v.id,
                v.life.get(),
                v.on.get(),
                v.busy.get(),
                b.get::<u64>(at::RIP),
                b.get::<u64>(at::RFLAGS),
                b.get::<u64>(at::CR3),
                set(v.wanted.get()),
                set(v.served.get()),
                v.offered.get(),
                v.least.get(),
                v.clock.get(),
                v.due.get().map_or(-1, |d| (d.0 as i64 - time::now() as i64) / 1000)
            );
        }
    }
}

impl Machine {
    fn new(cpus: usize, as_pc: bool) -> Res<Arc<Machine>> {
        if cpus == 0 || cpus > MOST {
            return Err(EINVAL);
        }
        let s = sched::current().space().ok_or(EINVAL)?;
        // The program's own processor never runs what lies there.
        s.inner.lock().pt.entry(SLOT).ok_or(ENOMEM)?;
        unsafe { (*(phys_to_virt(s.root) as *mut [u64; 512]))[SLOT >> 39] |= pte::NX };
        let tables = PageTable::empty().ok_or(ENOMEM)?;
        let cpus = (0..cpus).map(|i| Vcpu::new(i, tables.root, as_pc)).collect::<Res<Vec<_>>>()?;
        let m = Arc::new(Machine { space: s.id, their_root: s.root, tables, changes: Var::new(1), cpus, pc: as_pc.then(pc::Whole::default) });
        ALL.get().retain(|w| w.strong_count() > 0);
        ALL.get().push(Arc::downgrade(&m));
        Ok(m)
    }
    fn run(&self, r: &mut Run) -> Res<()> {
        let v = self.cpus.get(r.cpu as usize).ok_or(EINVAL)?;
        if v.busy.replace(true) {
            return Err(EBUSY);
        }
        if v.asked.replace(false) {
            v.block.set(at::RAX, r.answer);
        }
        // While others run in between, the machine's registers count as the
        // thread's.
        xsave(v.program.ptr());
        xrstor(v.fpu.ptr());
        no_keys();
        let end = loop {
            if let Some(e) = self.step(v) {
                break e;
            }
        };
        home();
        xsave(v.fpu.ptr());
        xrstor(v.program.ptr());
        v.busy.set(false);
        [r.why, r.what, r.a, r.b, r.c] = end;
        v.asked.set(r.why == CALL);
        Ok(())
    }
    /// Once in and out, or whatever has to come before that.
    fn step(&self, v: &Arc<Vcpu>) -> Option<[u64; 5]> {
        const LATER: Option<[u64; 5]> = Some([NOTHING, 0, 0, 0, 0]);
        // What `proc::before_user` does for programs.
        let t = sched::current();
        if t.interrupted() {
            return LATER;
        }
        if frame::too_much() && crate::cell::relief() {
            return None;
        }
        if t.proc.cpu_clocks.iter().any(|c| c.get().0 > 0) {
            sched::charge();
        }
        if sched::need_resched() {
            sched::yield_now(false);
            return None;
        }
        if v.pc.is_some() {
            if let Some(n) = self.news(v) {
                return Some(n);
            }
            v.leave_messages();
        }
        if !v.ready() {
            return match wait::on(&v.queue, || (v.ready() || v.has_messages()).then_some(())) {
                Ok(()) => None,
                Err(_) => LATER,
            };
        }
        match v.wish.replace(None) {
            Some(Wish::Off) => {
                v.life.set(Life::Off);
                return None;
            }
            Some(Wish::Start(page)) => v.begin(page),
            Some(Wish::PowerOn) => v.power_on(),
            Some(Wish::PowerOff) => {
                v.power_on();
                v.life.set(Life::Off);
                return None;
            }
            None => {}
        }
        v.deliver();
        let gave = v.block.get::<u64>(at::EVENT);
        if self.enter(v).is_err() {
            proc::out_of_memory();
            return None;
        }
        let b = &v.block;
        // An event that did not get through has to come again. What an instruction
        // caused does so by itself, as it starts anew. So only what we gave is given
        // again: nothing else would be right, and where we are a guest ourselves,
        // the layers below us sometimes tell here of a fault that is long over.
        let event = b.get::<u64>(at::INFO_EVENT);
        let ours = event as u32 == gave as u32 && matches!((event >> 8 & 7, event & 0xff), (2, _) | (3, 1));
        b.set(at::EVENT, if event & VALID != 0 && ours { event } else { 0 });
        v.taken(event);
        self.leave(v)
    }
    /// Lets the processor run.
    fn enter(&self, v: &Vcpu) -> Res<()> {
        let h = host()?;
        let here = smp::me().id.get();
        let (numbers, _) = ABLE.get().ok_or(ENODEV)?;
        let tag = v.tag.get();
        v.block.set(at::FLUSH, 0u8);
        if tag.on != here || tag.round != h.round || tag.changes != self.changes.get() {
            if h.next >= numbers {
                h.next = 1;
                h.round += 1;
                v.block.set(at::FLUSH, 1u8); // all numbers, all memory
            }
            v.tag.set(Tag { on: here, round: h.round, number: h.next, changes: self.changes.get() });
            v.block.set(at::ASID, h.next);
            h.next += 1;
        }
        runs_for(sched::current().proc.cell_id());
        if h.last != v.block.pa() {
            h.last = v.block.pa();
            no_keys(); // the one before may have left something there
        }
        v.on.set(Some(here));
        sched::arm();
        smp::leave();
        let how = if core::mem::replace(&mut h.away, true) { svm::KNOWN } else { 0 } | FREE.get();
        unsafe {
            if h.loaded != v.xcr0.get() {
                h.loaded = v.xcr0.get();
                xsetbv(h.loaded);
            }
            v.swap_debug(false);
            let begin = cycles();
            svm::x86_enter_machine(v.block.pa(), v.regs.get(), h.own.pa(), how);
            let end = cycles();
            if how & svm::KNOWN != 0 {
                TRIP[1].set(TRIP[1].get().min(begin.saturating_sub(h.left)));
            }
            TRIP[0].set(TRIP[0].get().min(end.saturating_sub(begin)));
            h.left = end;
            v.count.get()[1] += end.saturating_sub(begin);
            v.swap_debug(true);
        }
        smp::enter();
        v.on.set(None);
        Ok(())
    }
    /// Why it came out, and what follows from that.
    fn leave(&self, v: &Arc<Vcpu>) -> Option<[u64; 5]> {
        let b = &v.block;
        let (why, info, more) = (b.get::<u64>(at::EXIT), b.get::<u64>(at::INFO_1), b.get::<u64>(at::INFO_2));
        let r = v.regs.get();
        let system = b.get::<u8>(at::CPL) == 0;
        v.counted(why, info);
        if self.pc.is_some() {
            if let Some(done) = self.pc_leave(v, why, info, more) {
                return done;
            }
        }
        match why {
            exit::INTERRUPT..=exit::INIT => {}
            exit::PAGE => return self.fault(v, info, more as usize),
            exit::HLT => {
                v.skip(1);
                v.life.set(Life::Halted);
            }
            exit::MSR => {
                let m = r[1] as u32;
                let done = if info == 0 {
                    self.read(v, m).map(|x| {
                        b.set(at::RAX, x & 0xffff_ffff);
                        r[2] = x >> 32;
                    })
                } else {
                    self.write(v, m, r[2] << 32 | b.get::<u64>(at::RAX) & 0xffff_ffff)
                };
                match done {
                    Some(()) => v.skip(2),
                    None => {
                        if self.pc.is_some() {
                            self.unknown(m, (info != 0).then_some(r[2] << 32 | b.get::<u64>(at::RAX) & 0xffff_ffff));
                        }
                        v.raise(GP, Some(0))
                    }
                }
            }
            // Only its kernel may ask, not the programs in there.
            exit::CALL if system => {
                let (what, a, b_, c) = (b.get::<u64>(at::RAX), r[0], r[1], r[2]);
                v.skip(3);
                match what {
                    inside::YIELD => sched::yield_now(true),
                    inside::GIVE_BACK => {
                        let (a, len) = (a as usize, b_ as usize);
                        if a.checked_add(len).is_some_and(|e| e <= SIZE) {
                            let _ = sched::current().space().map(|s| s.discard(SLOT + a, len));
                        }
                    }
                    _ => return Some([CALL, what, a, b_, c]),
                }
            }
            exit::CPUID => {
                let [a, b_, c, d] = self.cpuid(v, b.get::<u64>(at::RAX) as u32, r[1] as u32);
                b.set(at::RAX, a as u64);
                (r[0], r[1], r[2]) = (b_ as u64, c as u64, d as u64);
                v.skip(2);
            }
            exit::XSETBV => {
                let x = r[2] << 32 | b.get::<u64>(at::RAX) & 0xffff_ffff;
                let whole = |part: u64| x & part == 0 || x & part == part;
                if system && r[1] as u32 == 0 && x & 1 != 0 && x & !XMASK.get() == 0 && whole(0xe0) && (x & 4 == 0 || x & 2 != 0) && (x & 0xe0 == 0 || x & 4 != 0) {
                    v.xcr0.set(x);
                    v.skip(3);
                } else {
                    v.raise(GP, Some(0));
                }
            }
            // There are no ports. Reading one says what an empty one says.
            exit::IO if info & 4 == 0 => {
                if info & 1 != 0 {
                    let size = info >> 4 & 7; // 1, 2 or 4 bytes
                    let mask = if size == 4 { u64::MAX } else { (1 << (8 * size)) - 1 };
                    b.set(at::RAX, if size == 4 { 0xffff_ffff } else { b.get::<u64>(at::RAX) | mask });
                }
                v.jump(more);
            }
            exit::IO | exit::RDPMC => v.raise(GP, Some(0)),
            exit::INVD | exit::WBINVD => v.skip(2),
            // They are caught only because a machine can bring them about without
            // end while they are being told, and then nothing else gets through.
            exit::DEBUG => v.raise(1, None),
            // It asks for that exception, by an instruction. The processor names its place
            // instead of the next one, and whoever returns there does it again, for ever.
            exit::ICEBP => {
                v.jump(b.get::<u64>(at::RIP).wrapping_add(1));
                v.raise(1, None);
            }
            exit::ALIGNMENT => v.raise(17, Some(0)),
            exit::BROKEN => panic!("the processor reports that it is broken"),
            exit::SHUTDOWN | exit::TASK_SWITCH => return Some([STOPPED, why, b.get(at::RIP), b.get(at::RSP), b.get(at::CR3)]),
            exit::REFUSED => return Some([REFUSED, why, b.get(at::RIP), b.get(at::CR0), b.get(at::EFER)]),
            _ => v.raise(UD, None),
        }
        None
    }
    /// It touched memory that is not there, or not like that. What the program has
    /// there, the machine gets into tables of its own.
    ///
    /// Using the program's tables for both would be simpler, and right by the
    /// manual. But where we are a guest ourselves, Linux's KVM guards the tables of
    /// machines against writing; it takes our processor's way through them for
    /// that, and then the program read an entry of a table instead of its data.
    fn fault(&self, v: &Vcpu, info: u64, address: usize) -> Option<[u64; 5]> {
        let want = if info & 2 != 0 {
            space::W
        } else if info & 16 != 0 {
            space::X
        } else {
            space::R
        };
        if info & 1 != 0 {
            v.tag.set(NO_TAG); // there already: then what it remembers is old
        }
        if self.pc.is_some() && address < SIZE && self.large(v, address, want) {
            return None;
        }
        let r = if address < SIZE { space::serve(SLOT + address, want) } else { Err(space::Fault::NotMapped) };
        match r {
            Ok(()) => {
                let around = if self.pc.is_some() { self.more(address, want) } else { 16 * PAGE };
                if !self.show(address, around) {
                    proc::out_of_memory();
                }
                None
            }
            Err(space::Fault::NoMemory) => {
                proc::out_of_memory();
                None
            }
            Err(_) => {
                v.count.get()[2] += 1;
                Some([OUTSIDE, info, address as u64, v.block.get(at::RIP), 0])
            }
        }
    }
    /// Takes over what the program has at this address and around it.
    fn show(&self, address: usize, around: usize) -> bool {
        let Some(s) = sched::current().space() else { return true };
        let i = s.inner.lock();
        let from = SLOT + (address & !(around - 1));
        let mut enough = true;
        i.pt.each(from, from + around, |va, e| {
            if *e & 1 != 0 && enough {
                match self.tables.entry(va - SLOT) {
                    Some(t) => *t = *e,
                    None => enough = false,
                }
            }
        });
        enough
    }
    /// What the processor says about itself: what is there, without what a
    /// machine cannot have.
    fn cpuid(&self, v: &Vcpu, leaf: u32, sub: u32) -> [u32; 4] {
        if let Some(x) = self.pc.as_ref().and_then(|_| self.pc_cpuid(v, leaf, sub)) {
            return x;
        }
        let [a, b, c, d] = cpuid(leaf, sub);
        let id = v.id as u32;
        let mask = XMASK.get();
        match leaf {
            0x4000_0000 => [0x4000_0001, inside::NAME[0], inside::NAME[1], inside::NAME[2]],
            0x4000_0001 => {
                let hz = machine::TSC_HZ.get();
                [0, hz as u32, (hz >> 32) as u32, self.cpus.len() as u32]
            }
            0 => [a.min(0x1f), b, c, d],
            1 => {
                let xsave = (v.block.get::<u64>(at::CR4) >> 18 & 1) as u32;
                let gone = 1 << 3 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8 | 1 << 15 | 1 << 18 | 1 << 24 | 1 << 27;
                let many = (self.cpus.len() > 1) as u32;
                [
                    a,
                    b & 0xffff | (self.cpus.len() as u32) << 16 | id << 24,
                    c & !gone | xsave << 27 | 1 << 21 | 1 << 31,
                    d & !(1 << 7 | 1 << 12 | 1 << 14 | 1 << 21 | 1 << 22 | 1 << 28 | 1 << 29 | 1 << 31) | many << 28,
                ]
            }
            4 | 0x8000_001d => [a & 0x3fff, b, c, d], // caches, each for one processor
            7 if sub == 0 => [a.min(1), b & 0xf1bf_07a9, c & 0x1840_5f46, d & 0x110],
            7 if sub == 1 => [a & 0x30, 0, 0, 0],
            0xb | 0x1f => [0, 0, sub & 0xff, id],
            0xd => match sub {
                0 => [a & mask as u32, b, c, 0],
                1 => [a & 7, b, 0, 0],
                n if n < 32 && mask >> n & 1 != 0 => [a, b, c, d],
                _ => [0; 4],
            },
            2 | 0x14..=0x16 | 0x8000_0002..=0x8000_0006 => [a, b, c, d],
            0x8000_0000 => [a.min(0x8000_0021), b, c, d],
            0x8000_0001 => [a, b, c & 0x1e1, d & !(1 << 7 | 1 << 12 | 1 << 14 | 1 << 25)],
            0x8000_0007 => [0, 0, 0, d & 1 << 8],
            0x8000_0008 => [a & 0xffff, 0, 0, 0],
            _ => [0; 4],
        }
    }
    fn read(&self, v: &Vcpu, m: u32) -> Option<u64> {
        self.pc.as_ref().and_then(|_| self.pc_read(v, m)).unwrap_or_else(|| v.read(m))
    }
    /// Writes a register of the model. None: there is no such thing.
    fn write(&self, v: &Arc<Vcpu>, m: u32, x: u64) -> Option<()> {
        if let Some(done) = self.pc.as_ref().and_then(|_| self.pc_write(v, m, x)) {
            return done;
        }
        match m {
            0xc000_0080 => {
                const SCE: u64 = 1;
                const LME: u64 = 1 << 8;
                const LMA: u64 = 1 << 10;
                const NXE: u64 = 1 << 11;
                let old = v.block.get::<u64>(at::EFER);
                if x & !(SCE | LME | LMA | NXE) != 0 || (x ^ old) & LME != 0 && v.block.get::<u64>(at::CR0) >> 31 & 1 != 0 {
                    return None;
                }
                v.block.set(at::EFER, x & !LMA | old & LMA | svm::EFER_SVME);
            }
            0x1b => {}
            0x808 => v.least.set(x as u32 & 0xff),
            0x80b => {
                if let Some(n) = highest(&v.served.get()) {
                    v.served.set(without(v.served.get(), n));
                }
            }
            0x830 => {
                let to = self.cpus.get((x >> 32) as usize)?;
                match x >> 8 & 7 {
                    0 => to.interrupt(x as usize & 0xff),
                    4 => {
                        to.nmi.set(true);
                        to.look();
                    }
                    5 => to.wish(Wish::Off),
                    6 if to.life.get() == Life::Off || to.wish.get().is_some() => to.wish(Wish::Start(x & 0xff)),
                    _ => {}
                }
            }
            0x832 => v.clock.set((x as u32, v.clock.get().1)),
            0x83e => v.clock.set((v.clock.get().0, x as u32)),
            0x838 => {
                v.no_clock();
                if x as u32 != 0 {
                    let by = v.clock.get().1;
                    let shift = ((by & 3 | by >> 1 & 4) + 1) & 7;
                    v.due.set(Some(time::add(time::now() + ((x as u32 as u64) << shift), What::Ring(v.clone()))));
                }
            }
            0x800..=0x8ff => {}
            _ => return None,
        }
        Some(())
    }
}
impl Vcpu {
    fn new(id: usize, root: usize, as_pc: bool) -> Res<Arc<Vcpu>> {
        let page = || Frame::zeroed().ok_or(ENOMEM);
        let block = Block::new().ok_or(ENOMEM)?;
        // Everything that could change something outside of the machine.
        let one = |bits: &[u32]| bits.iter().fold(0u32, |a, b| a | 1 << b);
        block.set(at::INTERCEPT_DR, u32::MAX);
        block.set(at::INTERCEPT_EXCEPTIONS, one(&[1, 17, 18]));
        block.set(at::INTERCEPT_1, one(&[0, 1, 2, 3, 15, 18, 19, 22, 24, 26, 27, 28, 29, 30, 31]));
        block.set(at::INTERCEPT_2, one(&[0, 1, 2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14]));
        block.set(at::IO_MAP, MAPS.get() as u64);
        block.set(at::MSR_MAP, (MAPS.get() + 4 * PAGE) as u64);
        block.set(at::NESTED, 1u64);
        block.set(at::NESTED_ROOT, root as u64);
        block.set(at::PAT, 0x0007_0406_0007_0406u64);
        let v = Vcpu {
            id,
            block,
            regs: Global::new([0; 14]),
            fpu: page()?,
            program: page()?,
            xcr0: Var::new(1),
            busy: Var::new(false),
            asked: Var::new(false),
            on: Var::new(None),
            queue: WaitQueue::new(),
            life: Var::new(Life::Off),
            wish: Var::new(None),
            tag: Var::new(NO_TAG),
            wanted: Var::new([0; 4]),
            served: Var::new([0; 4]),
            offered: Var::new(None),
            nmi: Var::new(false),
            least: Var::new(0),
            clock: Var::new((1 << 16, 0)),
            due: Var::new(None),
            count: Global::new([0; pc::WORDS]),
            pc: as_pc.then(pc::Side::new),
        };
        fpu_init(v.fpu.ptr());
        Ok(Arc::new(v))
    }
    /// The state after the start signal: 16 bits, at the beginning of a page.
    fn begin(&self, page: u64) {
        let b = &self.block;
        *self.regs.get() = [0; 14];
        b.segment(at::CS, (page << 8) as u16, 0x9b, 0xffff, page << 12);
        for s in [at::ES, at::SS, at::DS, at::FS, at::GS] {
            b.segment(s, 0, 0x93, 0xffff, 0);
        }
        self.clean();
        b.set(at::CR0, 0x10u64);
        b.set(at::RIP, 0u64);
        if self.pc.is_some() {
            self.after_start();
        }
    }
    /// The state in which a machine's first program starts, as the PVH protocol
    /// has it: 32 bits, all of the memory, no page tables.
    fn first(&self, entry: u64, rbx: u64) {
        let b = &self.block;
        *self.regs.get() = [0; 14];
        self.regs.get()[0] = rbx;
        b.segment(at::CS, 8, 0xc9b, u32::MAX, 0);
        for s in [at::ES, at::SS, at::DS, at::FS, at::GS] {
            b.segment(s, 0x10, 0xc93, u32::MAX, 0);
        }
        self.clean();
        b.set(at::CR0, 0x11u64);
        b.set(at::RIP, entry);
    }
    fn clean(&self) {
        let b = &self.block;
        b.segment(at::TR, 0, 0x8b, 0xffff, 0);
        b.segment(at::LDTR, 0, 0x82, 0xffff, 0);
        b.segment(at::GDTR, 0, 0, 0xffff, 0);
        b.segment(at::IDTR, 0, 0, 0xffff, 0);
        b.set(at::CPL, 0u8);
        b.set(at::EFER, svm::EFER_SVME);
        b.set(at::CR3, 0u64);
        b.set(at::CR4, 0u64);
        b.set(at::RFLAGS, 2u64);
        b.set(at::RSP, 0u64);
        b.set(at::RAX, 0u64);
        b.set(at::DR6, 0xffff_0ff0u64);
        b.set(at::DR7, 0x400u64);
        b.set(at::SHADOW, 0u64);
        b.set(at::EVENT, 0u64);
        self.wanted.set([0; 4]);
        self.served.set([0; 4]);
        self.nmi.set(false);
        self.no_clock();
        self.life.set(Life::Runs);
    }
    /// Behind an instruction that we did in its place.
    fn skip(&self, length: u64) {
        let b = &self.block;
        let next = if ABLE.get().is_some_and(|(_, f)| f & 8 != 0) { b.get::<u64>(at::NEXT_RIP) } else { 0 };
        self.jump(if next != 0 { next } else { b.get::<u64>(at::RIP).wrapping_add(length) }); // it may lie at the very end
    }
    fn jump(&self, to: u64) {
        self.block.set(at::RIP, to);
        self.block.set(at::SHADOW, 0u64); // interrupts held off for one instruction
        // Whoever goes step by step wants to be told after this instruction as well.
        if self.block.get::<u64>(at::RFLAGS) >> 8 & 1 != 0 {
            self.block.set(at::DR6, self.block.get::<u64>(at::DR6) | 1 << 14);
            self.raise(1, None);
        }
    }
    // ---- interrupts ----
    fn open(&self) -> bool {
        self.block.get::<u64>(at::RFLAGS) >> 9 & 1 != 0
    }
    /// The interrupt whose turn it is, if there is one.
    fn next(&self) -> Option<usize> {
        let n = highest(&self.wanted.get())?;
        let least = (self.least.get() as usize >> 4).max(highest(&self.served.get()).map_or(0, |s| s >> 4));
        (n >> 4 > least).then_some(n)
    }
    fn ready(&self) -> bool {
        self.wish.get().is_some()
            || match self.life.get() {
                Life::Off => false,
                Life::Halted => self.nmi.get() || self.open() && self.next().is_some(),
                Life::Runs => true,
            }
    }
    /// Gives it what is due. The processor holds an interrupt until the machine
    /// takes some, and `taken` sees later whether it did.
    fn deliver(&self) {
        const OURS: u64 = 1 << 24; // its flag is for its own interrupts only
        let b = &self.block;
        self.life.set(Life::Runs);
        if b.get::<u64>(at::EVENT) & VALID == 0 && !self.steps() && self.nmi.replace(false) {
            b.set(at::EVENT, VALID | 2 << 8 | 2);
        }
        let n = if self.pc.is_some() { self.urgent() } else { self.next() };
        if self.pc.is_some() {
            self.unasked(n);
        }
        // From here on it may take it at any time, and then the same one may be wanted
        // once more, before we hear of the first: so it is not counted twice.
        if let Some(n) = n {
            self.wanted.set(without(self.wanted.get(), n));
        }
        self.offered.set(n);
        if self.pc.is_some() {
            return b.set(at::VIRTUAL_INTERRUPT, self.offer(n));
        }
        b.set(at::VIRTUAL_INTERRUPT, OURS | n.map_or(0, |n| (n as u64) << 32 | 1 << 20 | 0xf << 16 | OFFER));
    }
    /// It is out again. If it was about to take the interrupt, and something came
    /// in between, that is the event that did not get through.
    fn taken(&self, event: u64) {
        if self.pc.is_some() {
            self.note_priority();
        }
        if let Some(n) = self.offered.replace(None) {
            let lost = event as u32 as u64 == VALID | n as u64;
            if lost || self.block.get::<u64>(at::VIRTUAL_INTERRUPT) & OFFER != 0 {
                self.wanted.set(with(self.wanted.get(), n));
            } else if !self.ends_itself(n) {
                self.served.set(with(self.served.get(), n));
            }
        }
        if self.pc.is_some() {
            self.ended();
        }
    }
    /// An exception for the machine.
    fn raise(&self, n: u64, error: Option<u64>) {
        let b = &self.block;
        b.set(at::EVENT, VALID | 3 << 8 | n | error.map_or(0, |e| e << 32 | 1 << 11));
    }
    fn interrupt(&self, n: usize) {
        if (16..256).contains(&n) {
            self.wanted.set(with(self.wanted.get(), n));
            self.look();
        }
    }
    fn wish(&self, w: Wish) {
        self.wish.set(Some(w));
        self.look();
    }
    /// There is something new for it.
    fn look(&self) {
        self.queue.wake();
        if let Some(c) = self.on.get() {
            smp::kick(smp::cpu(c));
        }
    }
    fn quiet(&self) {
        self.no_clock();
        if self.pc.is_some() {
            self.no_clocks();
        }
    }
    fn no_clock(&self) {
        if let Some(t) = self.due.replace(None) {
            time::remove(t);
        }
    }
    fn read(&self, m: u32) -> Option<u64> {
        let part = |l: [u64; 4], n: u32| l[n as usize / 2] >> (n % 2 * 32) & 0xffff_ffff;
        Some(match m {
            0xc000_0080 => self.block.get::<u64>(at::EFER) & !svm::EFER_SVME,
            0x10 => cycles(),
            0x1b => 0xfee0_0c00 | if self.id == 0 { 0x100 } else { 0 },
            0x802 => self.id as u64,
            0x803 => 0x0005_0014,
            0x808 => self.least.get() as u64,
            0x80f => 0x1ff,
            0x810..=0x817 => part(self.served.get(), m - 0x810),
            0x820..=0x827 => part(self.wanted.get(), m - 0x820),
            0x832 => self.clock.get().0 as u64,
            0x83e => self.clock.get().1 as u64,
            0x800..=0x8ff => 0,
            _ => return None,
        })
    }
}
impl Drop for Machine {
    /// Clocks that go on ringing hold their processor.
    fn drop(&mut self) {
        self.cpus.iter().for_each(|v| v.quiet());
    }
}
impl Alarm for Vcpu {
    fn ring(self: Arc<Self>) {
        self.due.set(None);
        let what = self.clock.get().0;
        if what >> 16 & 1 == 0 {
            self.interrupt(what as usize & 0xff);
        }
        if self.pc.is_some() {
            self.timer_again();
        }
    }
}
fn highest(l: &[u64; 4]) -> Option<usize> {
    (0..4).rev().find(|i| l[*i] != 0).map(|i| 64 * i + 63 - l[i].leading_zeros() as usize)
}
fn with(mut l: [u64; 4], n: usize) -> [u64; 4] {
    l[n / 64] |= 1 << (n % 64);
    l
}
fn without(mut l: [u64; 4], n: usize) -> [u64; 4] {
    l[n / 64] &= !(1 << (n % 64));
    l
}

// ---- /dev/bucket ----
struct Control(crate::sync::Mutex<Option<Arc<Machine>>>);
pub fn open() -> Res<Arc<dyn Ops>> {
    prepare()?;
    Ok(Arc::new(Control(crate::sync::Mutex::new(None))))
}
impl Control {
    fn machine(&self) -> Res<Arc<Machine>> {
        let m = self.0.lock().clone().ok_or(EINVAL)?;
        // It is made of this program's memory, and runs nowhere else.
        if sched::current().space().is_none_or(|s| s.id != m.space) {
            return Err(EPERM);
        }
        Ok(m)
    }
}
impl Ops for Control {
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        match cmd {
            MAKE => {
                if self.0.lock().is_some() {
                    return Err(EBUSY);
                }
                let m = Machine::new(arg & !AS_PC, arg & AS_PC != 0)?;
                *self.0.lock() = Some(m);
            }
            START => {
                let [entry, rbx] = user::get::<[u64; 2]>(arg)?;
                let m = self.machine()?;
                let v = &m.cpus[0];
                if v.busy.get() || v.life.get() != Life::Off {
                    return Err(EBUSY);
                }
                v.first(entry, rbx);
            }
            RUN => {
                let [cpu, answer] = user::get::<[u64; 2]>(arg)?;
                let mut r = Run { cpu, answer, ..Run::default() };
                let m = self.machine()?;
                if m.pc.is_some() {
                    let v = m.cpus.get(cpu as usize).ok_or(EINVAL)?;
                    if v.busy.get() {
                        return Err(EBUSY);
                    }
                    let mut all = user::get::<[u64; pc::WORDS]>(arg)?;
                    v.change(&all);
                    m.run(&mut r)?;
                    v.show(&mut all);
                    all[..7].copy_from_slice(&[r.cpu, 0, r.why, r.what, r.a, r.b, r.c]);
                    user::put(arg, all)?;
                    return Ok(0);
                }
                m.run(&mut r)?;
                user::put(arg, [r.cpu, r.answer, r.why, r.what, r.a, r.b, r.c])?;
            }
            RESTART | APIC | INTERRUPT | LOOK if self.machine()?.pc.is_some() => {
                let m = self.machine()?;
                match cmd {
                    RESTART => m.restart(arg != 0),
                    APIC => {
                        let [cpu, at, write, x] = user::get::<[u64; 4]>(arg)?;
                        let x = m.apic(cpu as usize, at as usize, (write != 0).then_some(x as u32))?;
                        user::put(arg + 24, x as u64)?;
                    }
                    LOOK => {
                        let v = m.cpus.get(user::get::<u64>(arg)? as usize).ok_or(EINVAL)?;
                        for (i, part) in v.all().into_iter().enumerate() {
                            user::put(arg + 8 * pc::WORDS * i, part)?;
                        }
                    }
                    _ => {
                        let [address, data] = user::get::<[u64; 2]>(arg)?;
                        m.message(address, data);
                    }
                }
            }
            INTERRUPT => self.machine()?.cpus[0].interrupt(arg),
            _ => return Err(ENOTTY),
        }
        Ok(0)
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
