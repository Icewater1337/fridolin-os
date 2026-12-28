//! inotify: news about files and folders.
use super::file::*;
use super::*;
use crate::mm::user;
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;
use alloc::sync::Weak;

pub const ACCESS: u32 = 1;
pub const MODIFY: u32 = 2;
pub const ATTRIB: u32 = 4;
pub const CLOSE_WRITE: u32 = 8;
pub const CLOSE_NOWRITE: u32 = 0x10;
pub const OPEN: u32 = 0x20;
pub const MOVED_FROM: u32 = 0x40;
pub const MOVED_TO: u32 = 0x80;
pub const CREATE: u32 = 0x100;
pub const DELETE: u32 = 0x200;
pub const DELETE_SELF: u32 = 0x400;
pub const MOVE_SELF: u32 = 0x800;
const OVERFLOW: u32 = 0x4000;
const IGNORED: u32 = 0x8000;
const ONLYDIR: u32 = 0x0100_0000;
pub const DONT_FOLLOW: u32 = 0x0200_0000;
const MASK_CREATE: u32 = 0x1000_0000;
const MASK_ADD: u32 = 0x2000_0000;
const ISDIR: u32 = 0x4000_0000;
const ONESHOT: u32 = 0x8000_0000;
const ALL: u32 = 0xfff;

struct Watch {
    who: Weak<Inotify>,
    wd: i32,
    mask: u32,
}
struct Event {
    wd: i32,
    mask: u32,
    cookie: u32,
    name: Name,
}
struct State {
    next: i32,
    watches: BTreeMap<i32, Arc<dyn Inode>>, // keeps the inode, so its address stays its name
    events: VecDeque<Event>,
}
struct Inotify {
    s: Mutex<State>,
    q: WaitQueue,
}
struct Front(Arc<Inotify>);
static WATCHES: Mutex<BTreeMap<usize, Vec<Watch>>> = Mutex::new(BTreeMap::new());
static COOKIE: Global<u32> = Global::new(0);

fn key(i: &Arc<dyn Inode>) -> usize {
    Arc::as_ptr(i) as *const u8 as usize
}
pub fn cookie() -> u32 {
    *COOKIE.get() += 1;
    *COOKIE.get()
}
fn send(i: &Arc<dyn Inode>, mask: u32, name: &[u8], cookie: u32) {
    let hits: Vec<(Arc<Inotify>, i32, bool)> = {
        let w = WATCHES.lock();
        let Some(l) = w.get(&key(i)) else { return };
        l.iter().filter(|w| w.mask & mask & ALL != 0).filter_map(|w| Some((w.who.upgrade()?, w.wd, w.mask & ONESHOT != 0))).collect()
    };
    for (n, wd, once) in hits {
        {
            let mut s = n.s.lock();
            let same = s.events.back().is_some_and(|e| e.wd == wd && e.mask == mask && e.cookie == cookie && e.name == name);
            if !same {
                if s.events.len() >= 16384 {
                    s.events.push_back(Event { wd: -1, mask: OVERFLOW, cookie: 0, name: Vec::new() });
                } else {
                    s.events.push_back(Event { wd, mask, cookie, name: name.to_vec() });
                }
            }
        }
        if once || mask & DELETE_SELF != 0 {
            drop_watch(&n, wd);
        }
        n.q.wake();
    }
}
/// Something happened to `name` in a folder.
pub fn event(dir: &Arc<Dentry>, mask: u32, name: &[u8], is_dir: bool, cookie: u32) {
    if WATCHES.lock().is_empty() {
        return;
    }
    send(&dir.inode, mask | if is_dir { ISDIR } else { 0 }, name, cookie);
}
/// Something happened to the thing itself.
pub fn inode_event(i: &Arc<dyn Inode>, mask: u32) {
    if WATCHES.lock().is_empty() {
        return;
    }
    send(i, mask, b"", 0);
}
/// For the file itself and, by name, for its folder.
pub fn dentry_event(d: &Arc<Dentry>, mask: u32) {
    if WATCHES.lock().is_empty() {
        return;
    }
    let dir = if d.is_dir() { ISDIR } else { 0 };
    send(&d.inode, mask | dir, b"", 0);
    let (p, n) = {
        let g = d.place.lock();
        (g.0.clone(), g.1.clone())
    };
    if let (Some(p), false) = (p, d.gone.get()) {
        send(&p.inode, mask | dir, &n, 0);
    }
}
pub fn file_event(f: &File, mask: u32) {
    if WATCHES.lock().is_empty() {
        return;
    }
    dentry_event(&f.dentry, mask);
}

