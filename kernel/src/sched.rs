//! Which thread runs next, and where. All processors take from the same queues.
//! Threads are ordered by the processor time they have used, so one that slept
//! is served before one that computes.
//!
//! There are two levels. A cell counts like one single thread outside, however
//! many it has: all of them together make its time. Which of them runs when it
//! is the cell's turn is settled by a queue of its own.
use crate::arch;
use crate::cell::Cell;
use crate::proc::Thread;
use crate::smp::{self, Cpu};
use crate::sync::{Global, Var, HELD};
use crate::time;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Running, // on a processor or in the queue
    Sleeping,
    Dead,
}
const SLICE: u64 = 4_000_000;
const BONUS: u64 = 3_000_000;

/// Threads that want to run, by the time they have had.
pub struct Queue {
    threads: BTreeMap<(u64, u64), Arc<Thread>>,
    min: u64, // of the last one taken: where new ones begin
}
impl Queue {
    pub const fn new() -> Queue {
        Queue { threads: BTreeMap::new(), min: 0 }
    }
    /// The first thread that may run on a processor. In a cell not all are
    /// looked at: it could have thousands that may not.
    fn first(&self, cpu: usize, most: usize) -> Option<(u64, u64)> {
        self.threads.iter().take(most).find(|(_, t)| t.allowed(cpu)).map(|(k, _)| *k)
    }
}
/// What the scheduler knows about a cell.
pub struct Share {
    queue: Global<Queue>,
    vrun: Var<u64>, // at the level of the threads outside
    used: Var<u64>, // nanoseconds
}
impl Share {
    pub const fn new() -> Share {
        Share { queue: Global::new(Queue::new()), vrun: Var::new(0), used: Var::new(0) }
    }
    pub fn used(&self) -> u64 {
        self.used.get()
    }
}
static OUTSIDE: Global<Queue> = Global::new(Queue::new());
/// The cells that have threads in their queue.
static READY: Global<alloc::vec::Vec<Arc<Cell>>> = Global::new(alloc::vec::Vec::new());
static WAITING: Var<usize> = Var::new(0); // threads in all queues
static SEQ: Global<u64> = Global::new(0);

#[inline]
pub fn current() -> &'static Thread {
    // The thread keeps itself alive for as long as it runs.
    smp::me().current.get().as_deref().expect("no thread yet")
}
pub fn current_arc() -> Arc<Thread> {
    smp::me().current.get().as_ref().expect("no thread yet").clone()
}
pub fn try_current() -> Option<&'static Thread> {
    smp::me().current.get().as_deref()
}
/// Is somebody running who can wait for something?
pub fn may_sleep() -> bool {
    try_current().is_some_and(|t| !t.is_idle()) && *crate::sync::HELD.get() == 0
}
/// How many threads run or want to, of a cell or (0) of all.
pub fn running(cell: Option<&Cell>) -> usize {
    let on = smp::all().iter().filter_map(|c| c.current.get().as_ref()).filter(|t| !t.is_idle() && cell.is_none_or(|c| t.proc.cell_id() == c.id)).count();
    cell.map_or(WAITING.get(), |c| c.share.queue.get().threads.len()) + on
}
pub fn waiting() -> usize {
    WAITING.get()
}
pub fn switches() -> u64 {
    smp::all().iter().map(|c| c.switches.get()).sum()
}
/// How long a processor had nothing to do.
pub fn idle_ns(c: &Cpu) -> u64 {
    c.idle.get().as_ref().map_or(0, |t| t.cpu_ns())
}

