//! A machine that looks like an ordinary PC from outside, for systems that know
//! nothing of ours, such as Windows. Compared with a bucket the kernel does more in
//! three places, all of them things that are needed thousands of times a second:
//!
//! - each processor has a complete interrupt controller (APIC), as the manuals of
//!   AMD and Intel describe it, reached through memory or registers;
//! - the machine can use the interface that Microsoft publishes for guests of its
//!   own hypervisor ("Hypervisor Top Level Functional Specification"): time that is
//!   read from memory, clocks that ring once, less talk with the APIC;
//! - what is neither memory nor known here, ports and the registers of devices, goes
//!   to the program that keeps the machine, with the processor's registers. That one
//!   finds out what the instruction wanted (`pc/emulate.go`). The kernel never reads
//!   the machine's code here either.
use super::*;
use alloc::string::String;

/// What a RUN of such a machine hands over besides `Run`: a flag, the registers in
/// the order of their numbers, then what is needed to understand an address.
pub const WORDS: usize = 40;
const CHANGED: usize = 7; // the program has new values for the registers
const REGS: usize = 8; // rax rcx rdx rbx rsp rbp rsi rdi r8..r15, rip, flags
/// Where these are in `Vcpu::regs`; rax and rsp are in the block.
const PLACE: [usize; 16] = [99, 1, 2, 0, 99, 5, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13];

pub const PORT: u64 = 5; // [port, kind, next instruction, rax]
pub const DONE: u64 = 6; // [number]: an interrupt that a line holds was served
pub const RESET: u64 = 7; // it asks to be started anew
pub const CRASH: u64 = 8; // its system says why it gave up

/// The usual reasons for coming out, in the order in which they are counted.
const KINDS: [u64; 10] = [exit::PAGE, exit::MSR, exit::HLT, exit::IO, exit::INTERRUPT, exit::CPUID, exit::CALL, exit::DEBUG, exit::WRITE_CR8, 0x64];
const APIC: u64 = 0xfee0_0000;
const TIMER_LINE: usize = 0; // of the five local ones
const PC_ID: [u32; 3] = [u32::from_le_bytes(*b"Micr"), u32::from_le_bytes(*b"osof"), u32::from_le_bytes(*b"t Hv")];

/// This computer is not one, but QEMU's emulation of one.
pub(super) fn emulated() -> bool {
    static KNOWN: Var<Option<bool>> = Var::new(None);
    KNOWN.get().unwrap_or_else(|| {
        let yes = cpuid(1, 0)[2] >> 31 != 0 && cpuid(0x4000_0000, 0)[1] == u32::from_le_bytes(*b"TCGT");
        KNOWN.set(Some(yes));
        yes
    })
}

/// Of the whole machine.
#[derive(Default)]
pub struct Whole {
    system: Var<u64>, // what it says it is
    calls: Var<u64>,  // where it calls us
    time: Var<u64>,   // where it reads the time
    crash: Var<[u64; 5]>,
    told: Var<bool>, // that it gave up
}
/// Of one processor.
pub struct Side {
    base: Var<u64>,
    held: Var<[u64; 4]>, // wanted by a line, not by an edge
    auto: Var<[u64; 4]>, // these end by themselves
    tell: Var<Option<Tell>>,
    local: [Var<u32>; 5], // timer, heat, counters, two pins; the one for errors is `error`
    error: Var<u32>,
    spurious: Var<u32>,
    logical: Var<u32>,
    format: Var<u32>,
    command: Var<u64>,
    first: Var<(u32, u64)>, // what the timer began with, and when
    debug: Var<Option<[u64; 4]>>, // its debug registers, once it has used one
    step: Var<bool>, // one instruction without an offer, see `offer`
    kept: Mutex<Vec<(u32, u64)>>, // registers that only have to be remembered
    // Microsoft's interface.
    control: Var<u64>,
    messages: Var<u64>,
    events: Var<u64>,
    assist: Var<u64>,
    free: Var<Option<usize>>, // the interrupt whose end it need not tell, see `unasked`
    sources: [Var<u64>; 16],
    fresh: Var<bool>, // a message to leave, or a place for one
    clocks: [Clock; 4],
    calm: Var<u32>, // so many beats in a row found it asleep, and nothing else woke it
    beat: Var<u64>, // when the last one was
}
/// Something the program has to know.
#[derive(Clone, Copy)]
enum Tell {
    Done(usize),
    Restart,
    GaveUp,
}
#[derive(Default)]
struct Clock {
    set: Var<u64>,
    count: Var<u64>,
    next: Var<u64>, // when it rings, in units of 100 ns
    due: Var<Option<TimerId>>,
    said: Var<bool>, // it rang, and there is a message to leave
}
struct Bell(Weak<Vcpu>, usize);
impl Alarm for Bell {
    fn ring(self: Arc<Self>) {
        if let Some(v) = self.0.upgrade() {
            v.clock_rings(self.1);
        }
    }
}

/// A clock that rings again and again is a beat. A processor that sleeps, and that only its
/// beat wakes, gets 64 of them in a second, as in any PC. Windows asks for 575, and leaves
/// it at that while it has nothing to do. It looks at the time itself, so it misses nothing.
/// Whatever else happens brings the full pace back. Windows' newer kernels ask for each
/// beat by itself, 500 times a second: that is a beat all the same.
const CALM: u32 = 8;
const SLOW: u64 = 15_625_000;

const ON: u64 = 1; // bits of a clock
const EVERY: u64 = 2;
const AUTO: u64 = 8;
const DIRECT: u64 = 1 << 12;