pub fn create(flags: u32) -> Arc<File> {
    let n = Arc::new(Inotify { s: Mutex::new(State { next: 1, watches: BTreeMap::new(), events: VecDeque::new() }), q: WaitQueue::new() });
    anon_file(Arc::new(Front(n)), "inotify", flags)
}
fn get(f: &File) -> Res<&Arc<Inotify>> {
    f.ops.any().downcast_ref::<Front>().map(|f| &f.0).ok_or(EINVAL)
}
pub fn add(f: &File, d: &Arc<Dentry>, mask: u32) -> Res {
    let n = get(f)?;
    if mask & ALL == 0 {
        return Err(EINVAL);
    }
    if mask & ONLYDIR != 0 && !d.is_dir() {
        return Err(ENOTDIR);
    }
    let mut w = WATCHES.lock();
    let l = w.entry(key(&d.inode)).or_default();
    if let Some(x) = l.iter_mut().find(|x| core::ptr::eq(x.who.as_ptr(), Arc::as_ptr(n))) {
        if mask & MASK_CREATE != 0 {
            return Err(EEXIST);
        }
        x.mask = if mask & MASK_ADD != 0 { x.mask | mask & (ALL | ONESHOT) } else { mask & (ALL | ONESHOT) };
        return Ok(x.wd as usize);
    }
    let mut s = n.s.lock();
    let wd = s.next;
    s.next += 1;
    s.watches.insert(wd, d.inode.clone());
    l.push(Watch { who: Arc::downgrade(n), wd, mask: mask & (ALL | ONESHOT) });
    Ok(wd as usize)
}
fn drop_watch(n: &Arc<Inotify>, wd: i32) -> bool {
    let Some(i) = n.s.lock().watches.remove(&wd) else { return false };
    let mut w = WATCHES.lock();
    if let Some(l) = w.get_mut(&key(&i)) {
        l.retain(|x| !(x.wd == wd && core::ptr::eq(x.who.as_ptr(), Arc::as_ptr(n))));
        if l.is_empty() {
            w.remove(&key(&i));
        }
    }
    drop(w);
    n.s.lock().events.push_back(Event { wd, mask: IGNORED, cookie: 0, name: Vec::new() });
    true
}
pub fn remove(f: &File, wd: i32) -> Res {
    let n = get(f)?;
    if !drop_watch(n, wd) {
        return Err(EINVAL);
    }
    n.q.wake();
    Ok(0)
}
fn padded(name: &[u8]) -> usize {
    if name.is_empty() {
        0
    } else {
        (name.len() + 1).next_multiple_of(16)
    }
}
impl Ops for Front {
    fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        let n = &self.0;
        wait::retry(f.nonblock(), |a| a(&n.q), || {
            let mut out = Vec::new();
            let mut s = n.s.lock();
            if s.events.is_empty() {
                return Err(EAGAIN);
            }
            let mut n = 0;
            for e in s.events.iter() {
                let pad = padded(&e.name);
                if out.len() + 16 + pad > buf.left() {
                    break;
                }
                out.extend_from_slice(&e.wd.to_le_bytes());
                out.extend_from_slice(&e.mask.to_le_bytes());
                out.extend_from_slice(&e.cookie.to_le_bytes());
                out.extend_from_slice(&(pad as u32).to_le_bytes());
                out.extend_from_slice(&e.name);
                out.resize(out.len() + pad - e.name.len(), 0);
                n += 1;
            }
            if out.is_empty() {
                return Err(EINVAL);
            }
            let k = buf.put(&out)?;
            s.events.drain(..n);
            Ok(k)
        })
    }
    fn poll(&self, _: &File) -> u32 {
        if self.0.s.lock().events.is_empty() {
            0
        } else {
            POLLIN | POLLRDNORM
        }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.0.q);
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        if cmd != 0x541b {
            return Err(ENOTTY);
        }
        let n: usize = self.0.s.lock().events.iter().map(|e| 16 + padded(&e.name)).sum();
        user::put(arg, n as i32)?;
        Ok(0)
    }
    fn close(&self, _: &File) {
        let all: Vec<i32> = self.0.s.lock().watches.keys().copied().collect();
        for wd in all {
            drop_watch(&self.0, wd);
        }
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
