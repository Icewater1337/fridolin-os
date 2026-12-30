//! The address space of a program: what is mapped where, and page faults.
//! Reserving costs nothing; memory is handed out on first touch.
use super::frame::{refs, Frame};
use super::pagetable::PageTable;
use super::{page_down, page_up, PAGE};
use crate::arch::{self, pte, USER_TOP};
use crate::errno::*;
use crate::fs::{Inode, Spot};
use crate::smp;
use crate::sync::{Global, Mutex, HELD};
use crate::wait::Turn;
use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

pub const R: u8 = 1;
pub const W: u8 = 2;
pub const X: u8 = 4;

#[derive(Clone)]
pub struct Back {
    pub spot: Spot,
    pub off: u64,
    /// Opened for reading only: a shared mapping never becomes writable.
    pub ro: bool,
}
#[derive(Clone, Copy, PartialEq)]
pub enum Tag {
    None,
    Heap,
    Stack,
    /// What a processor needs in every program.
    #[cfg_attr(target_arch = "x86_64", allow(dead_code))]
    Helpers,
}
#[derive(Clone)]
pub struct Area {
    pub end: usize,
    pub prot: u8,
    pub shared: bool,
    pub no_fork: bool,
    pub wipe: bool,
    pub tag: Tag,
    pub back: Option<Back>,
}
impl Area {
    pub fn anon(end: usize, prot: u8) -> Area {
        Area { end, prot, shared: false, no_fork: false, wipe: false, tag: Tag::None, back: None }
    }
    fn page_index(&self, start: usize, va: usize) -> u64 {
        (self.back.as_ref().map_or(0, |b| b.off) + (va - start) as u64) / PAGE as u64
    }
    /// Is this a file whose file system wants to know who writes to it?
    fn watched(&self) -> bool {
        self.shared && self.back.as_ref().is_some_and(|b| b.spot.inode.watched())
    }
    fn joins(&self, start: usize, next: &Area) -> bool {
        self.prot == next.prot
            && self.shared == next.shared
            && self.no_fork == next.no_fork
            && self.wipe == next.wipe
            && self.tag == next.tag
            && match (&self.back, &next.back) {
                (None, None) => true,
                (Some(a), Some(b)) => a.spot == b.spot && a.ro == b.ro && a.off + (self.end - start) as u64 == b.off,
                _ => false,
            }
    }
}
/// Where the program's own data lies, for /proc.
#[derive(Clone, Copy, Default)]
pub struct Layout {
    pub args: (usize, usize),
    pub env: (usize, usize),
    pub stack: usize,
    pub code: (usize, usize),
    pub data: (usize, usize),
}
pub struct Inner {
    id: u64,
    /// After `Fault::Absent`: what has to be brought in.
    missing: Option<(Arc<dyn Inode>, u64, bool)>,
    pub pt: PageTable,
    pub areas: BTreeMap<usize, Area>,
    pub brk_start: usize,
    pub brk: usize,
    pub map_top: usize,
    pub rss: usize,
    pub peak: usize,
    pub layout: Layout,
    pub auxv: Vec<u8>,
}
pub struct Space {
    pub id: u64,
    pub root: usize,
    pub inner: Mutex<Inner>,
    /// Of those who change what is mapped where. That may take several steps,
    /// with others in the kernel between them; faults are served all the time.
    turn: Turn,
}
/// So many pages, or areas, in one step: well below a millisecond.
const STEP: usize = 1024;
#[cfg(target_arch = "x86_64")]
const LARGE: usize = PAGE << 9;
/// Why a fault could not be served.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fault {
    NotMapped,
    Denied,
    PastEnd,
    NoMemory,
    /// It has to come from a disk first, and nobody can wait here.
    Absent,
}

static ALL: Mutex<BTreeMap<u64, Weak<Space>>> = Mutex::new(BTreeMap::new());
static NEXT: Global<u64> = Global::new(1);
static ZERO: Global<usize> = Global::new(0);
const AROUND: usize = 16;

pub fn init() {
    let z = Frame::zeroed().expect("memory");
    *ZERO.get() = z.into_raw();
}

