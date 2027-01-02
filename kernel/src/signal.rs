//! Signals: sending, blocking, delivery, and the timers that send them.
use crate::cell;
use crate::arch::{self, TrapFrame};
use crate::errno::*;
use crate::mm::user;
use crate::proc::{self, Process, Thread};
use crate::sched::{self, State};
use crate::time::{self, Alarm, TimerId, What};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::{Arc, Weak};

pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGQUIT: i32 = 3;
pub const SIGILL: i32 = 4;
pub const SIGTRAP: i32 = 5;
pub const SIGBUS: i32 = 7;
pub const SIGFPE: i32 = 8;
pub const SIGKILL: i32 = 9;
pub const SIGSEGV: i32 = 11;
pub const SIGPIPE: i32 = 13;
pub const SIGALRM: i32 = 14;
#[cfg(target_arch = "x86_64")]
pub const SIGTERM: i32 = 15;
pub const SIGXFSZ: i32 = 25;
pub const SIGVTALRM: i32 = 26;
pub const SIGPROF: i32 = 27;
pub const SIGCHLD: i32 = 17;
pub const SIGCONT: i32 = 18;
pub const SIGSTOP: i32 = 19;
pub const SIGTSTP: i32 = 20;
pub const SIGTTIN: i32 = 21;
pub const SIGTTOU: i32 = 22;
pub const SIGURG: i32 = 23;
pub const SIGWINCH: i32 = 28;

pub const fn bit(s: i32) -> u64 {
    // Programs can hand in any number; what is no signal has no bit.
    if s >= 1 && s <= 64 {
        1 << (s - 1)
    } else {
        0
    }
}
const UNBLOCKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP);
const STOPS: u64 = bit(SIGSTOP) | bit(SIGTSTP) | bit(SIGTTIN) | bit(SIGTTOU);
const IGNORED: u64 = bit(SIGCHLD) | bit(SIGCONT) | bit(SIGURG) | bit(SIGWINCH);
const FAULTS: u64 = bit(SIGSEGV) | bit(SIGBUS) | bit(SIGILL) | bit(SIGTRAP) | bit(SIGFPE);
const CORE: u64 = FAULTS | bit(SIGQUIT) | bit(6) | bit(24) | bit(25) | bit(31);

pub const SA_NOCLDSTOP: u64 = 1;
pub const SA_NOCLDWAIT: u64 = 2;
pub const SA_ONSTACK: u64 = 0x0800_0000;
pub const SA_RESTART: u64 = 0x1000_0000;
pub const SA_NODEFER: u64 = 0x4000_0000;
pub const SA_RESETHAND: u64 = 0x8000_0000;

#[derive(Clone, Copy, Default)]
pub struct Action {
    pub handler: usize, // 0 default, 1 ignore
    pub flags: u64,
    pub restorer: usize,
    pub mask: u64,
}
#[derive(Clone)]
pub struct Handlers([Action; 65]);
impl Handlers {
    pub fn new() -> Handlers {
        Handlers([Action::default(); 65])
    }
    pub fn get(&self, s: i32) -> Action {
        self.0[crate::arch::below(s as usize, 65)]
    }
    pub fn set(&mut self, s: i32, a: Action) {
        self.0[s as usize] = a;
    }
    /// For a new program: handlers are gone, ignored signals stay ignored.
    pub fn reset(&mut self, _exec: bool) {
        for a in self.0.iter_mut() {
            *a = Action { handler: if a.handler == 1 { 1 } else { 0 }, ..Action::default() };
        }
    }
    fn ignores(&self, s: i32) -> bool {
        let h = self.0[s as usize].handler;
        h == 1 || h == 0 && IGNORED & bit(s) != 0
    }
}

