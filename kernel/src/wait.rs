//! Waiting for something to happen.
use crate::errno::*;
use crate::fs::epoll::Item;
use crate::proc::Thread;
use crate::sched::{self, State};
use crate::sync::Mutex;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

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
pub fn retry<T>(nonblock: bool, queues: impl Fn(&mut dyn FnMut(&WaitQueue)), mut op: impl FnMut() -> Res<T>) -> Res<T> {
    if nonblock {
        return op();
    }
    until(queues, None, || match op() {
        Err(EAGAIN) => None,
        r => Some(r),
    })?
}
