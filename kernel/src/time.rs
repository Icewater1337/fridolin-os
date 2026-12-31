//! Clocks and timers. The processor's timer is set to the next event only;
//! there is no regular tick.
use crate::arch;
use crate::errno::*;
use crate::mm::user;
use crate::proc::Thread;
use crate::sched;
use crate::smp;
use crate::sync::{Global, Mutex, Var};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

static OFFSET: Var<i64> = Var::new(0);
/// Nanoseconds since the start of the machine.
pub fn now() -> u64 {
    arch::now()
}
/// Nanoseconds since 1970.
pub fn real() -> i64 {
    now() as i64 + OFFSET.get()
}
pub fn offset() -> i64 {
    OFFSET.get()
}
pub fn set_real(t: i64) {
    OFFSET.set(t - now() as i64);
}
pub fn init() {
    set_real(arch::wall_clock() * 1_000_000_000);
}
/// Seconds since 1970 as the hardware's own clock has them. That one goes on
/// while a virtual machine stands still. It is slow to read: once in half a
/// second is enough, whoever asks.
pub fn hardware() -> i64 {
    static LAST: Var<Option<(u64, i64)>> = Var::new(None);
    match LAST.get() {
        Some((at, t)) if now() < at + 500_000_000 => t,
        _ => {
            let t = arch::wall_clock();
            LAST.set(Some((now(), t)));
            t
        }
    }
}

pub trait Alarm: Send + Sync {
    fn ring(self: Arc<Self>);
}
pub enum What {
    Wake(Arc<Thread>),
    Ring(Arc<dyn Alarm>),
}
pub type TimerId = (u64, u64);
static TIMERS: Mutex<BTreeMap<TimerId, What>> = Mutex::new(BTreeMap::new());
static SEQ: Global<u64> = Global::new(0);
/// When the first of them is due, as far as a processor has promised to come,
/// and which one that is.
static WATCH: Var<(u64, usize)> = Var::new(NOBODY);
/// For tests: so many nanoseconds setting a timer takes at least.
pub static SLOW: Var<u64> = Var::new(0);
const NOBODY: (u64, usize) = (u64::MAX, usize::MAX);

pub fn add(at: u64, what: What) -> TimerId {
    *SEQ.get() += 1;
    let id = (at, *SEQ.get());
    TIMERS.lock().insert(id, what);
    id
}
/// For a repeating timer that rings now: how often it was due since the last
/// time, when it is due next, and when to ring for that. It never rings more
/// often than every 50 microseconds, or a program could keep the kernel busy
/// with nothing else; what falls between is counted.
pub fn again(due: u64, every: u64) -> (u64, u64, u64) {
    let now = now();
    let times = now.saturating_sub(due) / every + 1;
    let next = due.saturating_add(times.saturating_mul(every));
    (times, next, next.max(now + 50_000))
}
pub fn remove(id: TimerId) {
    let w = TIMERS.lock().remove(&id);
    drop(w);
}
/// The timer interrupt: does what is due.
pub fn tick() {
    let _all = crate::mm::frame::no_charge();
    let c = smp::me();
    let (was, watch) = (c.armed.get(), WATCH.get());
    c.armed.set(u64::MAX);
    if WATCH.get().1 == c.id.get() {
        WATCH.set(NOBODY);
    }
    let now = now();
    if smp::STAY.get() != 0 {
        if let Some((k, _)) = TIMERS.lock().first_key_value() {
            let late = now.saturating_sub(k.0) / 1000;
            if late > 10 * smp::STAY.get() {
                println!("late: {} us, noticed by processor {}, set for {} us ago; watch: {} us ago by {}; waiting {}", late, c.id.get(), now.saturating_sub(was) / 1000, now.saturating_sub(watch.0) / 1000, watch.1, sched::waiting());
                for o in smp::all() {
                    let t = o.current.get().as_ref().map_or((0, 0, 0), |t| (t.proc.pid, t.last_call.get(), t.vrun.get() / 1000));
                    println!("  processor {}: {:?}, set for {} us, waiting {} kicked {} resched {}", o.id.get(), t, o.armed.get() as i64 / 1000 - now as i64 / 1000, o.waiting.get(), o.kicked.get(), o.resched.get());
                }
            }
        }
    }
    ring(now);
}
/// The interrupt comes only once a processor leaves the kernel. Where threads
/// take turns without doing that, somebody has to look at the clock.
pub fn look() {
    let now = now();
    if TIMERS.lock().first_key_value().is_some_and(|(k, _)| k.0 <= now) {
        let _all = crate::mm::frame::no_charge();
        ring(now);
    }
}
fn ring(now: u64) {
    let mut due = Vec::new();
    {
        let mut t = TIMERS.lock();
        while let Some(e) = t.first_entry() {
            if e.key().0 > now {
                break;
            }
            due.push(e.remove());
        }
    }
    for w in due {
        match w {
            What::Wake(t) => sched::wake(&t),
            What::Ring(a) => a.ring(),
        }
    }
}
/// Sets this processor's timer to its next event. `slice` is the end of the
/// running thread's share, if others wait. The list of timers needs only one
/// processor to look after it: the last one to see an earlier time.
pub fn arm(slice: Option<u64>) {
    let c = smp::me();
    let first = TIMERS.lock().first_key_value().map_or(u64::MAX, |(k, _)| k.0);
    let mut next = slice.unwrap_or(u64::MAX);
    let (at, who) = WATCH.get();
    if first < at || who == c.id.get() {
        WATCH.set(if first == u64::MAX { NOBODY } else { (first, c.id.get()) });
        next = next.min(first);
    }
    if next < c.armed.get() {
        c.armed.set(next);
        // Where we are a guest ourselves, only setting it can take longer than the time until it
        // rings. Then the program that goes on now would not get to its next instruction, and so
        // for ever. So it rings no sooner than after a few times what setting it has taken lately.
        let begin = now();
        arch::set_timer(next.max(begin + 4 * c.toll.get()));
        while SLOW.get() != 0 && now() < begin + SLOW.get() {}
        c.toll.set((7 * c.toll.get() + (now() - begin).min(1_000_000)) / 8);
    }
}

