//! epoll: waiting for many files at once.
use super::file::*;
use super::*;
use crate::wait::{self, WaitQueue, Waiter};
use alloc::collections::{BTreeSet, VecDeque};
use alloc::sync::Weak;

const EDGE: u32 = 1 << 31;
const ONCE: u32 = 1 << 30;
const SPECIAL: u32 = 0xf000_0000;

pub struct Item {
    epoll: Weak<Epoll>,
    file: Weak<File>,
    events: Var<u32>,
    data: Var<u64>,
    listed: Var<bool>,
    waiter: Mutex<Option<Arc<Waiter>>>,
}
#[derive(Default)]
struct Lists {
    items: BTreeMap<(u64, i32), Arc<Item>>, // by file and its number,
}
pub struct Epoll {
    l: Mutex<Lists>,
    ready: Mutex<VecDeque<Arc<Item>>>,
    q: WaitQueue,
    called: Var<bool>, // on the list below
}
/// Those whose waiters are to be woken. One epoll may wait for another, in long
/// chains and by many ways: each is woken from here, not from within the call
/// that wakes the one before.
static CALLED: Mutex<VecDeque<Arc<Epoll>>> = Mutex::new(VecDeque::new());
static CALLING: Var<bool> = Var::new(false);
struct Front(Arc<Epoll>);
impl Item {
    /// The file says something may have changed.
    pub fn ready(self: &Arc<Self>) {
        if self.events.get() & !SPECIAL == 0 || self.listed.get() {
            // Already listed: waiters still need to hear of a new edge.
            if self.listed.get() {
                if let Some(e) = self.epoll.upgrade() {
                    e.call();
                }
            }
            return;
        }
        if let Some(e) = self.epoll.upgrade() {
            self.listed.set(true);
            e.ready.lock().push_back(self.clone());
            e.call();
        }
    }
    fn now(&self) -> u32 {
        let want = self.events.get();
        if want & !SPECIAL == 0 {
            return 0;
        }
        self.file.upgrade().map_or(0, |f| f.poll() & (want | POLLERR | POLLHUP) & !SPECIAL)
    }
    fn detach(&self, f: &File) {
        self.leave(f);
        self.events.set(0);
    }
    /// Hear of the file through the queues it has now.
    fn attach(self: &Arc<Self>, f: &File) {
        let w = Arc::new(Waiter::Epoll(Arc::downgrade(self)));
        f.ops.queues(f, &mut |q| q.add(&w));
        *self.waiter.lock() = Some(w);
    }
    fn leave(&self, f: &File) {
        let w = self.waiter.lock().take();
        if let Some(w) = w {
            f.ops.queues(f, &mut |q| q.remove(&w));
        }
    }
}
impl Epoll {
    fn call(self: Arc<Self>) {
        if self.called.replace(true) {
            return;
        }
        CALLED.lock().push_back(self);
        if CALLING.replace(true) {
            return;
        }
        loop {
            let Some(e) = CALLED.lock().pop_front() else { break };
            e.called.set(false);
            e.q.wake();
        }
        CALLING.set(false);
    }
    /// Is there something to report? Goes through epolls that wait for epolls,
    /// each of them once.
    fn any(self: &Arc<Self>) -> bool {
        let mut seen = BTreeSet::new();
        let mut next = Vec::from([self.clone()]);
        while let Some(e) = next.pop() {
            let l: Vec<Arc<Item>> = e.ready.lock().iter().cloned().collect();
            for i in l {
                let Some(f) = i.file.upgrade() else { continue };
                match get(&f) {
                    Ok(x) if i.events.get() & (POLLIN | POLLRDNORM) != 0 && seen.insert(Arc::as_ptr(x)) => next.push(x.clone()),
                    Ok(_) => {}
                    Err(_) if i.now() != 0 => return true,
                    Err(_) => {}
                }
            }
        }
        false
    }
    /// Called when a watched file is closed for good.
    pub fn forget(&self, f: &File) {
        let gone: Vec<Arc<Item>> = {
            let mut l = self.l.lock();
            let keys: Vec<(u64, i32)> = l.items.range((f.id, i32::MIN)..=(f.id, i32::MAX)).map(|(k, _)| *k).collect();
            keys.iter().filter_map(|k| l.items.remove(k)).collect()
        };
        for i in gone {
            i.detach(f);
        }
    }
    fn collect(&self, max: usize) -> Vec<(u32, u64)> {
        let mut out = Vec::new();
        let mut again = Vec::new();
        let count = self.ready.lock().len();
        for _ in 0..count {
            if out.len() >= max {
                break;
            }
            let Some(i) = self.ready.lock().pop_front() else { break };
            i.listed.set(false);
            let ev = i.now();
            if ev == 0 {
                continue;
            }
            out.push((ev, i.data.get()));
            let e = i.events.get();
            if e & ONCE != 0 {
                i.events.set(e & SPECIAL);
            } else if e & EDGE == 0 {
                again.push(i);
            }
        }
        for i in again {
            if !i.listed.replace(true) {
                self.ready.lock().push_back(i);
            }
        }
        out
    }
}
pub fn create(flags: u32) -> Arc<File> {
    let e = Arc::new(Epoll { l: Default::default(), ready: Mutex::new(VecDeque::new()), q: WaitQueue::new(), called: Var::new(false) });
    anon_file(Arc::new(Front(e)), "eventpoll", flags | O_RDWR)
}
fn get(f: &File) -> Res<&Arc<Epoll>> {
    f.ops.any().downcast_ref::<Front>().map(|f| &f.0).ok_or(EINVAL)
}
/// Does `e` wait for `target`, directly or through others?
fn contains(e: &Arc<Epoll>, target: &Arc<Epoll>) -> bool {
    let mut seen = BTreeSet::new();
    let mut next = Vec::from([e.clone()]);
    while let Some(e) = next.pop() {
        if Arc::ptr_eq(&e, target) {
            return true;
        }
        for f in e.l.lock().items.values().filter_map(|i| i.file.upgrade()) {
            if let Ok(x) = get(&f) {
                if seen.insert(Arc::as_ptr(x)) {
                    next.push(x.clone());
                }
            }
        }
    }
    false
}
/// Does something that may give the file other queues, as connecting does: those
/// who watch it hear of it through the new ones from then on.
pub fn moving<T>(f: &File, change: impl FnOnce() -> T) -> T {
    let watchers: Vec<Arc<Epoll>> = f.watchers.lock().iter().filter_map(|e| e.upgrade()).collect();
    let of = |e: &Arc<Epoll>| -> Vec<Arc<Item>> { e.l.lock().items.range((f.id, i32::MIN)..=(f.id, i32::MAX)).map(|(_, i)| i.clone()).collect() };
    watchers.iter().flat_map(of).for_each(|i| i.leave(f));
    let r = change();
    // Asked again: others may have come or gone while it slept.
    let watchers: Vec<Arc<Epoll>> = f.watchers.lock().iter().filter_map(|e| e.upgrade()).collect();
    for i in watchers.iter().flat_map(of) {
        i.leave(f);
        i.attach(f);
        if i.now() != 0 {
            i.ready();
        }
    }
    r
}
pub fn control(ep: &Arc<File>, op: i32, fd: i32, f: &Arc<File>, event: Option<(u32, u64)>) -> Res {
    let e = get(ep)?;
    if Arc::ptr_eq(ep, f) {
        return Err(EINVAL);
    }
    if !f.ops.pollable() {
        return Err(EPERM);
    }
    let key = (f.id, fd);
    let old = e.l.lock().items.get(&key).cloned();
    match op {
        1 => {
            if old.is_some() {
                return Err(EEXIST);
            }
            if let Ok(inner) = get(f) {
                if contains(inner, e) {
                    return Err(ELOOP);
                }
            }
            let (events, data) = event.ok_or(EFAULT)?;
            let i = Arc::new(Item {
                epoll: Arc::downgrade(e),
                file: Arc::downgrade(f),
                events: Var::new(events),
                data: Var::new(data),
                listed: Var::new(false),
                waiter: Mutex::new(None),
            });
            i.attach(f);
            e.l.lock().items.insert(key, i.clone());
            {
                let mut ws = f.watchers.lock();
                if !ws.iter().any(|w| core::ptr::eq(w.as_ptr(), Arc::as_ptr(e))) {
                    ws.push(Arc::downgrade(e));
                }
            }
            if i.now() != 0 {
                i.ready();
            }
        }
        2 => {
            let i = old.ok_or(ENOENT)?;
            e.l.lock().items.remove(&key);
            i.detach(f);
        }
        3 => {
            let i = old.ok_or(ENOENT)?;
            let (events, data) = event.ok_or(EFAULT)?;
            i.events.set(events);
            i.data.set(data);
            if i.now() != 0 {
                i.ready();
            }
        }
        _ => return Err(EINVAL),
    }
    Ok(0)
}
pub fn wait(ep: &File, max: usize, deadline: Option<u64>) -> Res<Vec<(u32, u64)>> {
    let e = get(ep)?;
    let r = wait::until(
        |a| a(&e.q),
        deadline,
        || {
            let v = e.collect(max);
            (!v.is_empty()).then_some(v)
        },
    );
    match r {
        Err(ETIMEDOUT) => Ok(Vec::new()),
        Err(ERESTART) => Err(EINTR),
        r => r,
    }
}
impl Ops for Front {
    fn poll(&self, _: &File) -> u32 {
        if self.0.any() {
            POLLIN | POLLRDNORM
        } else {
            0
        }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.0.q);
    }
    fn close(&self, _: &File) {
        let items = core::mem::take(&mut self.0.l.lock().items);
        self.0.ready.lock().clear();
        for i in items.into_values() {
            if let Some(f) = i.file.upgrade() {
                i.detach(&f);
            }
        }
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