/// Units of 100 ns since the start of this computer, by the formula that the
/// machine uses too: (cycles * scale >> 64).
fn scale() -> u64 {
    ((10_000_000u128 << 64) / machine::TSC_HZ.get().max(1) as u128) as u64
}
fn units() -> u64 {
    ((cycles() as u128 * scale() as u128) >> 64) as u64
}

impl Side {
    pub(super) fn new() -> Side {
        let s = Side {
            base: Var::new(0),
            held: Var::new([0; 4]),
            auto: Var::new([0; 4]),
            tell: Var::new(None),
            local: [const { Var::new(0) }; 5],
            error: Var::new(0),
            spurious: Var::new(0),
            logical: Var::new(0),
            format: Var::new(0),
            command: Var::new(0),
            first: Var::new((0, 0)),
            debug: Var::new(None),
            step: Var::new(false),
            kept: Mutex::new(Vec::new()),
            control: Var::new(0),
            messages: Var::new(0),
            events: Var::new(0),
            assist: Var::new(0),
            free: Var::new(None),
            sources: [const { Var::new(0) }; 16],
            fresh: Var::new(false),
            clocks: Default::default(),
            calm: Var::new(0),
            beat: Var::new(0),
        };
        s.clean(true);
        s
    }
    /// As after the start signal; `all`: as after switching on.
    fn clean(&self, all: bool) {
        self.held.set([0; 4]);
        self.tell.set(None);
        self.local.iter().for_each(|l| l.set(1 << 16));
        self.error.set(1 << 16);
        self.spurious.set(0xff);
        self.logical.set(0);
        self.format.set(u32::MAX);
        self.command.set(0);
        self.first.set((0, 0));
        self.step.set(false);
        self.free.set(None);
        if all {
            self.base.set(APIC | 1 << 11);
            self.auto.set([0; 4]);
            self.debug.set(None);
            self.kept.lock().clear();
            for v in [&self.control, &self.messages, &self.events, &self.assist] {
                v.set(0);
            }
            self.control.set(1); // Windows takes it for granted
            self.sources.iter().for_each(|s| s.set(1 << 16));
            for c in &self.clocks {
                c.stop();
                c.set.set(0);
                c.count.set(0);
                c.said.set(false);
            }
            self.fresh.set(false);
        }
    }
    fn wide(&self) -> bool {
        self.base.get() >> 10 & 3 == 3
    }
    fn listens(&self) -> bool {
        self.spurious.get() >> 8 & 1 != 0 && self.base.get() >> 11 & 1 != 0
    }
}
impl Clock {
    fn stop(&self) {
        if let Some(t) = self.due.replace(None) {
            time::remove(t);
        }
    }
}