impl Inner {
    pub fn area_at(&self, va: usize) -> Option<(usize, &Area)> {
        self.areas.range(..=va).next_back().filter(|(_, a)| a.end > va).map(|(s, a)| (*s, a))
    }
    fn overlaps(&self, start: usize, end: usize) -> bool {
        self.areas.range(..end).next_back().is_some_and(|(_, a)| a.end > start)
    }
    /// Cuts areas so that none crosses `va`.
    fn split(&mut self, va: usize) {
        let Some((s, a)) = self.area_at(va) else { return };
        if s == va {
            return;
        }
        let mut right = a.clone();
        if let Some(b) = &mut right.back {
            b.off += (va - s) as u64;
        }
        self.areas.get_mut(&s).unwrap().end = va;
        self.areas.insert(va, right);
    }
    fn insert(&mut self, mut start: usize, mut area: Area) {
        if let Some((s, p)) = self.areas.range(..start).next_back() {
            if p.end == start && p.joins(*s, &area) {
                let (s, p) = (*s, p.clone());
                self.areas.remove(&s);
                area = Area { end: area.end, ..p };
                start = s;
            }
        }
        if let Some(n) = self.areas.get(&area.end) {
            if area.joins(start, n) {
                let e = n.end;
                self.areas.remove(&area.end);
                area.end = e;
            }
        }
        self.areas.insert(start, area);
    }
    fn free_pages(&mut self, start: usize, end: usize) {
        let mut n = 0;
        let mut any = false;
        let zero = *ZERO.get();
        let root = self.pt.root;
        // While another processor runs this program, a page may be used again
        // only when that one has forgotten the old entry.
        let shared = crate::smp::others_use(root);
        let mut late: Vec<Frame> = Vec::new();
        self.pt.each(start, end, |_, e| {
            let pa = pte::addr(*e);
            *e = 0;
            any = true;
            if pa != zero {
                n += 1;
            }
            let f = unsafe { Frame::from_raw(pa) };
            if shared {
                late.push(f);
                if late.len() == 1024 {
                    arch::tlb_flush(root, start, end);
                    late.clear();
                }
            }
        });
        self.rss -= n;
        if any {
            arch::tlb_flush(root, start, end);
        }
        drop(late);
    }
    pub fn unmap(&mut self, start: usize, end: usize) {
        if !self.overlaps(start, end) {
            return;
        }
        self.split(start);
        self.split(end);
        let gone: Vec<usize> = self.areas.range(start..end).map(|(s, _)| *s).collect();
        for s in gone {
            let a = self.areas.remove(&s).unwrap();
            self.free_pages(s, a.end);
        }
    }
    /// The highest free gap below `top`.
    fn gap(&self, len: usize, top: usize) -> Res<usize> {
        let mut hi = top;
        for (s, a) in self.areas.range(..top).rev() {
            if a.end <= hi && hi - a.end >= len {
                return Ok(hi - len);
            }
            hi = hi.min(*s);
        }
        if hi >= len + 0x10000 {
            Ok(hi - len)
        } else {
            Err(ENOMEM)
        }
    }
    fn count(&mut self) {
        self.rss += 1;
        self.peak = self.peak.max(self.rss);
    }
    /// The entry for a page. New tables count like any other memory.
    fn entry(&mut self, va: usize) -> Result<&'static mut u64, Fault> {
        match self.pt.find(va) {
            None if !super::frame::enough(super::frame::payer()) => Err(Fault::NoMemory),
            None => self.pt.entry(va).ok_or(Fault::NoMemory),
            Some(e) => Ok(e),
        }
    }
    /// A page of a file, if it is in memory.
    fn page_of(&mut self, inode: &Arc<dyn Inode>, idx: u64, write: bool) -> Result<Frame, Fault> {
        inode.page(idx, write).map_err(|e| match e {
            ENOMEM => Fault::NoMemory,
            EAGAIN => {
                self.missing = Some((inode.clone(), idx, write));
                Fault::Absent
            }
            _ => Fault::PastEnd,
        })
    }
    /// The first write to a page of a watched file since it was last saved.
    fn write_watched(&mut self, start: usize, va: usize) -> Result<(), Fault> {
        let area = &self.areas[&start];
        let (prot, idx) = (area.prot, area.page_index(start, va));
        let inode = area.back.as_ref().unwrap().spot.inode.clone();
        let root = self.pt.root;
        let e = self.entry(va)?;
        if pte::present(*e) && pte::writable(*e) {
            arch::tlb_more(root, va);
            return Ok(());
        }
        let page = self.page_of(&inode, idx, true)?;
        inode.written(self.id, va, idx);
        if pte::present(*e) {
            let old = pte::addr(*e);
            *e = 0;
            arch::tlb_flush(root, va, va + PAGE);
            drop(unsafe { Frame::from_raw(old) });
        } else {
            self.count();
        }
        *e = pte::user(page.into_raw(), prot, true);
        arch::tlb_added();
        Ok(())
    }
    /// Serves one page. `want` is what the program tried to do there.
    fn fault(&mut self, va: usize, want: u8) -> Result<(), Fault> {
        let va = page_down(va);
        let Some((start, area)) = self.area_at(va) else { return Err(Fault::NotMapped) };
        if area.prot & want == 0 && !(want == R && area.prot != 0) {
            return Err(Fault::Denied);
        }
        let (prot, shared, end) = (area.prot, area.shared, area.end);
        let write = want == W;
        let watched = area.watched();
        if write && watched {
            return self.write_watched(start, va);
        }
        let e = self.entry(va)?;
        let area = &self.areas[&start];
        if pte::present(*e) {
            let pa = pte::addr(*e);
            let root = self.pt.root;
            if !write {
                *e = pte::user(pa, prot, pte::writable(*e));
                arch::tlb_more(root, va);
            } else if pte::writable(*e) {
                arch::tlb_more(root, va); // another thread was here first
            } else if shared || refs(pa) == 1 {
                *e = pte::user(pa, prot, true);
                arch::tlb_more(root, va);
            } else {
                let f = Frame::copy_of(pa).ok_or(Fault::NoMemory)?;
                if prot & X != 0 {
                    arch::sync_code(f.pa());
                }
                // No processor may see both pages at the same time.
                *e = 0;
                arch::tlb_flush(root, va, va + PAGE);
                *e = pte::user(f.into_raw(), prot, true);
                arch::tlb_added();
                drop(unsafe { Frame::from_raw(pa) });
                if pa == *ZERO.get() {
                    self.count();
                }
            }
            return Ok(());
        }
        let Some(back) = &area.back else {
            if write {
                *e = pte::user(Frame::zeroed().ok_or(Fault::NoMemory)?.into_raw(), prot, true);
                arch::tlb_added();
                self.count();
            } else {
                *e = pte::user(Frame::share(*ZERO.get()).into_raw(), prot, false);
                arch::tlb_added();
            }
            return Ok(());
        };
        let inode = back.spot.inode.clone();
        let idx = area.page_index(start, va);
        let page = self.page_of(&inode, idx, false)?;
        if write && !shared {
            let f = Frame::copy_of(page.pa()).ok_or(Fault::NoMemory)?;
            *e = pte::user(f.into_raw(), prot, true);
            arch::tlb_added();
            self.count();
            return Ok(());
        }
        if prot & X != 0 {
            arch::sync_code(page.pa());
        }
        *e = pte::user(page.into_raw(), prot, shared && prot & W != 0 && !watched);
        self.count();
        // Neighbours of a file page usually follow: map those that are there.
        if !shared {
            let lo = start.max(va & !(AROUND * PAGE - 1));
            let hi = end.min((va & !(AROUND * PAGE - 1)) + AROUND * PAGE);
            let mut v = lo;
            while v < hi {
                let Ok(e) = self.entry(v) else { break };
                if !pte::present(*e) {
                    let Some(p) = inode.cached_page(idx + (v as u64 / PAGE as u64) - (va as u64 / PAGE as u64)) else { break };
                    if prot & X != 0 {
                        arch::sync_code(p.pa());
                    }
                    *e = pte::user(p.into_raw(), prot, false);
                    self.count();
                }
                v += PAGE;
            }
        }
        arch::tlb_added();
        Ok(())
    }
    /// Fills the 2 MB around `va` with one piece, if they belong to the program alone
    /// and nothing is there yet. Returns the entry that would do for all of it.
    #[cfg(target_arch = "x86_64")]
    pub fn large(&mut self, va: usize) -> Option<u64> {
        let from = va & !(LARGE - 1);
        let (start, a) = self.area_at(va)?;
        let (end, prot) = (a.end, a.prot);
        if start > from || end < from + LARGE || a.back.is_some() || a.shared || prot & W == 0 || self.pt.reach(from, from + LARGE, 0) != from + LARGE {
            return None;
        }
        self.pt.entry(from)?;
        let pa = super::frame::large()?;
        for n in (0..LARGE).step_by(PAGE) {
            *self.pt.entry(from + n)? = pte::user(pa + n, prot, true);
        }
        arch::tlb_added();
        self.rss += LARGE / PAGE;
        self.peak = self.peak.max(self.rss);
        Some(pte::large(pte::user(pa, prot, true)))
    }
    pub fn mapped_bytes(&self) -> usize {
        self.areas.iter().map(|(s, a)| a.end - s).sum()
    }
}