/// What a signal carries (siginfo).
#[derive(Clone, Copy, Default, Debug)]
pub struct Info {
    pub signo: i32,
    pub code: i32,
    pub pid: i32,
    pub uid: u32,
    pub cell: u16, // that pid and uid belong to
    pub value: u64,
    pub addr: usize,
    pub times: (u64, u64),
    pub timer: Option<(i32, i32)>, // id, overruns
}
impl Info {
    /// Sent by kill (code 0) or tgkill (code -6).
    pub fn kill(signo: i32, pid: i32, code: i32) -> Info {
        Info { signo, code, pid, uid: proc::cred().uid, cell: cell::here(), ..Default::default() }
    }
    pub fn kernel(signo: i32) -> Info {
        Info { signo, code: 0x80, ..Default::default() }
    }
    pub fn fault(signo: i32, code: i32, addr: usize) -> Info {
        Info { signo, code, addr, ..Default::default() }
    }
    pub fn bytes(&self) -> [u8; 128] {
        let mut b = [0u8; 128];
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(0, &self.signo.to_le_bytes());
        put(8, &self.code.to_le_bytes());
        if FAULTS & bit(self.signo) != 0 && self.code > 0 && self.code != 0x80 {
            put(16, &self.addr.to_le_bytes());
        } else if let Some((id, over)) = self.timer {
            put(16, &id.to_le_bytes());
            put(20, &over.to_le_bytes());
            put(24, &self.value.to_le_bytes());
        } else {
            let known = self.pid == 0 || cell::here() == 0 || self.cell == cell::here();
            put(16, &if known { cell::seen(self.pid) } else { 0 }.to_le_bytes());
            put(20, &if self.pid == 0 { self.uid } else { cell::uid(self.uid) }.to_le_bytes());
            put(24, &self.value.to_le_bytes());
            put(32, &self.times.0.to_le_bytes());
            put(40, &self.times.1.to_le_bytes());
        }
        b
    }
}
pub struct Pending {
    pub set: u64,
    list: VecDeque<Info>,
}
impl Pending {
    pub fn new() -> Pending {
        Pending { set: 0, list: VecDeque::new() }
    }
    fn push(&mut self, i: Info) {
        // Ordinary signals wait at most once, real-time signals queue up.
        if self.set & bit(i.signo) != 0 && (i.signo < 32 || self.list.len() > 4096) {
            return;
        }
        self.set |= bit(i.signo);
        self.list.push_back(i);
    }
    pub fn take(&mut self, allowed: u64) -> Option<Info> {
        let ready = self.set & allowed;
        if ready == 0 {
            return None;
        }
        let first = if ready & FAULTS != 0 { ready & FAULTS } else { ready };
        let s = first.trailing_zeros() as i32 + 1;
        let at = self.list.iter().position(|i| i.signo == s)?;
        let i = self.list.remove(at).unwrap();
        if !self.list.iter().any(|i| i.signo == s) {
            self.set &= !bit(s);
        }
        Some(i)
    }
    fn drop_set(&mut self, set: u64) {
        self.set &= !set;
        self.list.retain(|i| bit(i.signo) & set == 0);
    }
}
#[derive(Clone, Copy, Default)]
pub struct Alt {
    pub sp: usize,
    pub flags: i32,
    pub size: usize,
}
/// A thread's own signal state.
pub struct Own {
    pub mask: u64,
    pub pending: Pending,
    pub alt: Alt,
    pub saved: Option<u64>, // mask to put back after sigsuspend and the like
    pub wanted: u64,        // signals sigtimedwait is waiting for
}
impl Own {
    pub fn new(mask: u64) -> Own {
        Own { mask, pending: Pending::new(), alt: Alt { sp: 0, flags: 2, size: 0 }, saved: None, wanted: 0 }
    }
}

/// Is there a signal this thread should act on?
pub fn waiting(t: &Thread) -> bool {
    let s = t.sig.lock();
    (s.pending.set | t.proc.pending.lock().set) & !s.mask != 0
}
pub fn pending_set(t: &Thread) -> u64 {
    t.sig.lock().pending.set | t.proc.pending.lock().set
}
pub fn take(t: &Thread, set: u64) -> Option<Info> {
    let own = t.sig.lock().pending.take(set);
    own.or_else(|| t.proc.pending.lock().take(set))
}
pub fn set_mask(t: &Thread, mask: u64) {
    t.sig.lock().mask = mask & !UNBLOCKABLE;
    t.attention.set(true);
}
/// For calls that wait with another mask: it is put back on the way out.
pub fn swap_mask(t: &Thread, mask: u64) {
    let mut s = t.sig.lock();
    s.saved = Some(s.mask);
    s.mask = mask & !UNBLOCKABLE;
    drop(s);
    t.attention.set(true);
}
pub fn restore_mask(t: &Thread) {
    let mut s = t.sig.lock();
    if let Some(m) = s.saved.take() {
        s.mask = m;
        t.attention.set(true);
    }
}