// ---- the interrupt controller ----
impl Machine {
    /// An interrupt on its way, as an APIC or a device sends it.
    fn send(&self, to: u32, logical: bool, all: u32, what: u32, from: Option<&Vcpu>) {
        let number = what as usize & 0xff;
        let (kind, held) = (what >> 8 & 7, what >> 15 & 1 != 0);
        let wide = from.is_some_and(|f| f.side().wide());
        let meant = self.cpus.iter().filter(|v| {
            let me = from.is_some_and(|f| f.id == v.id);
            match all {
                1 => me,
                2 => true,
                3 => !me,
                _ => v.is(to, logical, wide),
            }
        });
        // "Whoever has the least to do."
        let mut some: Vec<&Arc<Vcpu>> = meant.collect();
        if kind == 1 {
            some.sort_by_key(|v| (!v.side().listens(), v.least.get() >> 4, v.life.get() == Life::Off));
            some.truncate(1);
        }
        for v in some {
            match kind {
                0 | 1 if v.side().listens() => v.take(number, held),
                4 => {
                    v.nmi.set(true);
                    v.look();
                }
                5 if what >> 14 & 1 != 0 => v.wish(Wish::Off),
                6 if v.life.get() == Life::Off || v.wish.get().is_some() => v.wish(Wish::Start(number as u64)),
                _ => {}
            }
        }
    }
    /// What a device sends: a write to the place of the controllers.
    pub(super) fn message(&self, address: u64, data: u64) {
        if address >> 20 == 0xfee {
            self.send((address >> 12 & 0xff) as u32, address >> 2 & 1 != 0, 0, data as u32 & 0xc7ff | 1 << 14, None);
        }
    }
    /// The controller's registers in memory: the program passes on what an
    /// instruction wants there.
    pub(super) fn apic(&self, cpu: usize, at: usize, write: Option<u32>) -> Res<u32> {
        let v = self.cpus.get(cpu).ok_or(EINVAL)?;
        match write {
            Some(x) => self.apic_write(v, at >> 4 & 0xff, x as u64),
            None => return Ok(v.apic_read(at >> 4 & 0xff) as u32),
        }
        Ok(0)
    }
    fn apic_write(&self, v: &Arc<Vcpu>, n: usize, x: u64) {
        let s = v.side();
        let line = |x: u64| x as u32 & 0x1_f7ff;
        match n {
            0x08 => v.priority(x as u32),
            0x0b => v.served_one(),
            0x0d if !s.wide() => s.logical.set(x as u32 & 0xff00_0000),
            0x0e if !s.wide() => s.format.set(x as u32 | 0x0fff_ffff),
            0x0f => s.spurious.set(x as u32 & 0x1ff),
            0x30 => {
                if !s.wide() {
                    let c = s.command.get() & !0xffff_ffff | x & 0xffff_ffff;
                    s.command.set(c & !(1 << 12));
                    return self.command(v, c);
                }
                s.command.set(x);
                self.command(v, x);
            }
            0x31 if !s.wide() => s.command.set(s.command.get() & 0xffff_ffff | (x & 0xff00_0000) << 32),
            0x32 => {
                s.local[TIMER_LINE].set(x as u32 & 0x3_00ff);
                v.clock.set((x as u32 & 0x3_00ff, v.clock.get().1));
            }
            0x33 => s.local[1].set(line(x)),
            0x34 => s.local[2].set(line(x)),
            0x35 => s.local[3].set(line(x)),
            0x36 => s.local[4].set(line(x)),
            0x37 => s.error.set(line(x)),
            0x38 => v.start_timer(x as u32),
            0x3e => {
                v.clock.set((v.clock.get().0, x as u32 & 0xb));
                if v.due.get().is_some() {
                    v.start_timer(s.first.get().0); // at its new pace
                }
            }
            0x3f if s.wide() => v.take(x as usize & 0xff, false),
            _ => {}
        }
    }
    fn command(&self, v: &Vcpu, c: u64) {
        let to = if v.side().wide() { (c >> 32) as u32 } else { (c >> 56) as u32 };
        self.send(to, c >> 11 & 1 != 0, c as u32 >> 18 & 3, c as u32 & 0xffff, Some(v));
    }
}
impl Vcpu {
    pub(super) fn side(&self) -> &Side {
        self.pc.as_ref().expect("only of a PC")
    }
    /// Does this address mean this processor?
    fn is(&self, to: u32, logical: bool, wide: bool) -> bool {
        let s = self.side();
        if !logical {
            return to == self.id as u32 || to == if wide { u32::MAX } else { 0xff };
        }
        if s.wide() {
            let l = self.logical();
            // From a device there are only 8 bits, for the first cluster.
            return to >> 16 == l >> 16 && to & l & 0xffff != 0;
        }
        let mine = s.logical.get() >> 24;
        match s.format.get() >> 28 {
            0xf => to & mine & 0xff != 0,
            _ => to >> 4 & 15 == mine >> 4 && to & mine & 15 != 0,
        }
    }
    fn logical(&self) -> u32 {
        (self.id as u32 >> 4) << 16 | 1 << (self.id & 15)
    }
    fn take(&self, n: usize, held: bool) {
        self.side().calm.set(0);
        self.takes(n, held);
    }
    fn takes(&self, n: usize, held: bool) {
        if n >= 16 {
            let s = self.side();
            s.held.set(if held { with(s.held.get(), n) } else { without(s.held.get(), n) });
            self.interrupt(n);
        }
    }
    fn priority(&self, x: u32) {
        self.least.set(x & 0xff);
    }
    /// The end of the interrupt that is being served.
    fn served_one(&self) {
        if let Some(n) = highest(&self.served.get()) {
            self.served.set(without(self.served.get(), n));
            let s = self.side();
            if s.held.get()[n / 64] >> (n % 64) & 1 != 0 {
                s.tell.set(Some(Tell::Done(n)));
            }
        }
    }
    fn apic_read(&self, n: usize) -> u64 {
        let s = self.side();
        let part = |l: [u64; 4], n: usize| l[n / 2] >> (n % 2 * 32) & 0xffff_ffff;
        match n {
            0x02 => (self.id as u64) << if s.wide() { 0 } else { 24 },
            0x03 => 0x0005_0014,
            0x08 => self.least.get() as u64,
            0x0a => {
                let served = highest(&self.served.get()).map_or(0, |n| n as u32 & 0xf0);
                if self.least.get() & 0xf0 >= served { self.least.get() as u64 } else { served as u64 }
            }
            0x0d if s.wide() => self.logical() as u64,
            0x0d => s.logical.get() as u64,
            0x0e => s.format.get() as u64,
            0x0f => s.spurious.get() as u64,
            0x10..=0x17 => part(self.served.get(), n - 0x10),
            0x18..=0x1f => part(s.held.get(), n - 0x18),
            0x20..=0x27 => part(self.wanted.get(), n - 0x20),
            0x30 if s.wide() => s.command.get(),
            0x30 => s.command.get() & 0xffff_ffff,
            0x31 => s.command.get() >> 32,
            0x32 => s.local[TIMER_LINE].get() as u64,
            0x33..=0x36 => s.local[n - 0x32].get() as u64,
            0x37 => s.error.get() as u64,
            0x38 => s.first.get().0 as u64,
            0x39 => {
                let (first, at) = s.first.get();
                if first == 0 {
                    return 0;
                }
                let gone = time::now().saturating_sub(at) >> self.divider();
                match self.clock.get().0 >> 17 & 3 {
                    1 => first as u64 - gone % first as u64,
                    _ => (first as u64).saturating_sub(gone),
                }
            }
            0x3e => self.clock.get().1 as u64,
            _ => 0,
        }
    }
    /// The timer counts nanoseconds, divided by a power of two.
    fn divider(&self) -> u32 {
        let by = self.clock.get().1;
        ((by & 3 | by >> 1 & 4) + 1) & 7
    }
    fn start_timer(self: &Arc<Self>, x: u32) {
        self.no_clock();
        self.side().first.set((x, time::now()));
        if x != 0 {
            self.due.set(Some(time::add(time::now() + ((x as u64) << self.divider()), What::Ring(self.clone()))));
        }
    }
    /// The timer rang: again, if it is one that repeats.
    pub(super) fn timer_again(self: &Arc<Self>) {
        let (first, at) = self.side().first.get();
        if self.clock.get().0 >> 17 & 3 == 1 && first != 0 {
            let every = (first as u64) << self.divider();
            let (_, next, when) = time::again(at + every, every);
            self.side().first.set((first, next - every));
            self.due.set(Some(time::add(when.max(time::now() + rest()), What::Ring(self.clone()))));
        }
    }

