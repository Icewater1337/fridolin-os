//! epoll: waiting for many files at once.
use super::file::*;
use super::*;
use crate::wait::{self, WaitQueue, Waiter};
use alloc::collections::VecDeque;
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
}
struct Front(Arc<Epoll>);
impl Item {
    /// The file says something may have changed.
    pub fn ready(self: &Arc<Self>) {
        if self.events.get() & !SPECIAL == 0 || self.listed.get() {
            // Already listed: waiters still need to hear of a new edge.
            if self.listed.get() {
                if let Some(e) = self.epoll.upgrade() {
                    e.q.wake();
                }
            }
            return;
        }
        if let Some(e) = self.epoll.upgrade() {
            self.listed.set(true);
            e.ready.lock().push_back(self.clone());
            e.q.wake();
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
        let w = self.waiter.lock().take();
        if let Some(w) = w {
            f.ops.queues(f, &mut |q| q.remove(&w));
        }
        self.events.set(0);
    }
}
impl Epoll {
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
    let e = Arc::new(Epoll { l: Default::default(), ready: Mutex::new(VecDeque::new()), q: WaitQueue::new() });
    anon_file(Arc::new(Front(e)), "eventpoll", flags | O_RDWR)
}
fn get(f: &File) -> Res<&Arc<Epoll>> {
    f.ops.any().downcast_ref::<Front>().map(|f| &f.0).ok_or(EINVAL)
}
fn contains(e: &Arc<Epoll>, target: &Arc<Epoll>, depth: usize) -> bool {
    if Arc::ptr_eq(e, target) || depth > 5 {
        return true;
    }
    let items: Vec<Arc<Item>> = e.l.lock().items.values().cloned().collect();
    items.iter().any(|i| i.file.upgrade().is_some_and(|f| get(&f).is_ok_and(|x| contains(x, target, depth + 1))))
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
                if contains(inner, e, 0) {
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
            let w = Arc::new(Waiter::Epoll(Arc::downgrade(&i)));
            f.ops.queues(f, &mut |q| q.add(&w));
            *i.waiter.lock() = Some(w);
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
        let l: Vec<Arc<Item>> = self.0.ready.lock().iter().cloned().collect();
        if l.iter().any(|i| i.now() != 0) {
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