/// The queue a thread belongs to.
fn queue(t: &Thread) -> &mut Queue {
    t.proc.cell().map_or_else(|| OUTSIDE.get(), |c| c.share.queue.get())
}
fn enqueue(t: &Arc<Thread>) {
    *SEQ.get() += 1;
    t.queued.set(true);
    WAITING.set(WAITING.get() + 1);
    let q = queue(t);
    if let Some(c) = t.proc.cell() {
        if q.threads.is_empty() {
            READY.get().push(c.clone());
        }
    }
    q.threads.insert((t.vrun.get(), *SEQ.get()), t.clone());
}
/// Takes the thread out that should run next on a processor.
fn take(cpu: usize) -> Option<Arc<Thread>> {
    let outside = OUTSIDE.get().first(cpu, usize::MAX);
    let cells = READY.get().iter().enumerate().filter_map(|(i, c)| c.share.queue.get().first(cpu, 64).map(|k| (c.share.vrun.get(), i, k)));
    let (vrun, t) = match (outside, cells.min()) {
        (o, Some((vrun, i, k))) if o.is_none_or(|o| vrun < o.0) => {
            let c = &READY.get()[i];
            let q = c.share.queue.get();
            let t = q.threads.remove(&k)?;
            q.min = q.min.max(k.0);
            // Paid before it runs, so that other processors do not all turn to
            // the same cell. `account` settles it.
            c.share.vrun.set(vrun + SLICE);
            t.prepaid.set(SLICE);
            if q.threads.is_empty() {
                drop(READY.get().swap_remove(i));
            }
            (vrun, t)
        }
        (Some(k), _) => (k.0, OUTSIDE.get().threads.remove(&k)?),
        (None, _) => return None,
    };
    OUTSIDE.get().min = OUTSIDE.get().min.max(vrun);
    WAITING.set(WAITING.get() - 1);
    t.queued.set(false);
    Some(t)
}
/// Finds a processor for a thread that was just put in the queue: one with
/// nothing to do, or, if `push`, one whose thread has had more than this one.
fn offer(t: &Thread, push: bool) {
    let free = |c: &&Cpu| c.waiting.get() && t.allowed(c.id.get());
    if let Some(c) = Some(smp::cpu(t.last.get())).filter(free).or_else(|| smp::all().iter().find(free)) {
        c.waiting.set(false); // the next one goes elsewhere
        return smp::kick(c);
    }
    let now = time::now();
    let busy = || smp::all().iter().filter(|c| t.allowed(c.id.get())).filter_map(|c| c.current.get().as_deref().filter(|r| !r.is_idle()).map(|r| (c, r)));
    if push {
        let mine = t.proc.cell();
        let had = |r: &Thread| {
            let since = now.saturating_sub(r.started.get());
            match (mine, r.proc.cell()) {
                // In the same cell the two are compared, else what they are part of.
                (a, b) if a.map(|c| c.id) == b.map(|c| c.id) => (r.vrun.get() + since).saturating_sub(t.vrun.get()),
                (a, b) => (b.map_or(r.vrun.get(), |c| c.share.vrun.get()) + since).saturating_sub(a.map_or(t.vrun.get(), |c| c.share.vrun.get())),
            }
        };
        if let Some((c, r)) = busy().max_by_key(|(_, r)| had(r)) {
            if had(r) > 0 {
                c.resched.set(true);
                return smp::kick(c);
            }
        }
    }
    // It has to wait. Whoever runs alone so far must learn that its share ends.
    for (c, _) in busy() {
        if c.armed.get() > c.slice_end.get() {
            smp::kick(c);
        }
    }
}
pub fn wake(t: &Arc<Thread>) {
    if t.state.get() != State::Sleeping {
        return;
    }
    t.state.set(State::Running);
    if t.queued.get() || t.cpu.get().is_some() {
        return; // it is still on its way to sleep
    }
    t.vrun.set(t.vrun.get().max(queue(t).min.saturating_sub(BONUS)));
    if let Some(c) = t.proc.cell() {
        c.share.vrun.set(c.share.vrun.get().max(OUTSIDE.get().min.saturating_sub(BONUS)));
    }
    enqueue(t);
    offer(t, true);
}
/// Wakes a thread, or stops it for a moment if it runs, so that it looks at
/// what is new: a signal, or its end.
pub fn poke(t: &Arc<Thread>) {
    match t.cpu.get() {
        Some(c) if t.state.get() == State::Running => smp::kick(smp::cpu(c)),
        _ => wake(t),
    }
}
/// Starts a new thread.
pub fn start(t: &Arc<Thread>) {
    let kin = current().proc.cell_id() == t.proc.cell_id();
    t.vrun.set(queue(t).min.max(if kin { current().vrun.get() } else { 0 }));
    enqueue(t);
    offer(t, false);
}
/// Which processors a thread may use.
pub fn set_affinity(t: &Arc<Thread>, mask: u64) {
    t.affinity.set(mask);
    if let Some(c) = t.cpu.get() {
        if !t.allowed(c) {
            smp::cpu(c).resched.set(true);
            smp::kick(smp::cpu(c));
        }
    } else if t.queued.get() {
        offer(t, false);
    }
}
pub fn need_resched() -> bool {
    let c = smp::me();
    c.resched.get() || (WAITING.get() > 0 && time::now() >= c.slice_end.get())
}
/// Sets the timer before a program continues. From here on this processor
/// can be kicked again.
pub fn arm() {
    let c = smp::me();
    c.kicked.set(false);
    let mut end = if WAITING.get() == 0 { u64::MAX } else { c.slice_end.get() };
    for k in &current().proc.cpu_clocks {
        if k.get().0 > 0 {
            // Not at once, or the program would never get to run.
            let due = current().started.get().saturating_add(k.get().0);
            end = end.min(due.max(time::now() + 50_000));
        }
    }
    time::arm((end != u64::MAX).then_some(end));
}