    // ---- in and out ----
    /// All as after switching on.
    pub(super) fn power_on(&self) {
        self.begin(0);
        let b = &self.block;
        b.segment(at::CS, 0xf000, 0x9b, 0xffff, 0xffff_0000);
        b.set(at::RIP, 0xfff0u64);
        b.set(at::PAT, 0x0007_0406_0007_0406u64);
        b.set(at::INTERCEPT_DR, u32::MAX);
        self.regs.get()[2] = cpuid(1, 0)[0] as u64;
        self.xcr0.set(1);
        self.side().clean(true);
        unsafe { core::ptr::write_bytes(self.fpu.ptr(), 0, PAGE) };
        fpu_init(self.fpu.ptr());
        self.least.set(0);
        self.clock.set((1 << 16, 0));
    }
    pub(super) fn after_start(&self) {
        self.side().clean(false);
        self.regs.get()[2] = cpuid(1, 0)[0] as u64;
        self.least.set(0);
        self.clock.set((1 << 16, 0));
    }
    /// The most urgent interrupt that is not held up by one being served. Whether
    /// the machine wants it now is up to its "task priority", which it changes
    /// without telling us: the processor compares.
    pub(super) fn urgent(&self) -> Option<usize> {
        if self.steps() {
            return None;
        }
        let n = highest(&self.wanted.get())?;
        (n >> 4 > highest(&self.served.get()).map_or(0, |s| s >> 4)).then_some(n)
    }
    /// Where the machine looks whether it has to tell the end of an interrupt. It
    /// resets the word when the interrupt ends, and comes out only if it was zero.
    fn word(&self) -> Option<usize> {
        let a = self.side().assist.get();
        let p = a as usize & !(PAGE - 1);
        (a & 1 != 0 && p < SIZE).then_some(SLOT + p)
    }
    /// The end of an interrupt need not be told as long as nobody waits for it: when
    /// it is the only one, and no line holds it. Decided anew each time before the
    /// machine runs, with `n` as the interrupt it is offered.
    pub(super) fn unasked(&self, n: Option<usize>) {
        let s = self.side();
        let (served, wanted) = (highest(&self.served.get()), self.wanted.get());
        let only = match n {
            Some(n) => served.is_none() && without(wanted, n) == [0; 4] && !self.ends_itself(n) && s.held.get()[n / 64] >> (n % 64) & 1 == 0,
            None => s.free.get().is_some() && s.free.get() == served && wanted == [0; 4],
        };
        let new = if only { n.or(served) } else { None };
        let same = new.is_some() == s.free.get().is_some();
        if !same && !self.word().is_some_and(|w| user::put(w, new.is_some() as u32).is_ok()) {
            return s.free.set(None);
        }
        s.free.set(new);
    }
    /// It is out again: did one end without a word?
    pub(super) fn ended(&self) {
        let s = self.side();
        let Some(n) = s.free.get() else { return };
        if self.word().and_then(|w| user::get::<u32>(w).ok()) == Some(0) {
            s.free.set(None);
            self.served.set(without(self.served.get(), n));
        }
    }
    pub(super) fn offer(&self, n: Option<usize>) -> u64 {
        const OURS: u64 = 1 << 24;
        // Two mistakes in QEMU's emulation, which matter nowhere else. It lets an
        // interrupt through that is as urgent as the priority, not only those above:
        // so one less is right there. And it ends itself when the machine changes its
        // priority while one is offered: then the offer is withdrawn for that one
        // instruction (`WRITE_CR8`).
        if emulated() {
            self.block.set(at::INTERCEPT_CR, (n.is_some() as u32) << 24);
        }
        OURS | self.least.get() as u64 >> 4 | n.map_or(0, |n| (n as u64) << 32 | ((n as u64 >> 4) - emulated() as u64) << 16 | OFFER)
    }
    pub(super) fn note_priority(&self) {
        let t = self.block.get::<u64>(at::VIRTUAL_INTERRUPT) as u32 & 0xf;
        if t != self.least.get() >> 4 {
            self.least.set(t << 4);
        }
    }
    /// In the middle of that one instruction.
    pub(super) fn steps(&self) -> bool {
        self.pc.as_ref().is_some_and(|s| s.step.get())
    }
    pub(super) fn ends_itself(&self, n: usize) -> bool {
        self.pc.as_ref().is_some_and(|s| s.auto.get()[n / 64] >> (n % 64) & 1 != 0)
    }
    /// The machine's debug registers, if it uses any: ours are never in use.
    pub(super) fn swap_debug(&self, out: bool) {
        let Some(mut d) = self.pc.as_ref().and_then(|s| s.debug.get()) else { return };
        unsafe {
            if out {
                asm!("mov {}, dr0", "mov {}, dr1", "mov {}, dr2", "mov {}, dr3", out(reg) d[0], out(reg) d[1], out(reg) d[2], out(reg) d[3], options(nostack));
                self.side().debug.set(Some(d));
            } else {
                asm!("mov dr0, {}", "mov dr1, {}", "mov dr2, {}", "mov dr3, {}", in(reg) d[0], in(reg) d[1], in(reg) d[2], in(reg) d[3], options(nostack));
            }
        }
    }