pub fn ignores_children(p: &Process) -> bool {
    let Some(l) = p.leader() else { return true };
    let h = l.hand.lock().clone();
    let a = h.lock().get(SIGCHLD);
    a.handler == 1 || a.flags & SA_NOCLDWAIT != 0
}
pub fn no_stop_news(p: &Process) -> bool {
    let Some(l) = p.leader() else { return true };
    let h = l.hand.lock().clone();
    let a = h.lock().get(SIGCHLD);
    a.flags & SA_NOCLDSTOP != 0
}

/// Things that happen when a stop or continue signal is sent, even if blocked.
fn prepare(p: &Arc<Process>, signo: i32) {
    if signo == SIGCONT || signo == SIGKILL {
        for t in p.threads.lock().iter() {
            t.sig.lock().pending.drop_set(STOPS);
        }
        p.pending.lock().drop_set(STOPS);
        if p.stopped.get().is_some() {
            p.stopped.set(None);
            p.stopping.set(false);
            let all: alloc::vec::Vec<_> = p.threads.lock().clone();
            for t in all {
                sched::poke(&t);
            }
            if signo == SIGCONT {
                proc::tell_stop(p, 0xffff);
            }
        }
    } else if STOPS & bit(signo) != 0 {
        for t in p.threads.lock().iter() {
            t.sig.lock().pending.drop_set(bit(SIGCONT));
        }
        p.pending.lock().drop_set(bit(SIGCONT));
    }
}
fn ignored(t: &Thread, signo: i32) -> bool {
    if t.proc.pid == 1 && UNBLOCKABLE & bit(signo) != 0 {
        return true;
    }
    let h = t.hand.lock().clone();
    let h = h.lock();
    let own = t.sig.lock();
    // Blocked signals stay, because the handler may change before they arrive.
    if (own.mask | own.wanted) & bit(signo) != 0 {
        return false;
    }
    h.ignores(signo) || t.proc.pid == 1 && h.get(signo).handler == 0
}
pub fn to_process(p: &Arc<Process>, i: Info) {
    if i.signo == 0 || p.status.get().is_some() {
        return;
    }
    prepare(p, i.signo);
    let Some(leader) = p.leader() else { return };
    if i.signo == SIGKILL && p.pid != 1 {
        proc::exit_group(p, SIGKILL);
        return;
    }
    if ignored(&leader, i.signo) {
        return;
    }
    p.pending.lock().push(i);
    p.sig_event.wake();
    // Wake a thread that takes it: the first one that does not block it.
    let all = p.threads.lock().clone();
    let b = bit(i.signo);
    let pick = all.iter().find(|t| t.sig.lock().wanted & b != 0).or_else(|| {
        let mut free = all.iter().filter(|t| t.sig.lock().mask & b == 0 && !t.dying.get());
        free.next()
    });
    if let Some(t) = pick {
        t.attention.set(true);
        sched::poke(t);
    }
}
pub fn to_thread(t: &Arc<Thread>, i: Info) {
    if i.signo == 0 || t.state.get() == State::Dead {
        return;
    }
    prepare(&t.proc, i.signo);
    if i.signo == SIGKILL && t.proc.pid != 1 {
        proc::exit_group(&t.proc, SIGKILL);
        return;
    }
    if ignored(t, i.signo) {
        return;
    }
    let wake = {
        let mut s = t.sig.lock();
        s.pending.push(i);
        (!s.mask | s.wanted) & bit(i.signo) != 0
    };
    t.proc.sig_event.wake();
    t.attention.set(true);
    if wake {
        sched::poke(t);
    }
}
/// `cell` is the only one it reaches, 0 for everywhere.
pub fn to_group(pgid: i32, i: Info, cell: u16) -> usize {
    let mut n = 0;
    for p in proc::every() {
        if p.pgid.get() == pgid && p.status.get().is_none() && (cell == 0 || p.cell_id() == cell) {
            proc::signal_member(&p, i);
            n += 1;
        }
    }
    n
}
/// A fault of the running thread. It cannot be blocked or ignored.
pub fn fault(i: Info) {
    let t = sched::current_arc();
    {
        let h = t.hand.lock().clone();
        let mut h = h.lock();
        let mut s = t.sig.lock();
        let b = bit(i.signo);
        if s.mask & b != 0 || h.get(i.signo).handler == 1 {
            h.set(i.signo, Action::default());
            s.mask &= !b;
        }
        s.pending.push(i);
    }
    t.attention.set(true);
}

