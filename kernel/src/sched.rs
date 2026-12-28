//! Which thread runs next. Threads are ordered by the processor time they
//! have used, so one that slept is served before one that computes.
use crate::arch;
use crate::proc::Thread;
use crate::sync::{Global, Var, HELD};
use crate::time;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Running, // on the processor or in the queue
    Sleeping,
    Dead,
}
const SLICE: u64 = 4_000_000;
const BONUS: u64 = 3_000_000;

static QUEUE: Global<BTreeMap<(u64, u64), Arc<Thread>>> = Global::new(BTreeMap::new());
static SEQ: Global<u64> = Global::new(0);
static MIN: Var<u64> = Var::new(0);
static LAST: Global<Option<Arc<Thread>>> = Global::new(None);
static CURRENT: Global<Option<Arc<Thread>>> = Global::new(None);
static SLICE_END: Var<u64> = Var::new(0);
static RESCHED: Var<bool> = Var::new(false);
pub static SWITCHES: Var<u64> = Var::new(0);
pub static IDLE: Var<u64> = Var::new(0);

#[inline]
pub fn current() -> &'static Thread {
    // The thread keeps itself alive for as long as it runs.
    CURRENT.get().as_deref().expect("no thread yet")
}
pub fn current_arc() -> Arc<Thread> {
    CURRENT.get().as_ref().expect("no thread yet").clone()
}
pub fn try_current() -> Option<&'static Thread> {
    CURRENT.get().as_deref()
}
pub fn running() -> usize {
    QUEUE.get().len() + 1
}

fn enqueue(t: &Arc<Thread>) {
    *SEQ.get() += 1;
    t.queued.set(true);
    QUEUE.get().insert((t.vrun.get(), *SEQ.get()), t.clone());
}
pub fn wake(t: &Arc<Thread>) {
    if t.state.get() != State::Sleeping {
        return;
    }
    t.state.set(State::Running);
    if t.queued.get() || core::ptr::eq(&**t, current()) {
        return; // it is still on its way to sleep
    }
    t.vrun.set(t.vrun.get().max(MIN.get().saturating_sub(BONUS)));
    enqueue(t);
    let c = current();
    let used = time::now().saturating_sub(c.started.get());
    if t.vrun.get() < c.vrun.get() + used {
        RESCHED.set(true);
    }
}
/// Starts a new thread.
pub fn start(t: &Arc<Thread>) {
    t.vrun.set(current().vrun.get());
    enqueue(t);
}
pub fn need_resched() -> bool {
    RESCHED.get() || (!QUEUE.get().is_empty() && time::now() >= SLICE_END.get())
}
/// Sets the timer before a program continues.
pub fn arm() {
    let mut end = if QUEUE.get().is_empty() { u64::MAX } else { SLICE_END.get() };
    for c in &current().proc.cpu_clocks {
        if c.get().0 > 0 {
            // Not at once, or the program would never get to run.
            let due = current().started.get().saturating_add(c.get().0);
            end = end.min(due.max(time::now() + 50_000));
        }
    }
    time::arm((end != u64::MAX).then_some(end));
}

fn account(t: &Thread) {
    let now = time::now();
    let used = now - t.started.get();
    t.started.set(now);
    t.used.set(t.used.get() + used);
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
    let t = current_arc();
    account(&t);
    if last {
        if let Some((k, _)) = QUEUE.get().last_key_value() {
            t.vrun.set(t.vrun.get().max(k.0));
        }
    }
    if !QUEUE.get().is_empty() {
        enqueue(&t);
    }
    drop(t);
    pick();
}
/// A thread that sleeps for a time may sleep a little longer. Without that,
/// one that asks for a microsecond again and again takes the processor from
/// the thread it waits for. Linux uses the same 50 microseconds.
const SLACK: u64 = 50_000;
/// Sleeps until somebody calls `wake`. The caller has set its state to
/// Sleeping and checked its condition after that.
pub fn block(deadline: Option<u64>) {
    assert!(*HELD.get() == 0, "sleeping with a lock held");
    let timer = deadline.map(|d| time::add(d.saturating_add(SLACK), time::What::Wake(current_arc())));
    account(current());
    if current().state.get() == State::Sleeping {
        pick();
    }
    if let Some(t) = timer {
        time::remove(t);
    }
}
fn pick() {
    RESCHED.set(false);
    let me = CURRENT.get().as_ref().unwrap().clone();
    let next = loop {
        if let Some((k, t)) = QUEUE.get().pop_first() {
            MIN.set(MIN.get().max(k.0));
            t.queued.set(false);
            break t;
        }
        if me.state.get() == State::Running {
            break me.clone();
        }
        // Nothing to do: wait for an interrupt.
        let t0 = time::now();
        time::arm(None);
        arch::idle();
        let t1 = time::now();
        IDLE.set(IDLE.get() + (t1 - t0));
        me.started.set(t1);
        // The interrupt may have woken this thread and others. All of them
        // are candidates: if another goes first, this one must be in the queue.
        if me.state.get() == State::Running && !me.queued.get() {
            me.vrun.set(me.vrun.get().max(MIN.get().saturating_sub(BONUS)));
            enqueue(&me);
        }
    };
    let now = time::now();
    SLICE_END.set(now + SLICE);
    next.started.set(now);
    if Arc::ptr_eq(&me, &next) {
        return;
    }
    SWITCHES.set(SWITCHES.get() + 1);
    let (old, new) = (Arc::as_ptr(&me), Arc::as_ptr(&next));
    // Hand the references over: nothing of the old thread may stay on its
    // stack, because it might never run again.
    drop(me);
    *LAST.get() = CURRENT.get().replace(next);
    unsafe { arch::switch(&*old, &*new) };
    after_switch();
}
/// First thing in the new thread: let go of the one before.
pub fn after_switch() {
    let l = LAST.get().take();
    drop(l);
}
/// The end of a thread. Its stack is freed by whoever runs next.
pub fn end() -> ! {
    account(current());
    current().state.set(State::Dead);
    pick();
    unreachable!("a dead thread ran again");
}
/// Turns the start of the kernel into the first process.
pub fn run_init() -> ! {
    let t = crate::proc::first();
    *CURRENT.get() = Some(t.clone());
    let p = Arc::as_ptr(&t);
    drop(t);
    arch::enter_first(unsafe { &*p })
}