    // ---- registers for the program ----
    pub(super) fn show(&self, r: &mut [u64; WORDS]) {
        let (b, regs) = (&self.block, self.regs.get());
        for (i, p) in PLACE.iter().enumerate() {
            r[REGS + i] = if *p < 14 { regs[*p] } else { b.get(if i == 0 { at::RAX } else { at::RSP }) };
        }
        r[CHANGED] = 0;
        for (i, w) in [at::RIP, at::RFLAGS, at::CR0, at::CR3, at::CR4, at::EFER].into_iter().enumerate() {
            r[REGS + 16 + i] = b.get(w);
        }
        for (i, s) in [at::ES, at::CS, at::SS, at::DS, at::FS, at::GS].into_iter().enumerate() {
            r[REGS + 22 + i] = b.get(s + 8);
        }
        r[REGS + 28] = b.get::<u16>(at::CS + 2) as u64;
        r[REGS + 29] = b.get::<u8>(at::CPL) as u64;
    }
    /// The same and more, for whoever looks for a mistake (`pckeeper.go`, `state`). It
    /// comes out for that; whether it is in again at once does not matter.
    pub(super) fn all(&self) -> [[u64; WORDS]; 3] {
        self.look();
        let (s, mut r, mut x) = (self.side(), [0; WORDS], [0; WORDS]);
        self.show(&mut r);
        let b = &self.block;
        let many = [self.life.get() as u64, self.on.get().map_or(0, |c| c as u64 + 1), self.count.get()[0], b.get(at::EXIT), b.get(at::VIRTUAL_INTERRUPT), b.get(at::EVENT), b.get(at::SHADOW), self.least.get() as u64,
            units(), time::now(), self.clock.get().0 as u64, s.first.get().0 as u64, s.first.get().1, s.control.get(), s.messages.get(), s.assist.get()];
        x[..16].copy_from_slice(&many);
        x[16..20].copy_from_slice(&self.wanted.get());
        x[20..24].copy_from_slice(&self.served.get());
        for (i, c) in s.clocks.iter().enumerate() {
            x[24 + 4 * i..28 + 4 * i].copy_from_slice(&[c.set.get(), c.count.get(), c.next.get(), c.said.get() as u64]);
        }
        let mut n = *self.count.get();
        n[30..].copy_from_slice(&[TRIP[0].get(), TRIP[1].get(), rest(), machine::TSC_HZ.get(), ABLE.get().map_or(0, |a| a.0 as u64), 0, 0, 0, 0, 0]);
        [r, x, n]
    }
    /// Counts why it came out: all, cycles inside, devices, then `KINDS`.
    pub(super) fn counted(&self, why: u64, info: u64) {
        let c = self.count.get();
        c[0] += 1;
        c[3 + KINDS.iter().position(|k| *k == why).unwrap_or(KINDS.len())] += 1;
        if why == exit::MSR {
            // The registers of Microsoft's interface: end, command, priority, clocks; others.
            let m = self.regs.get()[1] as u32;
            c[20 + [0x4000_0070, 0x4000_0071, 0x4000_0072, 0x4000_0020].iter().position(|k| *k == m).unwrap_or(if m >> 3 == 0x800_0016 { 4 } else { 5 + (info != 0) as usize })] += 1;
        }
    }
    pub(super) fn change(&self, r: &[u64; WORDS]) {
        if r[CHANGED] == 0 {
            return;
        }
        let (b, regs) = (&self.block, self.regs.get());
        for (i, p) in PLACE.iter().enumerate() {
            if *p < 14 {
                regs[*p] = r[REGS + i];
            } else {
                b.set(if i == 0 { at::RAX } else { at::RSP }, r[REGS + i]);
            }
        }
        const FLAGS: u64 = 0x24_0dd5; // those that a program may change, and ID
        b.set(at::RFLAGS, b.get::<u64>(at::RFLAGS) & !FLAGS | r[REGS + 17] & FLAGS);
        self.jump(r[REGS + 16]);
    }

    // ---- Microsoft's interface: clocks and messages ----
    pub(super) fn no_clocks(&self) {
        self.side().clocks.iter().for_each(|c| c.stop());
    }
    fn clock_set(self: &Arc<Self>, i: usize, set: u64) {
        let c = &self.side().clocks[i];
        c.stop();
        c.said.set(false);
        let mut set = set & 0xf_1fff;
        if set & DIRECT == 0 && set >> 16 & 15 == 0 || c.count.get() == 0 {
            set &= !ON;
        }
        c.set.set(set);
        if set & ON != 0 {
            let n = c.count.get();
            c.next.set(if set & EVERY != 0 { units().saturating_add(n) } else { n });
            self.clock_wait(i, 0);
        }
    }
    /// `least`: how long it rests at least, in nanoseconds.
    fn clock_wait(self: &Arc<Self>, i: usize, least: u64) {
        let c = &self.side().clocks[i];
        let left = c.next.get().saturating_sub(units()).min(1 << 50);
        c.due.set(Some(time::add(time::now() + (left * 100).max(least), What::Ring(Arc::new(Bell(Arc::downgrade(self), i))))));
    }
    fn clock_rings(self: &Arc<Self>, i: usize) {
        let c = &self.side().clocks[i];
        c.due.set(None);
        if c.set.get() & ON == 0 {
            return;
        }
        // Never too early: the two ways to tell the time differ by a hair.
        if units() < c.next.get() {
            return self.clock_wait(i, 0);
        }
        let Side { calm, beat, .. } = self.side();
        let (sleeps, now) = (self.life.get() == Life::Halted, time::now());
        if sleeps && calm.get() > CALM && c.set.get() & EVERY == 0 && now < beat.get() + SLOW {
            return self.clock_wait(i, beat.get() + SLOW - now);
        }
        beat.set(now);
        calm.set(if sleeps { calm.get().saturating_add(1) } else { 0 });
        if c.set.get() & DIRECT != 0 {
            self.takes(c.set.get() as usize >> 4 & 0xff, false);
        } else {
            c.said.set(true);
            self.side().fresh.set(true);
            self.look();
        }
        if c.set.get() & EVERY != 0 {
            let every = c.count.get().max(500);
            c.next.set(c.next.get().saturating_add(every).max(units().saturating_sub(every)));
            self.clock_wait(i, if calm.get() > CALM { SLOW } else { rest() });
        } else {
            c.set.set(c.set.get() & !ON);
        }
    }
    /// Leaves messages where the machine wants them. In the thread that runs it.
    pub(super) fn leave_messages(&self) {
        const RANG: u32 = 0x8000_0010;
        let s = self.side();
        if !s.fresh.replace(false) {
            return;
        }
        if s.control.get() & 1 == 0 || s.messages.get() & 1 == 0 {
            return;
        }
        for (i, c) in s.clocks.iter().enumerate().filter(|(_, c)| c.said.get()) {
            let source = c.set.get() as usize >> 16 & 15;
            let place = SLOT + (s.messages.get() as usize & !(PAGE - 1) & (SIZE - 1)) + 256 * source;
            if user::get::<u32>(place).is_ok_and(|t| t != 0) {
                // There is one already. It has to tell when it has read that.
                let _ = user::get::<u32>(place + 4).and_then(|f| user::put(place + 4, f | 1 << 8));
                continue;
            }
            c.said.set(false);
            let body = [0u64, i as u64, c.next.get(), units()];
            if user::put(place + 4, 24u32).is_ok() && user::put(place + 8, body).is_ok() && user::put(place, RANG).is_ok() {
                let to = s.sources[source].get();
                if to >> 16 & 1 == 0 {
                    self.takes(to as usize & 0xff, false);
                }
            }
        }
    }
    pub(super) fn has_messages(&self) -> bool {
        self.pc.as_ref().is_some_and(|s| s.fresh.get())
    }
}