pub fn from_spec(s: [i64; 2]) -> Res<u64> {
    if s[0] < 0 || !(0..1_000_000_000).contains(&s[1]) {
        return Err(EINVAL);
    }
    Ok((s[0] as u64).saturating_mul(1_000_000_000).saturating_add(s[1] as u64))
}
/// Seconds and microseconds, as large as programs like.
pub fn from_micros(secs: u64, micros: u64) -> u64 {
    secs.saturating_mul(1_000_000_000).saturating_add(micros.saturating_mul(1000))
}
pub fn to_spec(ns: u64) -> [i64; 2] {
    [(ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64]
}
pub fn get_spec(addr: usize) -> Res<u64> {
    from_spec(user::get(addr)?)
}
/// Turns a relative time limit into a point in time. When the kernel itself
/// restarts a call, the first limit stays.
pub fn deadline(rel: u64) -> u64 {
    let t = sched::current();
    if let Some(d) = t.deadline.get() {
        return d;
    }
    let d = now().saturating_add(rel);
    t.deadline.set(Some(d));
    d
}
/// The optional timespec argument of poll-like calls.
pub fn opt_deadline(addr: usize) -> Res<Option<u64>> {
    if addr == 0 {
        return Ok(None);
    }
    Ok(Some(deadline(get_spec(addr)?)))
}

/// Reads one of the clocks by number.
pub fn clock(id: i32) -> Res<u64> {
    let t = sched::current();
    match id {
        0 | 5 | 8 | 11 => Ok(real() as u64),
        1 | 4 | 6 | 7 | 9 => Ok(now()),
        2 => Ok(t.proc.cpu_ns()),
        3 => Ok(t.cpu_ns()),
        i if i < 0 => {
            // Clock of another process or thread.
            let pid = !(i >> 3);
            if i & 4 != 0 {
                let t = crate::proc::thread(pid).ok_or(EINVAL)?;
                Ok(t.cpu_ns())
            } else {
                Ok(if pid == 0 { t.proc.cpu_ns() } else { crate::proc::process(pid).ok_or(EINVAL)?.cpu_ns() })
            }
        }
        _ => Err(EINVAL),
    }
}
/// Absolute time on clock `id` as monotonic time.
pub fn to_mono(id: i32, abs: u64) -> u64 {
    match id {
        0 | 8 | 11 => (abs as i64).saturating_sub(OFFSET.get()).max(0) as u64,
        _ => abs,
    }
}
