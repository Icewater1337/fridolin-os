//! Shared memory by numbers and keys, the older way ("System V"): shmget(2), shmop(2),
//! shmctl(2). PostgreSQL asks it whether somebody still uses its files. Each cell has
//! its own, and those outside have theirs. A piece is a file without a name, and being
//! attached to it is an ordinary mapping: how many there are is counted when asked.
use super::*;
use crate::cell;
use crate::fs::{self, ram::Ram, Spot};
use crate::mm::space::{Back, MapRequest, Space, Tag, R, W, X};
use crate::arch::USER_TOP;
use crate::mm::{page_up, PAGE};
use crate::proc;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

struct Piece {
    key: i32, // 0: nobody finds it by a key
    size: usize,
    spot: Spot,
    mode: u32,
    /// Whose it is, and who made it.
    own: (u32, u32),
    made: (u32, u32),
    attached: i64,
    detached: i64,
    changed: i64,
    maker: i32,
    last: i32,
    /// It goes when nobody is attached any more.
    going: bool,
}
/// By cell and number.
static ALL: Mutex<BTreeMap<(u16, i32), Piece>> = Mutex::new(BTreeMap::new());
static GOING: Var<usize> = Var::new(0);
/// So many a cell can have.
pub const MOST: usize = 4096;

fn seconds() -> i64 {
    time::real() / 1_000_000_000
}
fn spaces(of: u16) -> Vec<Arc<Space>> {
    let mut l: Vec<Arc<Space>> = Vec::new();
    for p in proc::every() {
        if p.cell_id() == of {
            let s = p.threads.lock().iter().find_map(|t| t.space());
            l.extend(s.filter(|s| !l.iter().any(|x| x.id == s.id)));
        }
    }
    l
}
/// Where a piece begins in this space, each time it is there.
fn places(s: &Space, of: &Spot) -> Vec<usize> {
    let i = s.inner.lock();
    let mut l: Vec<usize> = i.areas.iter().filter_map(|(at, a)| a.back.as_ref().filter(|b| b.spot == *of).map(|b| at - b.off as usize)).collect();
    l.dedup();
    l
}
fn uses(of: u16, spot: &Spot) -> usize {
    spaces(of).iter().map(|s| places(s, spot).len()).sum()
}
/// Those that shall go and that nobody uses any more go.
pub fn tidy() {
    if GOING.get() == 0 {
        return;
    }
    let l: Vec<((u16, i32), Spot)> = ALL.lock().iter().filter(|(_, p)| p.going).map(|(k, p)| (*k, p.spot.clone())).collect();
    for (k, spot) in l {
        if uses(k.0, &spot) == 0 {
            let old = ALL.lock().remove(&k);
            GOING.set(GOING.get() - old.is_some() as usize);
        }
    }
}
/// A cell ended.
pub fn cell_over(id: u16) {
    loop {
        let old = {
            let mut l = ALL.lock();
            let k = l.range((id, i32::MIN)..=(id, i32::MAX)).next().map(|(k, _)| *k);
            k.and_then(|k| l.remove(&k))
        };
        let Some(p) = old else { return };
        GOING.set(GOING.get() - p.going as usize);
    }
}
impl Piece {
    /// May the caller do that, 4 read and 2 write?
    fn check(&self, want: u32) -> Res<()> {
        let c = proc::cred();
        let bits = if c.euid == self.own.0 || c.euid == self.made.0 {
            self.mode >> 6
        } else if [self.own.1, self.made.1].iter().any(|g| c.egid == *g || c.groups.contains(g)) {
            self.mode >> 3
        } else {
            self.mode
        };
        if want & !bits & 6 == 0 || c.has(cap::IPC_OWNER) || c.has_over(cap::DAC_OVERRIDE, self.own.0, self.own.1) {
            Ok(())
        } else {
            Err(EACCES)
        }
    }
    fn check_owner(&self) -> Res<()> {
        let c = proc::cred();
        if c.euid == self.own.0 || c.euid == self.made.0 || c.has(cap::SYS_ADMIN) || c.has_over(cap::DAC_OVERRIDE, self.own.0, self.own.1) {
            Ok(())
        } else {
            Err(EPERM)
        }
    }
}
pub fn get(key: i32, size: usize, flags: u32) -> Res {
    tidy();
    let here = cell::here();
    let mut l = ALL.lock();
    let mine = || l.range((here, i32::MIN)..=(here, i32::MAX));
    if key != 0 {
        if let Some((k, p)) = mine().find(|(_, p)| p.key == key) {
            if flags & 0o3000 == 0o3000 {
                return Err(EEXIST);
            }
            if size > p.size {
                return Err(EINVAL);
            }
            p.check((flags >> 6 | flags >> 3 | flags) & 6)?;
            return Ok(k.1 as usize);
        }
        if flags & 0o1000 == 0 {
            return Err(ENOENT);
        }
    }
    if size == 0 || size > USER_TOP {
        return Err(EINVAL);
    }
    if mine().count() >= MOST {
        return Err(ENOSPC);
    }
    // Numbers are not used again soon: an old one shall not mean something new.
    static NEXT: Var<i32> = Var::new(0);
    let id = loop {
        NEXT.set(NEXT.get().checked_add(1).unwrap_or(0));
        if !l.contains_key(&(here, NEXT.get())) {
            break NEXT.get();
        }
    };
    let c = proc::cred();
    let spot = fs::label(Ram::nameless(page_up(size) as u64), alloc::format!("/SYSV{key:08x} (deleted)"));
    let own = (c.euid, c.egid);
    l.insert((here, id), Piece { key, size, spot, mode: flags & 0o777, own, made: own, attached: 0, detached: 0, changed: seconds(), maker: sched::current().proc.pid, last: 0, going: false });
    Ok(id as usize)
}
pub fn attach(id: i32, addr: usize, flags: u32) -> Res {
    let (spot, size) = {
        let l = ALL.lock();
        let p = l.get(&(cell::here(), id)).ok_or(EINVAL)?;
        p.check(if flags & 0o10000 != 0 { 4 } else { 6 })?;
        (p.spot.clone(), page_up(p.size))
    };
    let at = match addr % PAGE {
        0 => addr,
        n if flags & 0o20000 != 0 => addr - n,
        _ => return Err(EINVAL),
    };
    if addr == 0 && flags & 0o40000 != 0 || addr != 0 && at == 0 {
        return Err(EINVAL);
    }
    super::memory::room(size)?;
    let ro = flags & 0o10000 != 0;
    let s = sched::current().space().ok_or(EINVAL)?;
    let prot = R | if ro { 0 } else { W } | if flags & 0o100000 != 0 { X } else { 0 };
    let r = s.map(MapRequest {
        addr: at,
        len: size,
        prot,
        shared: true,
        fixed: at != 0,
        no_replace: flags & 0o40000 == 0,
        low: false,
        back: Some(Back { spot, off: 0, ro }),
        tag: Tag::None,
    });
    let r = r.map_err(|e| if e == EEXIST { EINVAL } else { e })?;
    if let Some(p) = ALL.lock().get_mut(&(cell::here(), id)) {
        (p.attached, p.last) = (seconds(), sched::current().proc.pid);
    }
    Ok(r)
}
pub fn detach(addr: usize) -> Res {
    let s = sched::current().space().ok_or(EINVAL)?;
    let spot = s.inner.lock().area_at(addr).and_then(|(_, a)| a.back.as_ref().map(|b| b.spot.clone())).ok_or(EINVAL)?;
    let k = ALL.lock().iter().find(|(k, p)| k.0 == cell::here() && p.spot == spot).map(|(k, _)| *k).ok_or(EINVAL)?;
    // All that is left of it, which may have holes by now.
    let parts: Vec<(usize, usize)> = {
        let i = s.inner.lock();
        i.areas.iter().filter(|(at, a)| a.back.as_ref().is_some_and(|b| b.spot == spot && addr + b.off as usize == **at)).map(|(at, a)| (*at, a.end - at)).collect()
    };
    if parts.first().is_none_or(|p| p.0 != addr) {
        return Err(EINVAL);
    }
    for (at, len) in parts {
        s.unmap(at, len)?;
    }
    if let Some(p) = ALL.lock().get_mut(&k) {
        (p.detached, p.last) = (seconds(), sched::current().proc.pid);
    }
    drop(spot);
    tidy();
    Ok(0)
}
pub fn control(id: i32, what: u32, at: usize) -> Res {
    tidy();
    let here = cell::here();
    match what & !0x100 {
        0 => {
            {
                let mut l = ALL.lock();
                let p = l.get_mut(&(here, id)).ok_or(EINVAL)?;
                p.check_owner()?;
                GOING.set(GOING.get() + !p.going as usize);
                (p.going, p.key) = (true, 0);
            }
            tidy();
            Ok(0)
        }
        1 => {
            let [uid, gid] = user::get::<[u32; 2]>(at.wrapping_add(4))?;
            let mode: u32 = user::get(at.wrapping_add(20))?;
            let own = (cell::real_uid(uid)?, cell::real_gid(gid)?);
            let mut l = ALL.lock();
            let p = l.get_mut(&(here, id)).ok_or(EINVAL)?;
            p.check_owner()?;
            (p.own, p.mode, p.changed) = (own, mode & 0o777, seconds());
            Ok(0)
        }
        2 => {
            let (spot, mut words) = {
                let l = ALL.lock();
                let p = l.get(&(here, id)).ok_or(EINVAL)?;
                p.check(4)?;
                let pair = |a: u32, b: u32| a as u64 | (b as u64) << 32;
                let mode = p.mode | if p.going { 0o1000 } else { 0 };
                let w = [
                    pair(p.key as u32, cell::uid(p.own.0)), pair(cell::gid(p.own.1), cell::uid(p.made.0)), pair(cell::gid(p.made.1), mode), 0, 0, 0,
                    p.size as u64, p.attached as u64, p.detached as u64, p.changed as u64, pair(cell::seen(p.maker) as u32, cell::seen(p.last) as u32), 0, 0, 0,
                ];
                (p.spot.clone(), w)
            };
            words[11] = uses(here, &spot) as u64;
            user::put(at, words)?;
            Ok(0)
        }
        // How much there can be at most.
        3 => {
            user::put(at, [USER_TOP as u64, 1, MOST as u64, MOST as u64, (USER_TOP / PAGE) as u64, 0, 0, 0, 0])?;
            let l = ALL.lock();
            Ok(l.range((here, i32::MIN)..=(here, i32::MAX)).count().saturating_sub(1))
        }
        // Nothing is ever written out to a disk.
        11 | 12 => ALL.lock().get(&(here, id)).ok_or(EINVAL)?.check_owner().map(|_| 0),
        _ => Err(EINVAL),
    }
}
