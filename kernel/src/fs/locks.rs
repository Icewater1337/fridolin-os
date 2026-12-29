//! File locks: flock, and the byte ranges of fcntl.
use super::*;
use crate::wait::{self, WaitQueue};

#[derive(Clone, Copy, PartialEq)]
pub enum Owner {
    Flock(u64),
    Process(i32),
    File(u64),
}
#[derive(Clone)]
pub struct Lock {
    pub owner: Owner,
    pub write: bool,
    pub start: u64,
    pub end: u64, // inclusive
    pub pid: i32,
}
/// A file, and for those who can only read it the cell they are in: their locks
/// are among themselves, or they could stop those who write it.
type Key = (usize, u16);
type Held = (Arc<dyn Inode>, Vec<Lock>);
static LOCKS: Mutex<BTreeMap<Key, Held>> = Mutex::new(BTreeMap::new());
static CHANGED: WaitQueue = WaitQueue::new();

fn key(f: &File) -> Key {
    let m = &f.spot.mnt;
    (Arc::as_ptr(&f.spot.inode) as *const u8 as usize, if m.ro.get() { m.cell } else { 0 })
}
fn hits(a: &Lock, b: &Lock) -> bool {
    let kind = matches!(a.owner, Owner::Flock(_)) == matches!(b.owner, Owner::Flock(_));
    kind && a.owner != b.owner && (a.write || b.write) && a.start <= b.end && b.start <= a.end
}
/// So many pieces of one file may be locked: every lock is compared with all.
const MOST: usize = 8192;

/// The first lock in the way of `l`.
pub fn conflict(f: &File, l: &Lock) -> Option<Lock> {
    LOCKS.lock().get(&key(f))?.1.iter().find(|h| hits(h, l)).cloned()
}
/// Removes what this owner holds in the range.
fn clear(list: &mut Vec<Lock>, owner: Owner, start: u64, end: u64) {
    let old = core::mem::take(list);
    for h in old {
        if h.owner != owner || h.end < start || h.start > end {
            list.push(h);
            continue;
        }
        if h.start < start {
            list.push(Lock { end: start - 1, ..h.clone() });
        }
        if h.end > end {
            list.push(Lock { start: end + 1, ..h });
        }
    }
}
pub fn unlock(f: &File, owner: Owner, start: u64, end: u64) {
    let gone = {
        let mut all = LOCKS.lock();
        let Some(h) = all.get_mut(&key(f)) else { return };
        clear(&mut h.1, owner, start, end);
        if h.1.is_empty() {
            all.remove(&key(f))
        } else {
            None
        }
    };
    drop(gone);
    CHANGED.wake();
}
pub fn lock(f: &File, l: Lock, block: bool) -> Res {
    let attempt = || {
        if conflict(f, &l).is_some() {
            return None;
        }
        let mut all = LOCKS.lock();
        let h = all.entry(key(f)).or_insert_with(|| (f.spot.inode.clone(), Vec::new()));
        if h.1.len() >= MOST {
            return Some(Err(ENOLCK));
        }
        clear(&mut h.1, l.owner, l.start, l.end);
        h.1.push(l.clone());
        if let Owner::Process(_) = l.owner {
            crate::sched::current().proc.locks.set(true);
        }
        Some(Ok(0))
    };
    if let Some(r) = attempt() {
        CHANGED.wake(); // a write lock may have become a read lock
        return r;
    }
    if !block {
        return Err(EAGAIN);
    }
    wait::on(&CHANGED, attempt)?
}
/// An open file is gone, and with it its locks.
pub fn drop_file(f: &File) {
    if LOCKS.lock().get(&key(f)).is_some() {
        unlock(f, Owner::Flock(f.id), 0, u64::MAX);
        unlock(f, Owner::File(f.id), 0, u64::MAX);
    }
}
/// A process closed a file: its fcntl locks on it end, however often it is open.
pub fn closed(f: &File, pid: i32) {
    if LOCKS.lock().get(&key(f)).is_some() {
        unlock(f, Owner::Process(pid), 0, u64::MAX);
    }
}
pub fn drop_process(pid: i32) {
    let gone: Vec<Held> = {
        let mut all = LOCKS.lock();
        let mut empty = Vec::new();
        for (k, h) in all.iter_mut() {
            h.1.retain(|l| l.owner != Owner::Process(pid));
            if h.1.is_empty() {
                empty.push(*k);
            }
        }
        empty.iter().filter_map(|k| all.remove(k)).collect()
    };
    drop(gone);
    CHANGED.wake();
}