/// Acts on one waiting signal. False if there was none.
pub fn deliver(f: &mut TrapFrame) -> bool {
    let t = sched::current();
    let mask = t.sig.lock().mask;
    let Some(i) = take(t, !mask) else { return false };
    let hand = t.hand.lock().clone();
    let a = hand.lock().get(i.signo);
    let b = bit(i.signo);
    if a.handler == 1 || a.handler == 0 && (IGNORED & b != 0 || t.proc.pid == 1) {
        return true;
    }
    if a.handler == 0 {
        if STOPS & b != 0 {
            // By a key, but nobody could bring it back.
            if i.signo != SIGSTOP && proc::on_its_own(&t.proc) {
                return true;
            }
            t.proc.stopped.set(Some(i.signo));
            // The parent hears of it when all of them stand still.
            t.proc.stopping.set(true);
            let all = t.proc.threads.lock().clone();
            for x in all {
                x.attention.set(true);
                sched::poke(&x);
            }
            return true;
        }
        if FAULTS & b != 0 && (crate::syscall::TRACE.get() > 0 || crate::option("faults").is_some()) {
            println!(
                "[{} {}] ends with signal {} code {} addr {:#x} pc {:#x} sp {:#x}",
                t.tid.get(),
                alloc::string::String::from_utf8_lossy(&t.name.get()),
                i.signo,
                i.code,
                i.addr,
                f.pc(),
                f.sp()
            );
        }
        proc::exit_group(&t.proc, i.signo | if CORE & b != 0 && false { 0x80 } else { 0 });
        return true;
    }
    if a.flags & SA_RESETHAND != 0 {
        hand.lock().set(i.signo, Action::default());
    }
    if let Some(r) = t.restart.replace(None) {
        if r == ERESTARTSURE || r == ERESTART && a.flags & SA_RESTART != 0 {
            f.restart_call();
        } else {
            f.set_ret(-(EINTR.0 as isize) as usize);
        }
    }
    rseq_moved(f);
    let (old, alt) = {
        let mut s = t.sig.lock();
        let old = s.saved.take().unwrap_or(s.mask);
        s.mask |= a.mask;
        if a.flags & SA_NODEFER == 0 {
            s.mask |= b;
        }
        s.mask &= !UNBLOCKABLE;
        (old, s.alt)
    };
    let on_alt = f.sp() > alt.sp && f.sp() - alt.sp <= alt.size;
    let sp = if a.flags & SA_ONSTACK != 0 && alt.size > 0 && !on_alt { alt.sp.wrapping_add(alt.size) } else { f.sp().wrapping_sub(arch::RED_ZONE) };
    let shown = Alt { flags: if on_alt { 1 } else { alt.flags }, ..alt };
    if arch::push_signal(f, t, &i, &a, old, sp, &shown).is_err() {
        // No room for the handler's stack frame: the process ends.
        proc::exit_group(&t.proc, SIGSEGV);
    }
    true
}
/// rt_sigreturn: back to where the signal interrupted.
pub fn finish(f: &mut TrapFrame) {
    let t = sched::current();
    match arch::pop_signal(f, t) {
        Ok(mask) => set_mask(t, mask),
        Err(_) => proc::exit_group(&t.proc, SIGSEGV),
    }
}

/// Restartable sequences: a thread that was interrupted inside one continues
/// at its abort address.
pub fn rseq_moved(f: &mut TrapFrame) {
    let t = sched::current();
    let r = t.rseq.get();
    if r == 0 {
        return;
    }
    let Ok(cs) = user::get::<u64>(r.wrapping_add(8)) else { return };
    if cs == 0 {
        return;
    }
    let Ok([_, start, len, abort]) = user::get::<[u64; 4]>(cs as usize) else { return };
    if (f.pc() as u64).wrapping_sub(start) < len {
        f.set_pc(abort as usize);
    }
    let _ = user::put(r.wrapping_add(8), 0u64);
}

