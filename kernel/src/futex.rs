//! Futexes: how threads wait for a word in memory to change.
use crate::arch;
use crate::errno::*;
use crate::mm::user;
use crate::proc::Thread;
use crate::sched::{self, State};
use crate::sync::{Mutex, Var};
use crate::time;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;

/// Private words are named by address space and address, shared ones by file.
type Key = (u64, u64);
struct Sleeper {
    thread: Arc<Thread>,
    bits: u32,
    woken: Var<bool>,
    key: Var<Key>,
}
static TABLE: Mutex<BTreeMap<Key, VecDeque<Arc<Sleeper>>>> = Mutex::new(BTreeMap::new());

fn key(addr: usize, private: bool) -> Res<Key> {
    if addr % 4 != 0 {
        return Err(EINVAL);
    }
    user::check(addr, 4)?;
    let s = sched::current().space().ok_or(EFAULT)?;
    if !private {
        let i = s.inner.lock();
        let (start, a) = i.area_at(addr).ok_or(EFAULT)?;
        if a.shared {
            if let Some(b) = &a.back {
                let ino = Arc::as_ptr(&b.spot.inode) as *const u8 as u64;
                return Ok((ino, b.off + (addr - start) as u64));
            }
        }
    }
    Ok((s.id, addr as u64))
}
pub fn wait(addr: usize, private: bool, val: u32, bits: u32, deadline: Option<u64>) -> Res {
    if bits == 0 {
        return Err(EINVAL);
    }
    let k = key(addr, private)?;
    let me = sched::current();
    if arch::load_user(addr)? != val {
        return Err(EAGAIN);
    }
    let s = Arc::new(Sleeper { thread: sched::current_arc(), bits, woken: Var::new(false), key: Var::new(k) });
    TABLE.lock().entry(k).or_default().push_back(s.clone());
    let r = loop {
        me.state.set(State::Sleeping);
        if s.woken.get() {
            break Ok(0);
        }
        if deadline.is_some_and(|d| time::now() >= d) {
            break Err(ETIMEDOUT);
        }
        if me.interrupted() {
            break Err(ERESTART);
        }
        sched::block(deadline);
    };
    me.state.set(State::Running);
    if !s.woken.get() {
        let mut t = TABLE.lock();
        let k = s.key.get();
        if let Some(q) = t.get_mut(&k) {
            q.retain(|x| !Arc::ptr_eq(x, &s));
            if q.is_empty() {
                t.remove(&k);
            }
        }
    }
    r
}
fn wake_key(k: Key, count: usize, bits: u32) -> usize {
    let mut woken = alloc::vec::Vec::new();
    {
        let mut t = TABLE.lock();
        let Some(q) = t.get_mut(&k) else { return 0 };
        let mut i = 0;
        while i < q.len() && woken.len() < count {
            if q[i].bits & bits != 0 {
                woken.push(q.remove(i).unwrap());
            } else {
                i += 1;
            }
        }
        if q.is_empty() {
            t.remove(&k);
        }
    }
    for s in &woken {
        s.woken.set(true);
        sched::wake(&s.thread);
    }
    woken.len()
}
pub fn wake(addr: usize, private: bool, count: usize, bits: u32) -> Res {
    if bits == 0 {
        return Err(EINVAL);
    }
    Ok(wake_key(key(addr, private)?, count, bits))
}
pub fn requeue(addr: usize, to: usize, private: bool, wake: usize, mv: usize, cmp: Option<u32>) -> Res {
    let (a, b) = (key(addr, private)?, key(to, private)?);
    if let Some(c) = cmp {
        if arch::load_user(addr)? != c {
            return Err(EAGAIN);
        }
    }
    let n = wake_key(a, wake, u32::MAX);
    let mut moved = 0;
    if a != b {
        let mut t = TABLE.lock();
        while moved < mv {
            let Some(s) = t.get_mut(&a).and_then(|q| q.pop_front()) else { break };
            s.key.set(b);
            t.entry(b).or_default().push_back(s);
            moved += 1;
        }
        if t.get(&a).is_some_and(|q| q.is_empty()) {
            t.remove(&a);
        }
    }
    Ok(if cmp.is_some() { n + moved } else { n })
}
pub fn wake_op(addr: usize, to: usize, private: bool, n1: usize, n2: usize, op: u32) -> Res {
    let (a, b) = (key(addr, private)?, key(to, private)?);
    let (mut oparg, cmparg) = ((op >> 12 & 0xfff) as i32, (op & 0xfff) as i32);
    let sext = |v: i32| (v << 20) >> 20;
    oparg = sext(oparg);
    let cmparg = sext(cmparg);
    if op >> 28 & 8 != 0 {
        oparg = 1i32.wrapping_shl(oparg as u32);
    }
    let old = loop {
        let old = arch::load_user(to)? as i32;
        let new = match op >> 28 & 7 {
            0 => oparg,
            1 => old.wrapping_add(oparg),
            2 => old | oparg,
            3 => old & !oparg,
            4 => old ^ oparg,
            _ => return Err(ENOSYS),
        };
        if arch::cmpxchg_user(to, old as u32, new as u32)? == old as u32 {
            break old;
        }
    };
    let hit = match op >> 24 & 15 {
        0 => old == cmparg,
        1 => old != cmparg,
        2 => old < cmparg,
        3 => old <= cmparg,
        4 => old > cmparg,
        5 => old >= cmparg,
        _ => return Err(ENOSYS),
    };
    let mut n = wake_key(a, n1, u32::MAX);
    if hit {
        n += wake_key(b, n2, u32::MAX);
    }
    Ok(n)
}

/// A thread ends: locks it still holds are marked, and whoever waits for its
/// end is woken.
pub fn thread_ends(t: &Thread) {
    let tid = crate::cell::seen(t.tid.get()) as u32;
    let head = t.robust.replace(0);
    if head != 0 {
        let release = |entry: usize, off: isize, pending: bool| -> Res<()> {
            let addr = (entry & !1).wrapping_add_signed(off);
            if addr % 4 != 0 {
                return Err(EINVAL);
            }
            loop {
                let v = arch::load_user(addr)?;
                if v & 0x3fff_ffff != tid {
                    if pending && v == 0 {
                        let _ = wake(addr, false, 1, u32::MAX);
                    }
                    return Ok(());
                }
                if arch::cmpxchg_user(addr, v, v & 0x8000_0000 | 0x4000_0000)? == v {
                    if v & 0x8000_0000 != 0 {
                        let _ = wake(addr, false, 1, u32::MAX);
                    }
                    return Ok(());
                }
            }
        };
        let walk = || -> Res<()> {
            let [first, off, pending] = user::get::<[usize; 3]>(head)?;
            let mut e = first;
            for _ in 0..2048 {
                if e & !1 == head {
                    break;
                }
                let next = user::get::<usize>(e & !1);
                if e != pending {
                    release(e, off as isize, false)?;
                }
                e = next?;
            }
            if pending != 0 {
                release(pending, off as isize, true)?;
            }
            Ok(())
        };
        let _ = walk();
    }
    let c = t.clear_tid.replace(0);
    if c != 0 && t.space().is_some() && user::put(c, 0i32).is_ok() {
        let _ = wake(c, false, 1, u32::MAX);
    }
}
