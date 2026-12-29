//! Waiting for something to happen.
use crate::errno::*;
use crate::fs::epoll::Item;
use crate::proc::Thread;
use crate::sched::{self, State};
use crate::sync::{Mutex, Var, HELD};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};

pub enum Waiter {
    Thread(Arc<Thread>),
    Epoll(Weak<Item>),
}
pub struct WaitQueue(Mutex<Vec<Arc<Waiter>>>);
impl WaitQueue {
    pub const fn new() -> WaitQueue {
        WaitQueue(Mutex::new(Vec::new()))
    }
    pub fn add(&self, w: &Arc<Waiter>) {
        self.0.lock().push(w.clone());
    }
    pub fn remove(&self, w: &Arc<Waiter>) {
        let gone = {
            let mut q = self.0.lock();
            q.iter().position(|x| Arc::ptr_eq(x, w)).map(|i| q.swap_remove(i))
        };
        drop(gone);
    }
    pub fn wake(&self) {
        let q = self.0.lock();
        for w in q.iter() {
            match &**w {
                Waiter::Thread(t) => sched::wake(t),
                Waiter::Epoll(i) => {
                    if let Some(i) = i.upgrade() {
                        i.ready();
                    }
                }
            }
        }
    }
}

/// Sleeps until `ready` returns something. `queues` names the queues that are
/// woken when that may have changed. A signal ends the wait with ERESTART, the
/// deadline (monotonic nanoseconds) with ETIMEDOUT.
pub fn until<T>(queues: impl Fn(&mut dyn FnMut(&WaitQueue)), deadline: Option<u64>, mut ready: impl FnMut() -> Option<T>) -> Res<T> {
    if let Some(v) = ready() {
        return Ok(v);
    }
    let t = sched::current();
    let w = Arc::new(Waiter::Thread(sched::current_arc()));
    queues(&mut |q| q.add(&w));
    let r = loop {
        t.state.set(State::Sleeping);
        if let Some(v) = ready() {
            break Ok(v);
        }
        if t.interrupted() {
            break Err(ERESTART);
        }
        if deadline.is_some_and(|d| crate::time::now() >= d) {
            break Err(ETIMEDOUT);
        }
        sched::block(deadline);
    };
    t.state.set(State::Running);
    queues(&mut |q| q.remove(&w));
    r
}
/// Sleeps until `ready`, whatever happens. Only for what is sure to come soon,
/// like the answer of a disk.
pub fn surely(queue: &WaitQueue, mut ready: impl FnMut() -> bool) {
    if ready() {
        return;
    }
    let t = sched::current();
    let w = Arc::new(Waiter::Thread(sched::current_arc()));
    queue.add(&w);
    loop {
        t.state.set(State::Sleeping);
        if ready() {
            break;
        }
        sched::block(None);
    }
    t.state.set(State::Running);
    queue.remove(&w);
}
/// The same for one queue and no time limit.
pub fn on<T>(q: &WaitQueue, ready: impl FnMut() -> Option<T>) -> Res<T> {
    until(|add| add(q), None, ready)
}
/// Runs `op` until it no longer says EAGAIN, unless the file is non-blocking.
/// `op` may copy from or to the program while it holds locks, if it can be run
/// again when that fails.
pub fn retry<T>(nonblock: bool, queues: impl Fn(&mut dyn FnMut(&WaitQueue)), op: impl FnMut() -> Res<T>) -> Res<T> {
    retry_for(nonblock, None, queues, op)
}
/// The same with a time limit, after which it is EAGAIN.
pub fn retry_for<T>(nonblock: bool, deadline: Option<u64>, queues: impl Fn(&mut dyn FnMut(&WaitQueue)), mut op: impl FnMut() -> Res<T>) -> Res<T> {
    loop {
        let r = if nonblock {
            op()
        } else {
            until(&queues, deadline, || match op() {
                Err(EAGAIN) => None,
                r => Some(r),
            })
            .unwrap_or_else(|e| Err(if e == ETIMEDOUT { EAGAIN } else { e }))
        };
        match r {
            Err(EABSENT) => crate::mm::user::bring()?,
            r => return r,
        }
    }
}

/// A lock that may be held while sleeping. First come, first served.
pub struct Turn {
    next: Var<u64>,
    now: Var<u64>,
    queue: WaitQueue,
}
impl Turn {
    pub const fn new() -> Turn {
        Turn { next: Var::new(0), now: Var::new(0), queue: WaitQueue::new() }
    }
    pub fn take(&self) -> Taken<'_> {
        // Said even when nobody is in the way: else it would show only by chance.
        assert!(*HELD.get() == 0, "may sleep with a lock held");
        let n = self.next.get();
        self.next.set(n + 1);
        surely(&self.queue, || self.now.get() == n);
        Taken(self)
    }
    /// Only if nobody has it.
    pub fn try_take(&self) -> Option<Taken<'_>> {
        (self.now.get() == self.next.get()).then(|| self.take())
    }
}
#[must_use]
pub struct Taken<'a>(&'a Turn);
impl Drop for Taken<'_> {
    fn drop(&mut self) {
        self.0.now.set(self.0.now.get() + 1);
        if self.0.now.get() != self.0.next.get() {
            self.0.queue.wake();
        }
    }
}
/// Data behind such a lock.
pub struct Slow<T> {
    turn: Turn,
    data: UnsafeCell<T>,
}
unsafe impl<T: Send> Sync for Slow<T> {}
pub struct SlowGuard<'a, T> {
    data: &'a UnsafeCell<T>,
    _turn: Taken<'a>,
}
impl<T> Slow<T> {
    pub const fn new(v: T) -> Slow<T> {
        Slow { turn: Turn::new(), data: UnsafeCell::new(v) }
    }
    pub fn lock(&self) -> SlowGuard<'_, T> {
        let t = self.turn.take();
        SlowGuard { data: &self.data, _turn: t }
    }
    pub fn try_lock(&self) -> Option<SlowGuard<'_, T>> {
        self.turn.try_take().map(|t| SlowGuard { data: &self.data, _turn: t })
    }
}
impl<T> Deref for SlowGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.data.get() }
    }
}
impl<T> DerefMut for SlowGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.data.get() }
    }
}
