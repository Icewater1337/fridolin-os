//! Calls about the address space.
use super::*;
use crate::fs::{self, ram::Ram};
use crate::mm::space::{Back, MapRequest, Tag, R, W};
use crate::mm::{page_up, PAGE};

/// Does the process stay within its limit with this much more?
pub fn room(more: usize) -> Res<()> {
    let limit = crate::proc::limit(9);
    if limit == u64::MAX {
        return Ok(());
    }
    let s = sched::current().space().ok_or(EINVAL)?;
    let has = s.inner.lock().mapped_bytes();
    if has.saturating_add(more) as u64 > limit {
        return Err(ENOMEM);
    }
    Ok(())
}
pub fn brk(to: usize) -> Res {
    let s = sched::current().space().ok_or(EINVAL)?;
    let now = s.inner.lock().brk;
    if to > now && room(to - now).is_err() {
        return Ok(now);
    }
    Ok(s.set_brk(to))
}
pub fn mmap(a: [usize; 6]) -> Res {
    let [addr, len, prot, flags, fd, off] = a;
    let shared = match flags & 0xf {
        1 | 3 => true,
        2 => false,
        _ => return Err(EINVAL),
    };
    if len == 0 || off % PAGE != 0 {
        return Err(EINVAL);
    }
    if off > i64::MAX as usize - len.min(i64::MAX as usize) {
        return Err(EOVERFLOW);
    }
    let prot = (prot & 7) as u8;
    room(len)?;
    let back = if flags & 0x20 != 0 {
        if shared {
            // Memory shared with children: a file without a name.
            let d = fs::label(Ram::nameless(page_up(len) as u64), String::from("/dev/zero (deleted)"));
            Some(Back { spot: d, off: 0, ro: false })
        } else {
            None
        }
    } else {
        let f = file(fd)?;
        f.can_read().map_err(|_| EACCES)?;
        if shared && prot & W != 0 && f.can_write().is_err() {
            return Err(EACCES);
        }
        let spot = f.ops.map(&f)?;
        let ro = f.can_write().is_err();
        if let Some(s) = spot.as_ref().filter(|_| shared && !ro) {
            s.inode.written_soon()?;
        }
        spot.map(|spot| Back { spot, off: off as u64, ro })
    };
    let s = sched::current().space().ok_or(EINVAL)?;
    let at = s.map(MapRequest {
        addr,
        len,
        prot,
        shared: shared && back.is_some(),
        fixed: flags & 0x10_0010 != 0,
        no_replace: flags & 0x10_0000 != 0,
        low: flags & 0x40 != 0 && cfg!(target_arch = "x86_64"),
        back,
        tag: Tag::None,
    })?;
    if flags & 0x8000 != 0 && prot != 0 {
        let _ = s.populate(at, len, if prot & W != 0 { W } else { R });
    }
    Ok(at)
}
pub fn madvise(addr: usize, len: usize, advice: i32) -> Res {
    let s = sched::current().space().ok_or(EINVAL)?;
    if addr % PAGE != 0 {
        return Err(EINVAL);
    }
    match advice {
        4 | 8 => s.discard(addr, len), // DONTNEED, FREE
        10 => s.mark(addr, len, |a| a.no_fork = true),
        11 => s.mark(addr, len, |a| a.no_fork = false),
        18 => s.mark(addr, len, |a| a.wipe = true),
        19 => s.mark(addr, len, |a| a.wipe = false),
        22 => s.populate(addr, len, R),
        23 => s.populate(addr, len, W),
        9 => {
            // REMOVE: a hole in shared memory.
            let r = {
                let i = s.inner.lock();
                let (start, a) = i.area_at(addr).ok_or(ENOMEM)?;
                a.back.as_ref().filter(|_| a.shared).map(|b| (b.spot.clone(), b.off + (addr - start) as u64))
            };
            let (d, off) = r.ok_or(EINVAL)?;
            d.inode.punch(off, page_up(len) as u64)?;
            Ok(0)
        }
        0..=3 | 12..=17 | 20 | 21 | 25 => Ok(0),
        _ => Err(EINVAL),
    }
}
pub fn mremap(a: [usize; 6]) -> Res {
    let flags = a[3];
    if flags & !3 != 0 {
        return Err(EINVAL);
    }
    let fixed = (flags & 2 != 0).then_some(a[4]);
    if fixed.is_some() && flags & 1 == 0 {
        return Err(EINVAL);
    }
    room(a[2].saturating_sub(a[1]))?;
    sched::current().space().ok_or(EINVAL)?.remap(a[0], a[1], a[2], flags & 1 != 0, fixed)
}
/// Is all of this range mapped?
pub fn mapped(addr: usize, len: usize) -> Res<()> {
    let s = sched::current().space().ok_or(EINVAL)?;
    let i = s.inner.lock();
    let end = addr.checked_add(page_up(len)).ok_or(ENOMEM)?;
    let mut at = addr;
    while at < end {
        at = i.area_at(at).ok_or(ENOMEM)?.1.end;
    }
    Ok(())
}
/// Waits until what was written to files through this range is safe.
pub fn msync(addr: usize, len: usize) -> Res {
    mapped(addr, len)?;
    let s = sched::current().space().ok_or(EINVAL)?;
    let end = addr + page_up(len);
    let mut at = addr;
    while at < end {
        let inode = {
            let i = s.inner.lock();
            let a = i.area_at(at).ok_or(ENOMEM)?.1;
            at = a.end;
            a.back.as_ref().filter(|_| a.shared).map(|b| b.spot.inode.clone())
        };
        if let Some(i) = inode {
            i.sync()?;
        }
    }
    Ok(0)
}
pub fn mincore(addr: usize, len: usize, out: usize) -> Res {
    if addr % PAGE != 0 {
        return Err(EINVAL);
    }
    user::check(addr, len).map_err(|_| ENOMEM)?;
    let s = sched::current().space().ok_or(EINVAL)?;
    for i in 0..len.div_ceil(PAGE) {
        let va = addr + i * PAGE;
        let v = {
            let i = s.inner.lock();
            i.area_at(va).ok_or(ENOMEM)?;
            i.pt.find(va).is_some_and(|e| arch::pte::present(*e)) as u8
        };
        user::put(out.wrapping_add(i), v)?;
    }
    Ok(0)
}