// ---- why it came out ----
impl Machine {
    /// Something the program has to know before this processor goes on.
    pub(super) fn news(&self, v: &Vcpu) -> Option<[u64; 5]> {
        v.side().tell.replace(None).map(|t| match t {
            Tell::Done(n) => [DONE, n as u64, 0, 0, 0],
            Tell::Restart => [RESET, 0, 0, 0, 0],
            Tell::GaveUp => {
                let c = self.whole().crash.get();
                [CRASH, c[0], c[1], c[2], c[3]]
            }
        })
    }
    /// What is different from a bucket. None: nothing, `leave` knows what to do.
    pub(super) fn pc_leave(&self, v: &Arc<Vcpu>, why: u64, info: u64, more: u64) -> Option<Option<[u64; 5]>> {
        let b = &v.block;
        const STEP: u64 = 1 << 8; // the flag: an exception after every instruction
        let flags = b.get::<u64>(at::RFLAGS);
        match why {
            exit::WRITE_CR8 => {
                v.side().step.set(true);
                b.set(at::RFLAGS, flags | STEP);
            }
            exit::DEBUG if v.side().step.replace(false) => {
                b.set(at::RFLAGS, flags & !STEP);
                b.set(at::DR6, b.get::<u64>(at::DR6) & !(1 << 14));
            }
            // The first use of a debug register. From now on it has its own.
            0x20..=0x3f => {
                v.side().debug.set(Some([0; 4]));
                b.set(at::INTERCEPT_DR, 0u32);
            }
            exit::IO => return Some(Some([PORT, info >> 16 & 0xffff, info & 0xffff, more, b.get(at::RAX)])),
            exit::CALL => {
                // The page for calls has this instruction. Whoever calls without it
                // gets what a processor without such an instruction gives.
                if b.get::<u8>(at::CPL) != 0 || self.whole().calls.get() & 1 == 0 {
                    v.raise(UD, None);
                    return Some(None);
                }
                let answer = match v.regs.get()[1] & 0xffff {
                    8 => {
                        sched::yield_now(true); // "I have been waiting for a lock for long"
                        0
                    }
                    _ => 2, // no such call
                };
                b.set(at::RAX, answer as u64);
                v.skip(3);
            }
            _ => return None,
        }
        Some(None)
    }
    /// The best is a piece of 2 MB with a single entry: the processor finds its way there
    /// faster, and remembers more. Only where nothing is yet.
    pub(super) fn large(&self, v: &Vcpu, address: usize, want: u8) -> bool {
        let (Some(s), Some(t)) = (sched::current().space(), self.tables.large(address)) else { return false };
        if pte::is_large(*t) {
            return want == space::R || if want == space::W { pte::writable(*t) } else { *t & pte::NX == 0 }; // another processor was here first
        }
        if *t != 0 {
            return false;
        }
        let e = s.inner.lock().large(SLOT + address);
        e.is_some_and(|e| {
            *t = e;
            v.count.get()[29] += 1;
            true
        })
    }
    /// Such a system takes all of its memory sooner or later, to wipe it. So it gets a
    /// larger piece at once where it writes to a new place, and does not come out for
    /// each page. Returns the size of the piece.
    pub(super) fn more(&self, address: usize, want: u8) -> usize {
        const PIECE: usize = 64 * PAGE;
        let from = SLOT + (address & !(PIECE - 1));
        if want == space::W {
            for va in (from..from + PIECE).step_by(PAGE) {
                if !frame::enough(frame::payer()) || space::serve(va, want).is_err() {
                    break;
                }
            }
        }
        PIECE
    }
    fn whole(&self) -> &Whole {
        self.pc.as_ref().expect("only of a PC")
    }
    pub(super) fn pc_cpuid(&self, v: &Vcpu, leaf: u32, sub: u32) -> Option<[u32; 4]> {
        let [a, b, c, d] = cpuid(leaf, sub);
        let (id, n) = (v.id as u32, self.cpus.len() as u32);
        let bits = u32::BITS - (n - 1).leading_zeros();
        Some(match leaf {
            0x4000_0000 => [0x4000_0006, PC_ID[0], PC_ID[1], PC_ID[2]],
            0x4000_0001 => [u32::from_le_bytes(*b"Hv#1"), 0, 0, 0],
            0x4000_0002 => [20348, 10 << 16, 0, 0],
            // The time (counter and page), messages, clocks, the APIC's registers,
            // calls, its number, a new start, how fast the clocks are. And: they are
            // known to it, reports of a crash, clocks without messages.
            0x4000_0003 => [0xafe, 0, 0, 1 << 8 | 1 << 10 | 1 << 19],
            // Use those registers; do not count on being called in time; no interrupts
            // that end by themselves. Ask for help after so many tries for a lock.
            0x4000_0004 => [1 << 3 | 1 << 5 | 1 << 9, 0xfff, 0, 0],
            0x4000_0005 => [MOST as u32, MOST as u32, 0, 0],
            0x4000_0006 => [1 << 3, 0, 0, 0],
            0x4000_0007..=0x4000_00ff => [0; 4],
            0 => [a.min(0xd), b, c, d],
            1 => {
                let xsave = (v.block.get::<u64>(at::CR4) >> 18 & 1) as u32;
                let gone = 1 << 3 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8 | 1 << 15 | 1 << 18 | 1 << 24 | 1 << 27;
                let many = (n > 1) as u32;
                [a, b & 0xff00 | n << 16 | id << 24, c & !gone | xsave << 27 | 1 << 21 | 1 << 31, d & !(1 << 21 | 1 << 22 | 1 << 28 | 1 << 29 | 1 << 31) | many << 28]
            }
            6 => [1 << 2, 0, 0, 0], // its timer always runs
            7 if sub == 0 => [a.min(1), b & 0xf1bf_07a9, c & 0x1800_5f46, d & 0x110],
            0xb => match sub {
                0 => [0, 1, 1 << 8, id],
                1 => [bits, n, 2 << 8 | 1, id],
                _ => [0, 0, sub & 0xff, id],
            },
            0x8000_0001 => [a, b, c & 0x1f1 | ((n > 1) as u32) << 1, d & !(1 << 25 | 1 << 27)],
            0x8000_0008 => [a & 0xffff, 0, n - 1 | bits << 12, 0],
            _ => return None,
        })
    }
    pub(super) fn pc_write(&self, v: &Arc<Vcpu>, m: u32, x: u64) -> Option<Option<()>> {
        let (s, w) = (v.side(), self.whole());
        const OK: Option<Option<()>> = Some(Some(()));
        match m {
            0x1b => {
                // On, and with registers instead of memory. It stays where it is.
                if x & !0xf_ffff_fd00 != 0 || x >> 10 & 3 == 1 {
                    return Some(None);
                }
                s.base.set(APIC | x & 0xc00);
            }
            0x800..=0x8ff if s.wide() => self.apic_write(v, m as usize & 0xff, x),
            0x800..=0x8ff => return Some(None),
            // Kinds of memory by address: the page tables below decide. And others that
            // only have to be remembered.
            0x200..=0x20f | 0x250 | 0x258 | 0x259 | 0x268..=0x26f | 0x2ff | 0x1d9 | 0xc000_0103 | 0xc001_0015 | 0x17a | 0x17b => v.keep(m, x),
            0x10 | 0x8b | 0x3b | 0x79 | 0xc001_0020 => {}
            0xc001_0000..=0xc001_ffff => {}
            0x4000_0000 => {
                w.system.set(x);
                if x == 0 {
                    w.calls.set(0);
                }
            }
            0x4000_0001 => {
                if w.system.get() != 0 && w.calls.get() & 2 == 0 {
                    if x & 1 != 0 {
                        // vmmcall, ret
                        user::write(v.page(x)?, &[0x0f, 0x01, 0xd9, 0xc3]).ok()?;
                    }
                    w.calls.set(x);
                }
            }
            0x4000_0003 => {
                if x & 1 != 0 {
                    s.tell.set(Some(Tell::Restart));
                }
            }
            0x4000_0020 | 0x4000_0002 | 0x4000_0022 | 0x4000_0023 | 0x4000_0081 => return Some(None),
            0x4000_0021 => {
                w.time.set(x);
                if x & 1 != 0 {
                    // Not valid while it is written: its number is zero.
                    let p = v.page(x)?;
                    user::put(p, 0u64).ok()?;
                    user::put(p + 8, [scale(), 0]).ok()?;
                    user::put(p, 1u32).ok()?;
                }
            }
            0x4000_0070 => v.served_one(),
            0x4000_0071 => {
                s.command.set(x);
                let (all, what) = (x as u32 >> 18 & 3, x as u32 & 0xffff);
                let to = if s.wide() { (x >> 32) as u32 } else { (x >> 56) as u32 };
                self.send(to, x >> 11 & 1 != 0, all, what, Some(v));
            }
            0x4000_0072 => v.priority(x as u32),
            0x4000_0073 => {
                v.empty(s.assist.replace(x), x, 4);
                s.free.set(None);
            }
            0x4000_0080 => s.control.set(x & 1),
            0x4000_0082 => v.empty(s.events.replace(x), x, PAGE),
            0x4000_0083 => v.empty(s.messages.replace(x), x, PAGE),
            0x4000_0084 => s.fresh.set(true), // it has read one: is there another?
            0x4000_0090..=0x4000_009f => {
                let n = x as usize & 0xff;
                if n < 16 && x >> 16 & 1 == 0 {
                    return Some(None);
                }
                s.sources[m as usize & 15].set(x);
                let mut auto = [0; 4];
                for o in s.sources.iter().map(|s| s.get()).filter(|o| o >> 16 & 1 == 0 && o >> 17 & 1 != 0) {
                    auto = with(auto, o as usize & 0xff);
                }
                s.auto.set(auto);
            }
            0x4000_00b0..=0x4000_00b7 => {
                let i = (m as usize & 7) / 2;
                let c = &s.clocks[i];
                if m & 1 == 0 {
                    v.clock_set(i, x);
                } else {
                    c.count.set(x);
                    let on = x != 0 && c.set.get() & (ON | AUTO) != 0;
                    v.clock_set(i, c.set.get() & !ON | on as u64);
                }
            }
            0x4000_0100..=0x4000_0104 => {
                let mut c = w.crash.get();
                c[m as usize & 7] = x;
                w.crash.set(c);
            }
            0x4000_0105 => {
                let c = w.crash.get();
                if !w.told.replace(true) {
                    println!("machine {}: its system gave up: {:#x} {:#x} {:#x} {:#x} {:#x}", self.space, c[0], c[1], c[2], c[3], c[4]);
                }
                s.tell.set(Some(Tell::GaveUp));
            }
            _ if m >> 16 == 0x4000 => {}
            _ => return None,
        }
        OK
    }
    pub(super) fn pc_read(&self, v: &Vcpu, m: u32) -> Option<Option<u64>> {
        let (s, w) = (v.side(), self.whole());
        Some(Some(match m {
            0x1b => s.base.get() | if v.id == 0 { 0x100 } else { 0 },
            0x800..=0x8ff if s.wide() => v.apic_read(m as usize & 0xff),
            0x800..=0x8ff => return Some(None),
            0xfe => 0x508, // eight ranges, the fixed ones, and "write combining"
            0x2ff => v.kept(m).unwrap_or(0xc06),
            0xc001_0015 => v.kept(m).unwrap_or(1 << 24), // the clock runs at its full speed
            0x200..=0x20f | 0x250 | 0x258 | 0x259 | 0x268..=0x26f | 0x1d9 | 0xc000_0103 | 0x17a | 0x17b => v.kept(m).unwrap_or(0),
            0x8b | 0x17 | 0x3b | 0x179 | 0xe7 | 0xe8 | 0x1db..=0x1de => 0,
            0xc001_0000..=0xc001_ffff => 0,
            0x4000_0000 => w.system.get(),
            0x4000_0001 => w.calls.get(),
            0x4000_0002 => v.id as u64,
            0x4000_0003 => 0,
            0x4000_0020 => units(),
            0x4000_0021 => w.time.get(),
            0x4000_0022 => machine::TSC_HZ.get(),
            0x4000_0023 => 1_000_000_000,
            0x4000_0071 => s.command.get(),
            0x4000_0072 => v.least.get() as u64,
            0x4000_0073 => s.assist.get(),
            0x4000_0080 => s.control.get(),
            0x4000_0081 => 1,
            0x4000_0082 => s.events.get(),
            0x4000_0083 => s.messages.get(),
            0x4000_0084 => 0,
            0x4000_0090..=0x4000_009f => s.sources[m as usize & 15].get(),
            0x4000_00b0..=0x4000_00b7 => {
                let c = &s.clocks[(m as usize & 7) / 2];
                if m & 1 == 0 { c.set.get() } else { c.count.get() }
            }
            0x4000_0100..=0x4000_0104 => w.crash.get()[m as usize & 7],
            0x4000_0105 => 1 << 63, // it may tell
            _ => return None,
        }))
    }
    /// A register that nobody here knows.
    pub(super) fn unknown(&self, m: u32, write: Option<u64>) {
        static SEEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut seen = SEEN.lock();
        if !seen.contains(&m) && seen.len() < 100 {
            seen.push(m);
            println!("machine {}: no register {:#x}{}", self.space, m, write.map_or(String::new(), |x| format!(" for {:#x}", x)));
        }
    }
    /// Switches it off and on again.
    pub(super) fn restart(&self, on: bool) {
        let w = self.whole();
        for x in [&w.system, &w.calls, &w.time] {
            x.set(0);
        }
        w.crash.set([0; 5]);
        w.told.set(false);
        for v in self.cpus.iter().rev() {
            v.wish(if on && v.id == 0 { Wish::PowerOn } else { Wish::PowerOff });
        }
    }
}
impl Vcpu {
    /// Where the program has a page that a register names.
    fn page(&self, x: u64) -> Option<usize> {
        let p = x as usize & !(PAGE - 1);
        (p < SIZE).then_some(SLOT + p)
    }
    /// A page that it names for us is empty at first, whatever was in that memory. It relies
    /// on that: after a restart the last message of the system before may still be there, and
    /// as long as nobody has read it, no other comes.
    fn empty(&self, old: u64, new: u64, n: usize) {
        if new & 1 != 0 && new != old {
            if let Some(p) = self.page(new) {
                let _ = user::write(p, &[0; PAGE][..n]);
            }
        }
    }
    fn keep(&self, m: u32, x: u64) {
        let mut k = self.side().kept.lock();
        match k.iter_mut().find(|k| k.0 == m) {
            Some(k) => k.1 = x,
            None => k.push((m, x)),
        }
    }
    fn kept(&self, m: u32) -> Option<u64> {
        self.side().kept.lock().iter().find(|k| k.0 == m).map(|k| k.1)
    }
}