/// Programs with such sequences keep the processor's number in memory.
pub fn rseq_tell(t: &Thread) {
    let (r, c) = (t.rseq.get(), crate::smp::me().id.get());
    if r != 0 && t.rseq_cpu.replace(c) != c {
        let _ = user::put(r, [c as u32, c as u32]);
        let _ = user::put(r.wrapping_add(20), [0u32, c as u32]); // node, number within the process
    }
}

// ---- timers that send signals: alarm, setitimer, timer_create ----

pub struct Timer {
    owner: Weak<Process>,
    id: i32, // -1 for the process's alarm clock
    pub clock: i32,
    signo: i32,
    value: u64,
    tid: i32, // 0: any thread
    pub state: crate::sync::Mutex<TimerState>,
}
#[derive(Default)]
pub struct TimerState {
    pub next: Option<TimerId>,
    pub due: u64,
    pub every: u64,
    pub overruns: i32,
}
pub struct Timers {
    pub alarm: Option<Arc<Timer>>,
    pub list: BTreeMap<i32, Arc<Timer>>,
    next: i32,
}
impl Timers {
    pub const fn new() -> Timers {
        Timers { alarm: None, list: BTreeMap::new(), next: 0 }
    }
}
impl Timer {
    pub fn new(p: &Arc<Process>, id: i32, clock: i32, signo: i32, value: u64, tid: i32) -> Arc<Timer> {
        Arc::new(Timer { owner: Arc::downgrade(p), id, clock, signo, value, tid, state: Default::default() })
    }
    /// Sets the timer; returns what was left and the old interval.
    pub fn set(self: &Arc<Self>, first: Option<u64>, every: u64) -> (u64, u64) {
        let old = self.left();
        let prev = self.state.lock().next.take();
        if let Some(p) = prev {
            time::remove(p);
        }
        let id = first.map(|at| time::add(at, What::Ring(self.clone())));
        let mut s = self.state.lock();
        s.next = id;
        s.due = first.unwrap_or(0);
        s.every = every;
        s.overruns = 0;
        old
    }
    pub fn left(&self) -> (u64, u64) {
        let s = self.state.lock();
        (s.next.map_or(0, |n| n.0.saturating_sub(time::now()).max(1)), s.every)
    }
}
impl Alarm for Timer {
    fn ring(self: Arc<Self>) {
        let Some(p) = self.owner.upgrade() else { return };
        let mut over = 0;
        {
            let mut s = self.state.lock();
            s.next = None;
            if s.every > 0 {
                let (n, due, at) = time::again(s.due, s.every);
                (over, s.due) = ((n - 1).min(i32::MAX as u64) as i32, due);
                s.next = Some(time::add(at, What::Ring(self.clone())));
            }
        }
        if self.signo == 0 {
            return;
        }
        let mut i = Info::kernel(self.signo);
        if self.id >= 0 {
            i.code = -2;
            i.value = self.value;
            i.timer = Some((self.id, over));
        }
        self.state.lock().overruns = over;
        if self.tid != 0 {
            if let Some(t) = proc::any_thread(self.tid) {
                to_thread(&t, i);
            }
        } else {
            to_process(&p, i);
        }
    }
}
pub fn new_timer(p: &Arc<Process>, clock: i32, signo: i32, value: Option<u64>, tid: i32) -> i32 {
    let mut t = p.timers.lock();
    let id = t.next;
    t.next += 1;
    t.list.insert(id, Timer::new(p, id, clock, signo, value.unwrap_or(id as u64), tid));
    id
}
pub fn alarm(p: &Arc<Process>) -> Arc<Timer> {
    p.timers.lock().alarm.get_or_insert_with(|| Timer::new(p, -1, 1, SIGALRM, 0, 0)).clone()
}
/// The setitimer clocks that count processor time.
pub fn cpu_clocks(p: &Arc<Process>, used: u64) {
    for (c, signo) in p.cpu_clocks.iter().zip([SIGVTALRM, SIGPROF]) {
        let (left, every) = c.get();
        if left > used {
            c.set((left - used, every));
        } else if left > 0 {
            c.set((every, every));
            to_process(p, Info::kernel(signo));
        }
    }
}
pub fn stop_timers(p: &Process) {
    let (a, l) = {
        let mut t = p.timers.lock();
        (t.alarm.take(), core::mem::take(&mut t.list))
    };
    for t in a.into_iter().chain(l.into_values()) {
        t.set(None, 0);
    }
}