pub struct MapRequest {
    pub addr: usize,
    pub len: usize,
    pub prot: u8,
    pub shared: bool,
    pub fixed: bool,
    pub no_replace: bool,
    pub low: bool,
    pub back: Option<Back>,
    pub tag: Tag,
}

impl Space {
    pub fn new() -> Res<Arc<Space>> {
        let pt = PageTable::new().ok_or(ENOMEM)?;
        let id = *NEXT.get();
        *NEXT.get() += 1;
        let s = Arc::new(Space {
            id,
            root: pt.root,
            turn: Turn::new(),
            inner: Mutex::new(Inner {
                id,
                missing: None,
                pt,
                areas: BTreeMap::new(),
                brk_start: 0,
                brk: 0,
                map_top: USER_TOP,
                rss: 0,
                peak: 0,
                layout: Layout::default(),
                auxv: Vec::new(),
            }),
        });
        ALL.lock().insert(id, Arc::downgrade(&s));
        Ok(s)
    }
    pub fn map(&self, r: MapRequest) -> Res<usize> {
        let len = page_up(r.len);
        if len == 0 {
            return Err(EINVAL);
        }
        if len > USER_TOP {
            return Err(ENOMEM);
        }
        let _turn = self.turn.take();
        if r.fixed {
            if r.addr % PAGE != 0 || r.addr > USER_TOP - len {
                return Err(if r.addr % PAGE != 0 { EINVAL } else { ENOMEM });
            }
            if r.no_replace && self.inner.lock().overlaps(r.addr, r.addr + len) {
                return Err(EEXIST);
            }
            self.thin_out(r.addr, r.addr + len);
        }
        let mut i = self.inner.lock();
        let start = if r.fixed {
            i.unmap(r.addr, r.addr + len);
            r.addr
        } else {
            let hint = page_up(r.addr);
            if hint >= 0x10000 && hint <= USER_TOP - len && !i.overlaps(hint, hint + len) {
                hint
            } else {
                let top = if r.low { 1 << 31 } else { i.map_top };
                i.gap(len, top)?
            }
        };
        i.insert(start, Area { end: start + len, prot: r.prot, shared: r.shared, no_fork: false, wipe: false, tag: r.tag, back: r.back });
        Ok(start)
    }
    pub fn unmap(&self, addr: usize, len: usize) -> Res {
        let len = page_up(len);
        if addr % PAGE != 0 || len == 0 || len > USER_TOP || addr > USER_TOP - len {
            return Err(EINVAL);
        }
        let _turn = self.turn.take();
        self.thin_out(addr, addr + len);
        self.inner.lock().unmap(addr, addr + len);
        Ok(0)
    }
    /// Before a range goes, or is replaced at one stroke: gives back its pages
    /// step by step, so that hardly anything is left to do then. Whoever still
    /// uses it meanwhile finds empty pages.
    fn thin_out(&self, start: usize, end: usize) {
        let mut at = start;
        while at < end {
            let mut i = self.inner.lock();
            let to = i.pt.reach(at, end, STEP);
            i.free_pages(at, to);
            drop(i);
            smp::rest();
            at = to;
        }
    }
    /// The end of the next step in a range.
    fn step(&self, at: usize, end: usize) -> usize {
        let i = self.inner.lock();
        let to = i.pt.reach(at, end, STEP);
        i.areas.range(at + 1..to).nth(STEP).map_or(to, |(s, _)| *s)
    }
    /// Runs `f` for the areas in a range, cut to its borders. ENOMEM if the
    /// range has holes; the areas before the hole are changed all the same.
    fn change(&self, addr: usize, len: usize, f: impl Fn(&mut Inner, usize, usize) -> Res<()>) -> Res {
        if addr % PAGE != 0 {
            return Err(EINVAL);
        }
        let len = page_up(len);
        if len == 0 {
            return Ok(0);
        }
        if len > USER_TOP || addr > USER_TOP - len {
            return Err(ENOMEM);
        }
        let _turn = self.turn.take();
        let (mut at, end) = (addr, addr + len);
        let mut whole = true;
        while at < end {
            let to = self.step(at, end);
            whole &= self.change_some(at, to, &f)?;
            smp::rest();
            at = to;
        }
        if whole { Ok(0) } else { Err(ENOMEM) }
    }
    /// One step of that. False: there were holes.
    fn change_some(&self, addr: usize, end: usize, f: &impl Fn(&mut Inner, usize, usize) -> Res<()>) -> Res<bool> {
        let mut i = self.inner.lock();
        i.split(addr);
        i.split(end);
        let parts: Vec<(usize, usize)> = i.areas.range(addr..end).map(|(s, a)| (*s, a.end)).collect();
        let mut at = addr;
        let mut hole = false;
        for (s, e) in parts {
            hole |= s != at;
            f(&mut i, s, e)?;
            at = e;
        }
        // Join what is equal again.
        let starts: Vec<usize> = i.areas.range(addr..=end).map(|(s, _)| *s).collect();
        for s in starts {
            if let Some(a) = i.areas.remove(&s) {
                i.insert(s, a);
            }
        }
        Ok(!hole && at == end)
    }
    pub fn protect(&self, addr: usize, len: usize, prot: u8) -> Res {
        self.change(addr, len, |i, s, e| {
            let a = i.areas.get_mut(&s).unwrap();
            if a.prot == prot {
                return Ok(());
            }
            if a.shared && prot & W != 0 && a.back.as_ref().is_some_and(|b| b.ro) {
                return Err(EACCES);
            }
            a.prot = prot;
            let (shared, watched) = (a.shared, a.watched());
            let zero = *ZERO.get();
            i.pt.each(s, e, |_, p| {
                let pa = pte::addr(*p);
                let w = prot & W != 0 && ((shared && (!watched || pte::writable(*p))) || (!shared && pa != zero && refs(pa) == 1));
                if prot & X != 0 {
                    arch::sync_code(pa);
                }
                *p = pte::user(pa, prot, w);
            });
            arch::tlb_flush(i.pt.root, s, e);
            Ok(())
        })
    }
    pub fn discard(&self, addr: usize, len: usize) -> Res {
        self.change(addr, len, |i, s, e| {
            i.free_pages(s, e);
            Ok(())
        })
    }
    pub fn mark(&self, addr: usize, len: usize, f: impl Fn(&mut Area)) -> Res {
        self.change(addr, len, |i, s, _| {
            f(i.areas.get_mut(&s).unwrap());
            Ok(())
        })
    }
    /// Serves a fault, and waits for the disk if it has to and can.
    pub fn fault(&self, va: usize, want: u8) -> Result<(), Fault> {
        let mut tries = 0;
        loop {
            let r = self.inner.lock().fault(va, want);
            let may_wait = *HELD.get() == 0;
            match r {
                Err(Fault::Absent) if may_wait => {
                    let Some((inode, idx, write)) = self.inner.lock().missing.take() else { continue };
                    inode.bring(idx, write).map_err(|e| if e == ENOMEM { Fault::NoMemory } else { Fault::PastEnd })?;
                }
                Err(Fault::NoMemory) if may_wait && tries < 100 && crate::cell::relief() => tries += 1,
                r => return r,
            }
        }
    }
    /// Touches every page of the range.
    pub fn populate(&self, addr: usize, len: usize, want: u8) -> Res {
        let mut va = page_down(addr);
        let end = addr.checked_add(len).ok_or(EINVAL)?;
        while va < end {
            if va / PAGE % 64 == 0 {
                smp::rest();
                if crate::sched::current().dying.get() {
                    return Err(EINTR);
                }
            }
            let done = self.inner.lock().pt.find(va).is_some_and(|e| pte::present(*e) && (want != W || pte::writable(*e)));
            if !done {
                self.fault(va, want).map_err(|f| match f {
                    Fault::NotMapped | Fault::NoMemory => ENOMEM,
                    _ => EFAULT,
                })?;
            }
            va += PAGE;
        }
        Ok(0)
    }
    pub fn remap(&self, old: usize, old_len: usize, new_len: usize, may_move: bool, fixed: Option<usize>) -> Res<usize> {
        let (old_len, new_len) = (page_up(old_len), page_up(new_len));
        if old % PAGE != 0 || new_len == 0 || new_len > USER_TOP || old_len > USER_TOP || old > USER_TOP - old_len {
            return Err(EINVAL);
        }
        let _turn = self.turn.take();
        if self.inner.lock().area_at(old).ok_or(EFAULT)?.1.end < old + old_len {
            return Err(EFAULT);
        }
        match fixed {
            Some(n) if n % PAGE != 0 || n > USER_TOP - new_len || (n < old + old_len && old < n + new_len) => return Err(EINVAL),
            Some(n) => self.thin_out(n, n + new_len),
            None if new_len < old_len => self.thin_out(old + new_len, old + old_len),
            None => {}
        }
        let mut i = self.inner.lock();
        if fixed.is_none() {
            let end = i.area_at(old).ok_or(EFAULT)?.1.end;
            if new_len <= old_len {
                i.unmap(old + new_len, old + old_len);
                return Ok(old);
            }
            let (os, oe) = (old + old_len, old + new_len);
            if end == os && oe <= USER_TOP && !i.overlaps(os, oe) {
                i.split(old);
                let mut a = i.areas.remove(&old).unwrap();
                a.end = oe;
                i.insert(old, a);
                return Ok(old);
            }
            if !may_move {
                return Err(ENOMEM);
            }
        }
        let new = match fixed {
            Some(n) => {
                i.unmap(n, n + new_len);
                n
            }
            None => {
                let top = i.map_top;
                i.gap(new_len, top)?
            }
        };
        i.split(old);
        i.split(old + old_len);
        let mut a = i.areas.get(&old).unwrap().clone();
        let end = old + old_len.min(new_len);
        // First all tables, because nothing may go wrong half way.
        let mut at = old;
        while at < end {
            let to = i.pt.reach(at, end, STEP);
            let mut enough = true;
            i.pt.each(at, to, |va, _| enough = enough && i.pt.entry(va - old + new).is_some());
            if !enough {
                return Err(ENOMEM);
            }
            drop(i);
            smp::rest();
            i = self.inner.lock();
            at = to;
        }
        let (watched, prot) = (a.watched(), a.prot);
        a.end = new + new_len;
        i.areas.insert(new, a);
        at = old;
        while at < end {
            let to = i.pt.reach(at, end, STEP);
            // What the program did not touch before may have come up since.
            let mut enough = true;
            i.pt.each(at, to, |va, _| enough = enough && i.pt.entry(va - old + new).is_some());
            if !enough {
                break; // the rest is lost: the machine has no memory at all
            }
            i.free_pages(at - old + new, to - old + new);
            i.pt.each(at, to, |va, e| {
                // At its new place a page counts as not written yet.
                let was = core::mem::take(e);
                *i.pt.entry(va - old + new).expect("made just now") = if watched { pte::user(pte::addr(was), prot, false) } else { was };
            });
            arch::tlb_flush(i.pt.root, at, to);
            arch::tlb_added();
            drop(i);
            smp::rest();
            i = self.inner.lock();
            at = to;
        }
        if old_len > 0 {
            i.unmap(old, old + old_len);
        }
        if let Some(a) = i.areas.remove(&new) {
            i.insert(new, a); // it may join its neighbours now
        }
        arch::tlb_added();
        Ok(new)
    }
    pub fn set_brk(&self, to: usize) -> usize {
        let _turn = self.turn.take();
        let (least, now) = {
            let i = self.inner.lock();
            (i.brk_start, i.brk)
        };
        if to >= least && page_up(to) < page_up(now) {
            self.thin_out(page_up(to), page_up(now));
        }
        let mut i = self.inner.lock();
        if to < i.brk_start || to > i.brk_start + (1 << 36) {
            return i.brk;
        }
        let (old, new) = (page_up(i.brk), page_up(to));
        if new > old {
            if i.overlaps(old, new) {
                return i.brk;
            }
            i.insert(old, Area { tag: Tag::Heap, ..Area::anon(new, R | W) });
        } else if new < old {
            i.unmap(new, old);
        }
        i.brk = to;
        to
    }
    /// A copy for a new process. Private pages are shared until one side writes.
    pub fn fork(&self) -> Res<Arc<Space>> {
        let new = Space::new()?;
        let _turn = self.turn.take();
        let mut at = 0;
        {
            let mut n = new.inner.lock();
            let i = self.inner.lock();
            n.brk_start = i.brk_start;
            n.brk = i.brk;
            n.map_top = i.map_top;
            n.layout = i.layout;
            n.auxv = i.auxv.clone();
        }
        while at < USER_TOP {
            let to = self.step(at, USER_TOP);
            {
                let mut n = new.inner.lock();
                let i = self.inner.lock();
                self.fork_some(&i, &mut n, at, to)?;
                n.peak = n.rss;
                arch::tlb_flush(i.pt.root, at, to);
            }
            smp::rest();
            at = to;
        }
        Ok(new)
    }
    fn fork_some(&self, i: &Inner, n: &mut Inner, start: usize, end: usize) -> Res<()> {
        let zero = *ZERO.get();
        let before = i.area_at(start).filter(|(s, _)| *s < start);
        for (s, a) in before.into_iter().chain(i.areas.range(start..end).map(|(s, a)| (*s, a))) {
            if a.no_fork {
                continue;
            }
            if s >= start {
                n.areas.insert(s, a.clone());
            }
            if a.wipe {
                continue;
            }
            let mut failed = false;
            let mut rss = 0;
            let watched = a.watched();
            i.pt.each(s.max(start), a.end.min(end), |va, e| {
                let pa = pte::addr(*e);
                if !a.shared && pte::writable(*e) {
                    *e = pte::user(pa, a.prot, false);
                }
                match n.pt.entry(va) {
                    Some(t) => {
                        *t = if watched { pte::user(pa, a.prot, false) } else { *e };
                        Frame::share(pa).into_raw();
                        if pa != zero {
                            rss += 1;
                        }
                    }
                    None => failed = true,
                }
            });
            n.rss += rss;
            if failed {
                return Err(ENOMEM);
            }
        }
        Ok(())
    }
    /// Reads another program's memory, for /proc.
    pub fn peek(&self, mut va: usize, buf: &mut [u8]) -> usize {
        let mut done = 0;
        while done < buf.len() && va < USER_TOP {
            let i = self.inner.lock();
            let Some(e) = i.pt.find(va).filter(|e| pte::present(**e)) else {
                drop(i);
                if self.fault(va, R).is_err() {
                    break;
                }
                continue;
            };
            let pa = pte::addr(*e) + va % PAGE;
            let n = (PAGE - va % PAGE).min(buf.len() - done);
            unsafe { core::ptr::copy_nonoverlapping(arch::phys_to_virt(pa) as *const u8, buf[done..].as_mut_ptr(), n) };
            done += n;
            va += n;
        }
        done
    }
}
impl Drop for Space {
    fn drop(&mut self) {
        ALL.lock().remove(&self.id);
        self.thin_out(0, USER_TOP);
        let areas = core::mem::take(&mut self.inner.lock().areas);
        for (n, _area) in areas.into_iter().enumerate() {
            if n % STEP == 0 {
                smp::rest();
            }
        }
    }
}
/// Serves a fault of the running program. Where a lock is held it cannot wait:
/// then it notes what is missing, for `wait::retry`.
pub fn serve(va: usize, want: u8) -> Result<(), Fault> {
    let Some(s) = crate::sched::current().space() else { return Err(Fault::NotMapped) };
    let r = s.fault(va, want);
    if r == Err(Fault::Absent) {
        crate::sched::current().absent.set(Some((va, want)));
    }
    r
}
/// Before a page of a watched file is saved: from now on the next write to it
/// is noticed again.
pub fn stop_writes(space: u64, va: usize, pa: usize) {
    let Some(s) = ALL.lock().get(&space).and_then(|w| w.upgrade()) else { return };
    let i = s.inner.lock();
    let Some(e) = i.pt.find(va) else { return };
    if !pte::present(*e) || !pte::writable(*e) || pte::addr(*e) != pa {
        return;
    }
    let Some((_, a)) = i.area_at(va) else { return };
    *e = pte::user(pa, a.prot, false);
    arch::tlb_flush(i.pt.root, va, va + PAGE);
}
/// Takes pages of a file (their place in it, their address in memory) out of
/// every address space. Who still needs one gets it back with a page fault.
pub fn let_go(inode: &dyn crate::fs::Inode, pages: &[(u64, usize)]) {
    let all: Vec<Arc<Space>> = ALL.lock().values().filter_map(|w| w.upgrade()).collect();
    for s in all {
        let mut i = s.inner.lock();
        let i = &mut *i;
        let mut gone: Vec<Frame> = Vec::new();
        let (mut lo, mut hi) = (usize::MAX, 0);
        for (start, a) in i.areas.iter().filter(|(_, a)| a.back.as_ref().is_some_and(|b| core::ptr::addr_eq(Arc::as_ptr(&b.spot.inode), inode))) {
            let first = a.page_index(*start, *start);
            for (idx, pa) in pages {
                let Some(va) = idx.checked_sub(first).map(|n| *start + n as usize * PAGE).filter(|va| *va < a.end) else { continue };
                let Some(e) = i.pt.find(va) else { continue };
                // A program's own copy has another address.
                if pte::present(*e) && !pte::writable(*e) && pte::addr(*e) == *pa {
                    *e = 0;
                    gone.push(unsafe { Frame::from_raw(*pa) });
                    (lo, hi) = (lo.min(va), hi.max(va + PAGE));
                }
            }
        }
        if !gone.is_empty() {
            arch::tlb_flush(i.pt.root, lo, hi);
            i.rss -= gone.len();
        }
    }
}
/// A file became shorter: pages past its new end leave every address space.
pub fn file_cut(dentry_inode: &Arc<dyn crate::fs::Inode>, first_gone: u64) {
    let all: Vec<Arc<Space>> = ALL.lock().values().filter_map(|w| w.upgrade()).collect();
    for s in all {
        let mut i = s.inner.lock();
        let hits: Vec<(usize, usize)> = i
            .areas
            .iter()
            .filter(|(_, a)| a.back.as_ref().is_some_and(|b| crate::fs::same_inode(&b.spot.inode, dentry_inode)))
            .filter_map(|(s, a)| {
                let first = a.page_index(*s, *s);
                let from = s + first_gone.saturating_sub(first) as usize * PAGE;
                (from < a.end).then_some((from, a.end))
            })
            .collect();
        for (s, e) in hits {
            i.free_pages(s, e);
        }
    }
}