fn account(t: &Thread) {
    let now = time::now();
    let used = now.saturating_sub(t.started.get());
    t.started.set(now);
    t.used.set(t.used.get() + used);
    if t.is_idle() {
        return;
    }
    if let Some(c) = t.proc.cell() {
        c.share.vrun.set((c.share.vrun.get() + used).saturating_sub(t.prepaid.replace(0)));
        c.share.used.set(c.share.used.get() + used);
    }
    t.vrun.set(t.vrun.get() + used * WEIGHT[(t.proc.nice.get() + 20) as usize] as u64 / 1024);
    crate::signal::cpu_clocks(&t.proc, used);
}
/// For timers that count processor time: brings the counts up to date.
pub fn charge() {
    account(current());
}
/// How fast a thread uses up its share, by niceness: 1024 is the normal pace,
/// each step up is a quarter faster.
const WEIGHT: [u32; 40] = {
    let mut w = [1024; 40];
    let mut i = 21;
    while i < 40 {
        w[i] = w[i - 1] * 5 / 4;
        i += 1;
    }
    i = 19;
    loop {
        w[i] = w[i + 1] * 4 / 5;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    w
};
/// Lets others run; the caller stays runnable.
pub fn yield_now(last: bool) {
    smp::let_in();
    time::look();
    let t = current_arc();
    account(&t);
    if last {
        if let Some((k, _)) = queue(&t).threads.last_key_value() {
            t.vrun.set(t.vrun.get().max(k.0));
        }
    }
    if WAITING.get() > 0 || !t.allowed(smp::me().id.get()) {
        enqueue(&t);
        offer(&t, false);
    }
    drop(t);
    pick();
}
/// For work inside the kernel that takes long: lets others in, and says
/// whether the caller should come to an end. Only where no lock is held and
/// nothing looked at before still has to be true.
pub fn breathe() -> bool {
    if need_resched() {
        yield_now(false);
    } else {
        smp::let_in();
    }
    current().interrupted()
}
/// A thread that sleeps for a time may sleep a little longer. Without that,
/// one that asks for a microsecond again and again takes the processor from
/// the thread it waits for. Linux uses the same 50 microseconds.
pub const SLACK: u64 = 50_000;
/// Sleeps until somebody calls `wake`. The caller has set its state to
/// Sleeping and checked its condition after that.
pub fn block(deadline: Option<u64>) {
    assert!(*HELD.get() == 0, "sleeping with a lock held");
    let timer = deadline.map(|d| time::add(d.saturating_add(current().slack.get()), time::What::Wake(current_arc())));
    // A chain of threads that wake each other inside the kernel would never
    // leave it.
    smp::let_in();
    time::look();
    // From here to the end of `pick` nobody else gets in. Whoever is told that
    // the program stands still finds it so, and the time it has used does not
    // go on, or back, after others have seen it.
    account(current());
    if current().state.get() == State::Sleeping {
        if current().proc.stopping.get() {
            crate::proc::stands(&current().proc);
        }
        pick();
    }
    if let Some(t) = timer {
        time::remove(t);
    }
}
/// Gives the processor to the first thread in the queue that may run here, to
/// the caller if it still wants to run, or else to the idle thread. The lock
/// stays taken all along, so nobody can take up a thread from the queue
/// before its registers and stack are left.
fn pick() {
    let c = smp::me();
    c.resched.set(false);
    let me = current_arc();
    let next = match take(c.id.get()) {
        Some(t) => t,
        None if me.state.get() == State::Running && !me.queued.get() => me.clone(),
        None => c.idle.get().clone().expect("idle thread"),
    };
    let now = time::now();
    c.slice_end.set(now + SLICE);
    next.started.set(now);
    if Arc::ptr_eq(&me, &next) {
        return;
    }
    c.switches.set(c.switches.get() + 1);
    me.cpu.set(None);
    next.cpu.set(Some(c.id.get()));
    next.last.set(c.id.get());
    let (old, new) = (Arc::as_ptr(&me), Arc::as_ptr(&next));
    // Hand the references over: nothing of the old thread may stay on its
    // stack, because it might never run again.
    drop(me);
    *c.last.get() = c.current.get().replace(next);
    unsafe { arch::switch(&*old, &*new) };
    // Perhaps on another processor by now: `c` is no longer ours.
    after_switch();
}
/// First thing in the new thread: let go of the one before.
pub fn after_switch() {
    let l = smp::me().last.get().take();
    drop(l);
}
/// The end of a thread. Its stack is freed by whoever runs next.
pub fn end() -> ! {
    account(current());
    current().state.set(State::Dead);
    pick();
    unreachable!("a dead thread ran again");
}
/// What an idle thread does: look for work, wait for an interrupt.
pub fn idle() -> ! {
    loop {
        account(current());
        pick();
        let c = smp::me();
        time::arm(None);
        c.kicked.set(false);
        c.waiting.set(true);
        smp::leave();
        arch::idle();
        smp::enter();
        c.waiting.set(false);
    }
}
/// The running thread is in a cell from now on, as its first.
pub fn enter_cell(c: &Cell) {
    account(current());
    c.share.vrun.set(current().vrun.replace(0).max(OUTSIDE.get().min));
}
/// Starts the other processors and the first process. The start of the kernel
/// becomes this processor's idle thread.
pub fn run(want: usize) -> ! {
    let p = crate::proc::idle_process();
    for id in 0..want {
        *smp::cpu(id).idle.get() = Some(crate::proc::idle_thread(&p, id));
    }
    let c = smp::me();
    *c.current.get() = c.idle.get().clone();
    smp::start_others(want);
    println!("processors: {}", smp::count());
    enqueue(&crate::proc::first());
    idle()
}
