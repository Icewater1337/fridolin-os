//! Files and folders on a disk.
//!
//! What programs read and write are pages in memory. Changed pages get their
//! place on the disk only when the state is saved, so they come to lie in a
//! row, and a page changed often is written once.
use super::space::For;
use super::tree::{bytes, u64_at, Key, Tree, Trees};
use super::{Core, Volume};
use crate::arch::crc32c;
use crate::cell;
use crate::dev::disk::{Group, Op};
use crate::errno::*;
use crate::fs::file::{Ops, END};
use crate::fs::{Entry as Listed, *};
use crate::mm::{space, PAGE};
use crate::time;
use alloc::collections::{btree_map::Entry, BTreeSet};
use alloc::sync::Weak;

const P: u64 = PAGE as u64;
/// Kinds of entries, in the top four bits of a key's second half.
pub const ENTRY: u64 = 1 << 60;
pub const EXTENT: u64 = 2 << 60;
pub const LINK: u64 = 3 << 60;
/// "File" 1 lists the files that have no name any more but were still open.
pub const LOST: u64 = 1;
pub const ROOT: u64 = 2;
/// Blocks in a row that one entry describes.
pub const LONGEST: usize = 128;
const CHUNK: usize = 1 << 20;
/// More pages than a file can have.
const NEVER: u64 = ENTRY - 1;

#[derive(Clone, Copy, Default)]
pub struct Meta {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    /// A device's number. For a file with contents: whose they are (`lent`).
    pub rdev: u64,
    pub size: u64,
    pub blocks: u64,
    pub atime: i64,
    pub mtime: i64,
    pub ctime: i64,
    pub btime: i64,
}
pub const META: usize = 72;
impl Meta {
    pub fn write(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(META);
        for x in [self.mode, self.uid, self.gid, self.nlink] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        for x in [self.rdev, self.size, self.blocks, self.atime as u64, self.mtime as u64, self.ctime as u64, self.btime as u64] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v
    }
    pub fn read(b: &[u8]) -> Option<Meta> {
        if b.len() != META {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let i64_at = |o: usize| u64_at(b, o) as i64;
        Some(Meta {
            mode: u32_at(0),
            uid: u32_at(4),
            gid: u32_at(8),
            nlink: u32_at(12),
            rdev: u64_at(b, 16),
            size: u64_at(b, 24).min(i64::MAX as u64),
            blocks: u64_at(b, 32).min(1 << 48), // more is damage, and could not be counted on
            atime: i64_at(40),
            mtime: i64_at(48),
            ctime: i64_at(56),
            btime: i64_at(64),
        })
    }
}
/// Blocks in a row that hold pages in a row.
pub struct Extent {
    pub first: u64, // page
    pub block: u64,
    pub made: u64,
    pub crcs: Vec<u32>,
}
impl Extent {
    pub fn read(k: Key, v: &[u8]) -> Option<Extent> {
        if v.len() < 20 || v.len() % 4 != 0 || v.len() > 16 + 4 * LONGEST {
            return None;
        }
        let crcs = v[16..].chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        Some(Extent { first: k.1 & !(15 << 60), block: u64_at(v, 0), made: u64_at(v, 8), crcs })
    }
    fn write(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(16 + 4 * self.crcs.len());
        v.extend_from_slice(&self.block.to_le_bytes());
        v.extend_from_slice(&self.made.to_le_bytes());
        for c in &self.crcs {
            v.extend_from_slice(&c.to_le_bytes());
        }
        v
    }
    pub fn end(&self) -> u64 {
        self.first + self.crcs.len() as u64
    }
    /// The part for the pages from `a` to before `b`.
    fn part(&self, a: u64, b: u64) -> Extent {
        let (a, b) = (a.max(self.first), b.min(self.end()));
        let from = (a - self.first) as usize;
        Extent { first: a, block: self.block + from as u64, made: self.made, crcs: self.crcs[from..(b - self.first) as usize].to_vec() }
    }
}
/// The names in one entry of a folder: those with the same hash.
pub fn names(v: &[u8]) -> Option<Vec<(u64, u32, Name)>> {
    let mut l = Vec::new();
    let mut at = 0;
    while at < v.len() {
        let n = *v.get(at + 9)? as usize;
        l.push((u64_at(v, at), (v[at + 8] as u32) << 12, v.get(at + 10..at + 10 + n)?.to_vec()));
        at += 10 + n;
    }
    Some(l)
}
fn write_names(l: &[(u64, u32, Name)]) -> Vec<u8> {
    let mut v = Vec::new();
    for (ino, mode, name) in l {
        v.extend_from_slice(&ino.to_le_bytes());
        v.push((mode >> 12) as u8);
        v.push(name.len() as u8);
        v.extend_from_slice(name);
    }
    v
}

struct Page {
    frame: Frame,
    saved: u64, // the state that wrote it; it can go once that one is safe
    recent: bool,
}
#[derive(Default)]
struct Pages {
    map: BTreeMap<u64, Page>,
    changed: BTreeSet<u64>,
}
pub struct Ino {
    pub vol: Arc<Volume>,
    pub ino: u64,
    me: Weak<Ino>,
    pub meta: Mutex<Meta>,
    pages: Mutex<Pages>,
    /// For who changes the contents or fetches them from the disk. Taken
    /// before the lock of the trees, never after it.
    turn: Turn,
    /// Where programs can write to a page without asking: address space,
    /// address, page.
    maps: Mutex<Vec<(u64, usize, u64)>>,
    hand: Var<u64>, // where `unmap` goes on
    fifo: Mutex<Option<Arc<dyn Ops>>>,
    /// Reading in order: the page expected next, and how many to fetch then.
    ahead: Var<(u64, u64)>,
    /// Whose changes these are, for the bill.
    cell: Var<u16>,
}
/// What a name takes on the disk, more or less.
const NAME: i64 = 512;
fn bill(cell: u16, more: u64, less: u64) {
    cell::bill(cell, (more as i64 - less as i64) * P as i64);
}
fn let_go(pages: BTreeMap<u64, Page>) {
    for (n, _page) in pages {
        if n % 1024 == 0 {
            crate::smp::rest();
        }
    }
}
impl Drop for Ino {
    fn drop(&mut self) {
        let p = core::mem::take(&mut *self.pages.lock());
        self.vol.store.pages.set(self.vol.store.pages.get() - p.map.len());
        self.vol.store.changed_pages(-(p.changed.len() as isize));
        let mut all = self.vol.inodes.lock();
        if all.get(&self.ino).is_some_and(|w| w.strong_count() == 0) {
            all.remove(&self.ino);
        }
        if self.meta.lock().nlink == 0 {
            bill(self.cell.get(), 0, self.meta.lock().blocks);
            self.vol.unused.lock().push(self.ino);
            self.vol.store.counts.changed.set(true);
        }
        drop(all);
        let_go(p.map);
    }
}
impl Ino {
    pub fn new(vol: &Arc<Volume>, ino: u64, meta: Meta) -> Arc<Ino> {
        let i = Arc::new_cyclic(|me| Ino {
            vol: vol.clone(),
            ino,
            me: me.clone(),
            meta: Mutex::new(meta),
            hand: Var::new(0),
            pages: Mutex::new(Pages::default()),
            turn: Turn::new(),
            maps: Mutex::new(Vec::new()),
            fifo: Mutex::new(None),
            ahead: Var::new((0, 0)),
            cell: Var::new(0),
        });
        vol.inodes.lock().insert(ino, Arc::downgrade(&i));
        i
    }
    fn kind(&self) -> u32 {
        self.meta.lock().mode & S_IFMT
    }
    fn folder(&self) -> Res<()> {
        if self.kind() == S_IFDIR {
            Ok(())
        } else {
            Err(ENOTDIR)
        }
    }
    fn regular(&self) -> Res<()> {
        match self.kind() {
            S_IFREG => Ok(()),
            S_IFDIR => Err(EISDIR),
            _ => Err(EINVAL),
        }
    }
    /// To be saved with the next state.
    fn touch(&self) {
        if self.vol.store.dead.get() {
            return; // nobody would ever take it off the list again
        }
        if let (Entry::Vacant(e), Some(me)) = (self.vol.changed.lock().entry(self.ino), self.me.upgrade()) {
            e.insert(me);
            self.vol.store.files.set(self.vol.store.files.get() + 1);
        }
    }
    fn times(&self) {
        let now = time::real();
        let mut m = self.meta.lock();
        (m.mtime, m.ctime) = (now, now);
        drop(m);
        self.touch();
    }
    fn links(&self, by: i32) {
        let mut m = self.meta.lock();
        m.nlink = m.nlink.saturating_add_signed(by);
        m.ctime = time::real();
        drop(m);
        self.touch();
    }

    // ---- contents that are the system's ----
    // A file can have those of a file of the system's image, without a copy: then it
    // has no pages of its own, only the number of the image and that of its first page
    // in there. Whoever changes something gets all of them copied before.
    /// That first page, if it is so.
    fn lent(&self) -> Res<Option<u64>> {
        match self.lender() {
            None => Ok(None),
            Some((id, first)) if id == image::id() => Ok(Some(first as u64)),
            Some(_) => Err(EIO), // of a system that is no longer here
        }
    }
    /// The image, and the page in it.
    pub fn lender(&self) -> Option<(u32, u32)> {
        let m = self.meta.lock();
        (m.mode & S_IFMT == S_IFREG && m.rdev != 0).then(|| ((m.rdev >> 32) as u32, m.rdev as u32))
    }
    /// The same, if that is the image which is here, with the length.
    pub fn all_lent(&self) -> Option<(u64, u64)> {
        self.lent().ok().flatten().map(|first| (first, self.meta.lock().size))
    }
    /// Gives an empty file the contents of one of the image, or one of an image that is
    /// gone those of the one that is here.
    pub fn lend(&self, first: u64, len: u64) -> Res<()> {
        self.regular()?;
        self.vol.store.room(0, false)?;
        let _turn = self.turn.take();
        if self.lender().is_none() && self.meta.lock().size != 0 || first > u32::MAX as u64 || image::id() == 0 {
            return Err(EINVAL);
        }
        self.drop_pages(0, NEVER, false)?;
        self.vol.store.still();
        let mut m = self.meta.lock();
        (m.rdev, m.size) = ((image::id() as u64) << 32 | first, len);
        drop(m);
        self.touch();
        Ok(())
    }
    /// From here on the contents are its own, at most the first `len` bytes of them.
    /// Holds `turn`. When it returns nothing has slept since the last look at `still`.
    fn own(&self, len: u64) -> Res<()> {
        if self.lender().is_none() {
            return Ok(());
        }
        let old = self.meta.lock().size;
        let len = len.min(old);
        // Of a system that is gone only the empty beginning is left.
        let first = if len == 0 { self.lent().unwrap_or(None) } else { self.lent()? };
        for idx in 0..len.div_ceil(P) {
            if self.has(idx) {
                continue;
            }
            self.vol.store.room(1, true)?;
            let n = first.ok_or(EIO)? + idx;
            let from = loop {
                match image::page(n) {
                    Some(f) => break f,
                    None => image::bring(n)?,
                }
            };
            let f = self.frame()?;
            bytes(&f).copy_from_slice(bytes(&from));
            self.vol.store.still();
            self.insert(idx, f);
            self.change(idx);
        }
        self.vol.store.still();
        let mut m = self.meta.lock();
        (m.rdev, m.size) = (0, len);
        drop(m);
        self.touch();
        self.clean_end();
        // Who has the old pages mapped asks for them again, and gets these.
        let all: Vec<(u64, usize)> = first.map_or(Vec::new(), |n| (0..old.div_ceil(P)).filter_map(|i| image::page(n + i).map(|f| (i, f.pa()))).collect());
        space::let_go(self, &all);
        Ok(())
    }

    // ---- pages ----
    fn has(&self, idx: u64) -> bool {
        self.pages.lock().map.contains_key(&idx)
    }
    fn insert(&self, idx: u64, frame: Frame) {
        // From here on it is everybody's: it goes when memory gets short.
        crate::mm::frame::disown(frame.pa());
        let _all = crate::mm::frame::no_charge();
        let old = self.pages.lock().map.insert(idx, Page { frame, saved: 0, recent: true });
        assert!(old.is_none(), "a page twice in memory");
        self.vol.store.pages.set(self.vol.store.pages.get() + 1);
    }
    fn change(&self, idx: u64) {
        let _all = crate::mm::frame::no_charge();
        if self.pages.lock().changed.insert(idx) {
            self.cell.set(cell::here());
            self.vol.store.changed_pages(1);
            self.touch();
        }
    }
    /// A new page in memory, after others made room if there was little.
    fn frame(&self) -> Res<Frame> {
        self.vol.store.keep_free();
        Frame::zeroed().ok_or(ENOMEM)
    }
    fn zeros(&self, a: u64, b: u64) -> Res<()> {
        for i in a..b {
            if !self.has(i) {
                self.insert(i, self.frame()?);
            }
        }
        Ok(())
    }
    /// Gets the pages from `first` on that are not in memory. Holds `turn`.
    fn fetch(&self, first: u64, count: u64) -> Res<()> {
        let end = first.saturating_add(count).min(self.meta.lock().size.div_ceil(P));
        if first >= end {
            return Ok(());
        }
        let mut parts: Vec<Extent> = Vec::new();
        {
            let mut c = self.vol.store.core.lock();
            let (trees, v) = c.parts(self.vol.id)?;
            each_extent(trees, &v.tree, self.ino, first, end, &mut |e| parts.push(e.part(first, end)))?;
        }
        let disk = self.vol.store.disk.clone();
        let g = Group::new();
        let mut got: Vec<(u64, u32, Frame)> = Vec::new();
        let mut idx = first;
        let mut all = true;
        'all: for e in parts.iter() {
            // Between the extents there is nothing: zeros.
            self.zeros(idx, e.first)?;
            idx = e.end();
            let mut at = e.first;
            while at < e.end() {
                let mut run = Vec::new();
                while at < e.end() && run.len() < disk.longest() && !self.has(at) {
                    let f = match self.frame() {
                        Ok(f) => f,
                        Err(_) if at > first => {
                            all = false; // less ahead, then
                            break;
                        }
                        Err(x) => return Err(x),
                    };
                    got.push((at, e.crcs[(at - e.first) as usize], f.clone()));
                    run.push(f);
                    at += 1;
                }
                let n = run.len() as u64;
                if n > 0 {
                    g.send(&*disk, Op::Read, e.block + (at - n - e.first), run);
                }
                if !all {
                    break 'all;
                }
                if n == 0 {
                    at += 1;
                }
            }
        }
        if all {
            self.zeros(idx, end)?;
        }
        let r = g.wait(0);
        for (i, crc, f) in got {
            if r.is_ok() && super::intact(bytes(&f), crc) {
                if !self.has(i) {
                    self.insert(i, f);
                }
            } else if i == first {
                println!("disk: page {} of file {} is damaged", i, self.ino);
                return Err(EIO);
            }
        }
        Ok(())
    }
    /// Fetches page `idx` and, when somebody reads in order, more and more of
    /// those behind it. Holds `turn`.
    fn fetch_ahead(&self, idx: u64) -> Res<()> {
        let (next, n) = self.ahead.get();
        let n = if idx == next { (n * 2).clamp(16, 512) } else { 8 };
        self.fetch(idx, n)?;
        self.ahead.set((idx + n, n));
        Ok(())
    }
    /// Zeros behind the end in the last page: a program that maps the file may
    /// have written there.
    fn clean_end(&self) {
        let size = self.meta.lock().size;
        if size % P != 0 {
            if let Some(p) = self.pages.lock().map.get(&(size / P)) {
                bytes(&p.frame)[(size % P) as usize..].fill(0);
            }
        }
    }
    /// Lets go of pages that can be read again. Returns how many.
    pub fn shrink(&self, most: usize) -> usize {
        let safe = self.vol.store.safe.get();
        let mut n = 0;
        let Pages { map, changed } = &mut *self.pages.lock();
        map.retain(|i, p| {
            let keep = n >= most || p.saved > safe || crate::mm::frame::refs(p.frame.pa()) > 1 || changed.contains(i) || core::mem::replace(&mut p.recent, false);
            n += !keep as usize;
            keep
        });
        self.vol.store.pages.set(self.vol.store.pages.get() - n);
        n
    }

    /// Takes up to `most` pages that can be read again away from programs that
    /// have them mapped. Who needs one soon keeps it; `shrink` gets the others.
    pub fn unmap(&self, most: usize) -> usize {
        let l: Vec<(u64, usize)> = {
            let Pages { map, changed } = &mut *self.pages.lock();
            let hand = self.hand.get();
            let mut l = Vec::new();
            for (i, p) in map.range(hand..).chain(map.range(..hand)) {
                if l.len() == most {
                    self.hand.set(*i);
                    break;
                }
                if crate::mm::frame::refs(p.frame.pa()) > 1 && !changed.contains(i) {
                    l.push((*i, p.frame.pa()));
                }
            }
            for (i, _) in &l {
                if let Some(p) = map.get_mut(i) {
                    p.recent = false;
                }
            }
            l
        };
        if !l.is_empty() {
            space::let_go(self, &l);
        }
        l.len()
    }

    // ---- saving ----
    /// From here on a write to a mapped page is noticed again.
    pub fn stop_writes(&self) {
        let maps = core::mem::take(&mut *self.maps.lock());
        for (space, va, idx) in maps {
            let pa = self.pages.lock().map.get(&idx).map(|p| p.frame.pa());
            if let Some(pa) = pa {
                space::stop_writes(space, va, pa);
            }
        }
    }
    /// Writes the changed pages to new places on the disk.
    pub fn save_pages(&self, c: &mut Core, g: &Arc<Group>) -> Res<()> {
        let disk = self.vol.store.disk.clone();
        let (trees, v) = c.parts(self.vol.id)?;
        loop {
            // Each time: while we slept somebody may have begun to write.
            self.stop_writes();
            let (first, want) = {
                let p = self.pages.lock();
                let Some(first) = p.changed.first().copied() else { return Ok(()) };
                let most = disk.longest().min(LONGEST) as u64;
                (first, (1..most).find(|n| !p.changed.contains(&(first + n))).unwrap_or(most))
            };
            let (block, n) = trees.space.take(want as u32, For::Files).ok_or(ENOSPC)?;
            let size = self.meta.lock().size;
            let mut e = Extent { first, block, made: trees.now, crcs: Vec::with_capacity(n as usize) };
            let mut out = Vec::with_capacity(n as usize);
            {
                let mut p = self.pages.lock();
                for i in first..first + n as u64 {
                    // A copy: the page may change while it is written.
                    let copy = Frame::spare();
                    let from = p.map.get_mut(&i).expect("a changed page is in memory");
                    from.saved = trees.now;
                    bytes(&copy).copy_from_slice(bytes(&from.frame));
                    if (i + 1) * P > size {
                        bytes(&copy)[size.saturating_sub(i * P) as usize..].fill(0);
                    }
                    e.crcs.push(crc32c(0, bytes(&copy)));
                    out.push(copy);
                    p.changed.remove(&i);
                }
            }
            self.vol.store.changed_pages(-(n as isize));
            g.send(&*disk, Op::Write, block, out);
            let gone = replace(trees, &mut v.tree, self.ino, first, first + n as u64, Some(e))?;
            v.tree.used += n as u64;
            let mut m = self.meta.lock();
            m.blocks = (m.blocks + n as u64).saturating_sub(gone);
            drop(m);
            bill(self.cell.get(), n as u64, gone);
            g.wait(super::most_moving())?;
        }
    }
    /// Right after its pages, so that both are from the same moment.
    pub fn save_meta(&self, c: &mut Core) -> Res<()> {
        let mut m = *self.meta.lock();
        let (trees, v) = c.parts(self.vol.id)?;
        // While its pages were saved the file may have become shorter. What is
        // behind the end must not come back when it grows again.
        let end = m.size.div_ceil(P);
        if m.blocks > 0 {
            if let Some((k, x)) = trees.prev(&v.tree, (self.ino, LINK - 1))? {
                if k.0 == self.ino && k.1 >= EXTENT && Extent::read(k, &x).ok_or(EIO)?.end() > end {
                    let gone = replace(trees, &mut v.tree, self.ino, end, NEVER, None)?;
                    m.blocks = m.blocks.saturating_sub(gone);
                    let mut now = self.meta.lock();
                    now.blocks = now.blocks.saturating_sub(gone);
                    bill(self.cell.get(), 0, gone);
                }
            }
        }
        trees.put(&mut v.tree, (self.ino, 0), m.write())
    }
    /// It has no name and nobody has it open: its changes do not matter.
    pub fn forget_changes(&self) {
        let n = core::mem::take(&mut self.pages.lock().changed).len();
        self.vol.store.changed_pages(-(n as isize));
    }

    // ---- folders ----
    fn key(&self, name: &[u8]) -> Key {
        (self.ino, ENTRY | self.vol.store.hash(name))
    }
    fn entries(&self, trees: &mut Trees, t: &Tree, name: &[u8]) -> Res<Vec<(u64, u32, Name)>> {
        match trees.get(t, self.key(name))? {
            Some(v) => names(&v).ok_or(EIO),
            None => Ok(Vec::new()),
        }
    }
    fn find(&self, trees: &mut Trees, t: &Tree, name: &[u8]) -> Res<Option<u64>> {
        Ok(self.entries(trees, t, name)?.iter().find(|e| e.2 == name).map(|e| e.0))
    }
    /// Lets `name` stand for a file, or for none.
    fn set(&self, trees: &mut Trees, t: &mut Tree, name: &[u8], to: Option<(u64, u32)>) -> Res<()> {
        let mut l = self.entries(trees, t, name)?;
        l.retain(|e| e.2 != name);
        l.extend(to.map(|(ino, mode)| (ino, mode & S_IFMT, name.to_vec())));
        if l.is_empty() {
            trees.del(t, self.key(name))?;
            return Ok(());
        }
        let v = write_names(&l);
        if v.len() > super::tree::LONGEST {
            return Err(ENOSPC); // four long names with the same hash
        }
        trees.put(t, self.key(name), v)
    }
    fn empty(&self, trees: &mut Trees, t: &Tree) -> Res<bool> {
        Ok(trees.next(t, (self.ino, ENTRY))?.is_none_or(|e| e.0 .0 != self.ino || e.0 .1 >= EXTENT))
    }
    /// One name less. Without any the file goes to the list of lost ones,
    /// until nobody has it open.
    fn less(&self, trees: &mut Trees, t: &mut Tree, by: i32) -> Res<()> {
        self.links(-by);
        cell::bill(cell::here(), -NAME);
        if self.meta.lock().nlink == 0 {
            self.cell.set(cell::here());
            trees.put(t, (LOST, self.ino), Vec::new())?;
        }
        Ok(())
    }
    fn make(&self, c: &mut Core, mode: u32, uid: u32, gid: u32, rdev: u64, nlink: u32) -> Res<Arc<Ino>> {
        let now = time::real();
        let (_, v) = c.parts(self.vol.id)?;
        let ino = v.next_ino;
        v.next_ino += 1;
        let i = Ino::new(&self.vol, ino, Meta { mode, uid, gid, nlink, rdev, atime: now, mtime: now, ctime: now, btime: now, ..Default::default() });
        i.put_meta(c)?;
        cell::bill(cell::here(), NAME);
        Ok(i)
    }
    fn put_meta(&self, c: &mut Core) -> Res<()> {
        let m = self.meta.lock().write();
        let (trees, v) = c.parts(self.vol.id)?;
        trees.put(&mut v.tree, (self.ino, 0), m)
    }
}
/// Calls `f` for the extents that have pages from `a` to before `b`.
fn each_extent(trees: &mut Trees, t: &Tree, ino: u64, a: u64, b: u64, f: &mut dyn FnMut(Extent)) -> Res<()> {
    let mut from = (ino, EXTENT | a);
    if let Some((k, v)) = trees.prev(t, from)? {
        if k.0 == ino && k.1 >= EXTENT && Extent::read(k, &v).ok_or(EIO)?.end() > a {
            from = k;
        }
    }
    let mut bad = false;
    trees.each(t, from, (ino, EXTENT | (b - 1)), &mut |k, v| match Extent::read(k, v) {
        Some(e) => f(e),
        None => bad = true,
    })?;
    if bad {
        return Err(EIO);
    }
    Ok(())
}
/// Puts an extent, or nothing, in the place of the pages from `a` to before
/// `b`. Returns how many blocks are no longer used.
fn replace(trees: &mut Trees, t: &mut Tree, ino: u64, a: u64, b: u64, new: Option<Extent>) -> Res<u64> {
    let mut gone = 0;
    loop {
        // A few at a time: there may be very many.
        let mut old = Vec::new();
        let mut at = a;
        while old.len() < 64 {
            let mut one = None;
            each_extent(trees, t, ino, at, (at + LONGEST as u64).min(b), &mut |e| {
                one.get_or_insert(e);
            })?;
            let e = match one {
                Some(e) => e,
                None => match trees.next(t, (ino, EXTENT | at))? {
                    Some((k, v)) if k.0 == ino && (EXTENT | at..EXTENT | b).contains(&k.1) => Extent::read(k, &v).ok_or(EIO)?,
                    _ => break,
                },
            };
            at = e.end();
            old.push(e);
            if at >= b {
                break;
            }
        }
        if old.is_empty() {
            break;
        }
        for e in old {
            let cut = e.part(a, b);
            trees.del(t, (ino, EXTENT | e.first))?;
            trees.drop_blocks(t, cut.block, cut.crcs.len() as u32, e.made);
            gone += cut.crcs.len() as u64;
            for rest in [(e.first < a).then(|| e.part(e.first, a)), (e.end() > b).then(|| e.part(b, e.end()))].into_iter().flatten() {
                trees.put(t, (ino, EXTENT | rest.first), rest.write())?;
            }
        }
        if at >= b {
            break;
        }
        crate::sched::breathe();
    }
    if let Some(e) = new {
        trees.put(t, (ino, EXTENT | e.first), e.write())?;
    }
    Ok(gone)
}
/// Removes a file nobody needs any more, or a part of a very long one.
/// True when it is gone.
pub fn remove(trees: &mut Trees, t: &mut Tree, ino: u64) -> Res<bool> {
    for _ in 0..4096 {
        let Some((k, v)) = trees.next(t, (ino, 0))?.filter(|e| e.0 .0 == ino) else {
            trees.del(t, (LOST, ino))?;
            return Ok(true);
        };
        if (EXTENT..LINK).contains(&k.1) {
            let e = Extent::read(k, &v).ok_or(EIO)?;
            trees.drop_blocks(t, e.block, e.crcs.len() as u32, e.made);
        }
        trees.del(t, k)?;
        crate::sched::breathe();
    }
    Ok(false)
}

impl Inode for Ino {
    fn stat(&self) -> Stat {
        let m = *self.meta.lock();
        let unsaved = self.pages.lock().changed.len() as u64;
        let lent = self.lender().is_some();
        Stat {
            dev: self.vol.dev,
            ino: self.ino,
            mode: m.mode,
            nlink: m.nlink,
            uid: m.uid,
            gid: m.gid,
            rdev: if lent { 0 } else { m.rdev },
            size: if m.mode & S_IFMT == S_IFDIR { P } else { m.size },
            // Programs take a file with fewer blocks than it is long for one with holes.
            blocks: if lent { m.size.div_ceil(P) * 8 } else { (m.blocks + unsaved) * 8 },
            atime: m.atime,
            mtime: m.mtime,
            ctime: m.ctime,
            btime: m.btime,
        }
    }
    fn lookup(&self, name: &[u8]) -> Res<Arc<dyn Inode>> {
        self.folder()?;
        let mut c = self.vol.store.core.lock();
        let (trees, v) = c.parts(self.vol.id)?;
        let ino = self.find(trees, &v.tree, name)?.ok_or(ENOENT)?;
        Ok(self.vol.get(&mut c, ino)?)
    }
    fn create(&self, name: &[u8], what: New, mode: u32, uid: u32, gid: u32) -> Res<Arc<dyn Inode>> {
        self.folder()?;
        self.vol.store.room(1, true)?;
        self.vol.store.change(|c| {
            let (trees, v) = c.parts(self.vol.id)?;
            if self.find(trees, &v.tree, name)?.is_some() {
                return Err(EEXIST);
            }
            let (mode, rdev, nlink) = match &what {
                New::Dir => (S_IFDIR | mode, 0, 2),
                New::File => (S_IFREG | mode, 0, 1),
                New::Link(_) => (S_IFLNK | 0o777, 0, 1),
                New::Node(t, r) => (t | mode, *r, 1),
            };
            let i = self.make(c, mode, uid, gid, rdev, nlink)?;
            let (trees, v) = c.parts(self.vol.id)?;
            if let New::Link(to) = &what {
                for (n, p) in to.chunks(1024).enumerate() {
                    trees.put(&mut v.tree, (i.ino, LINK | n as u64), p.to_vec())?;
                }
                i.meta.lock().size = to.len() as u64;
                i.put_meta(c)?;
            }
            let (trees, v) = c.parts(self.vol.id)?;
            self.set(trees, &mut v.tree, name, Some((i.ino, mode)))?;
            if nlink == 2 {
                self.links(1);
            }
            self.times();
            Ok(i as Arc<dyn Inode>)
        })
    }
    fn nameless(&self, mode: u32, uid: u32, gid: u32) -> Res<Arc<dyn Inode>> {
        self.vol.store.room(1, true)?;
        self.vol.store.change(|c| {
            let i = self.make(c, S_IFREG | mode, uid, gid, 0, 0)?;
            let (trees, v) = c.parts(self.vol.id)?;
            trees.put(&mut v.tree, (LOST, i.ino), Vec::new())?;
            Ok(i as Arc<dyn Inode>)
        })
    }
    fn link(&self, name: &[u8], to: &Arc<dyn Inode>) -> Res<()> {
        self.folder()?;
        let i = to.stored().ok_or(EXDEV)?;
        self.vol.store.room(1, true)?;
        self.vol.store.change(|c| {
            let (trees, v) = c.parts(self.vol.id)?;
            if self.find(trees, &v.tree, name)?.is_some() {
                return Err(EEXIST);
            }
            let m = *i.meta.lock();
            if m.nlink == 0 {
                trees.del(&mut v.tree, (LOST, i.ino))?;
            }
            self.set(trees, &mut v.tree, name, Some((i.ino, m.mode)))?;
            i.links(1);
            cell::bill(cell::here(), NAME);
            self.times();
            Ok(())
        })
    }
    fn unlink(&self, name: &[u8], dir: bool) -> Res<()> {
        self.folder()?;
        self.vol.store.room(0, false)?;
        self.vol.store.change(|c| {
            let (trees, v) = c.parts(self.vol.id)?;
            let ino = self.find(trees, &v.tree, name)?.ok_or(ENOENT)?;
            let i = self.vol.get(c, ino)?;
            let (trees, v) = c.parts(self.vol.id)?;
            if dir && !i.empty(trees, &v.tree)? {
                return Err(ENOTEMPTY);
            }
            self.set(trees, &mut v.tree, name, None)?;
            i.less(trees, &mut v.tree, if dir { 2 } else { 1 })?;
            if dir {
                self.links(-1);
            }
            self.times();
            Ok(())
        })
    }
    fn rename(&self, old: &[u8], to: &Arc<dyn Inode>, new: &[u8], how: Rename) -> Res<()> {
        let to = to.stored().ok_or(EXDEV)?;
        self.folder()?;
        to.folder()?;
        self.vol.store.room(0, false)?;
        self.vol.store.change(|c| {
            let (trees, v) = c.parts(self.vol.id)?;
            let a = self.find(trees, &v.tree, old)?.ok_or(ENOENT)?;
            let b = to.find(trees, &v.tree, new)?;
            let a = self.vol.get(c, a)?;
            let b = b.map(|b| self.vol.get(c, b)).transpose()?;
            let (trees, v) = c.parts(self.vol.id)?;
            let t = &mut v.tree;
            let am = a.meta.lock().mode;
            let ad = am & S_IFMT == S_IFDIR;
            let bd = b.as_ref().is_some_and(|b| b.kind() == S_IFDIR);
            if how == Rename::Exchange {
                let b = b.ok_or(ENOENT)?;
                let bm = b.meta.lock().mode;
                self.set(trees, t, old, Some((b.ino, bm)))?;
                to.set(trees, t, new, Some((a.ino, am)))?;
                if self.ino != to.ino && ad != bd {
                    self.links(bd as i32 - ad as i32);
                    to.links(ad as i32 - bd as i32);
                }
                b.links(0);
            } else {
                if let Some(b) = &b {
                    if bd && !b.empty(trees, t)? {
                        return Err(ENOTEMPTY);
                    }
                }
                self.set(trees, t, old, None)?;
                to.set(trees, t, new, Some((a.ino, am)))?;
                if let Some(b) = &b {
                    b.less(trees, t, if bd { 2 } else { 1 })?;
                    if bd {
                        to.links(-1);
                    }
                }
                if ad {
                    self.links(-1);
                    to.links(1);
                }
            }
            a.links(0);
            self.times();
            to.times();
            Ok(())
        })
    }
    fn list(&self) -> Res<Vec<Listed>> {
        self.folder()?;
        let mut c = self.vol.store.core.lock();
        let (trees, v) = c.parts(self.vol.id)?;
        let mut out = Vec::new();
        let mut bad = false;
        trees.each(&v.tree, (self.ino, ENTRY), (self.ino, EXTENT - 1), &mut |_, v| match names(v) {
            Some(l) => out.extend(l.into_iter().map(|(ino, mode, name)| Listed { name, ino, mode })),
            None => bad = true,
        })?;
        if bad {
            return Err(EIO);
        }
        Ok(out)
    }
    fn readlink(&self) -> Res<Vec<u8>> {
        if self.kind() != S_IFLNK {
            return Err(EINVAL);
        }
        let mut c = self.vol.store.core.lock();
        let (trees, v) = c.parts(self.vol.id)?;
        let mut out = Vec::new();
        trees.each(&v.tree, (self.ino, LINK), (self.ino, LINK | (ENTRY - 1)), &mut |_, v| out.extend_from_slice(v))?;
        Ok(out)
    }
    fn read_at(&self, off: u64, buf: &mut Buf) -> Res {
        self.regular()?;
        let mut at = off;
        while buf.left() > 0 {
            let size = self.meta.lock().size;
            if at >= size {
                break;
            }
            let idx = at / P;
            let lent = match self.lent() {
                Err(e) if at == off => return Err(e),
                Err(_) => break,
                Ok(l) => l.map(|n| n + idx),
            };
            let page = match lent {
                Some(n) => image::page(n),
                None => self.pages.lock().map.get_mut(&idx).map(|p| {
                    p.recent = true;
                    p.frame.clone()
                }),
            };
            let Some(page) = page else {
                let r = if let Some(n) = lent {
                    image::bring(n)
                } else {
                    let _turn = self.turn.take();
                    if self.has(idx) {
                        continue;
                    }
                    self.fetch_ahead(idx)
                };
                match r {
                    Ok(()) => continue,
                    Err(e) if at == off => return Err(e),
                    Err(_) => break,
                }
            };
            let skip = (at % P) as usize;
            let n = (PAGE - skip).min(buf.left()).min((size - at) as usize);
            match buf.put(&bytes(&page)[skip..skip + n]) {
                Ok(k) => {
                    at += k as u64;
                    if k < n {
                        break;
                    }
                }
                Err(e) if at == off => return Err(e),
                Err(_) => break,
            }
        }
        Ok((at - off) as usize)
    }
    fn write_at(&self, off: u64, buf: &mut Buf) -> Res {
        self.regular()?;
        let mut done = 0;
        let mut at = off;
        while buf.left() > 0 {
            match self.write_some(at, buf) {
                Ok(0) => break,
                Ok(n) => {
                    done += n;
                    if off != END {
                        at += n as u64;
                    }
                }
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            }
        }
        Ok(done)
    }
    fn truncate(&self, len: u64) -> Res<()> {
        self.regular()?;
        if len > i64::MAX as u64 {
            return Err(EINVAL);
        }
        self.vol.store.room(1, false)?;
        let _turn = self.turn.take();
        self.clean_end();
        self.own(len)?;
        let old = self.meta.lock().size;
        self.vol.store.still();
        if len < old {
            if len % P != 0 {
                while !self.has(len / P) {
                    self.fetch(len / P, 1)?;
                    self.vol.store.still();
                }
                if let Some(p) = self.pages.lock().map.get(&(len / P)) {
                    bytes(&p.frame)[(len % P) as usize..].fill(0);
                }
                self.change(len / P);
            }
            // Noted at once: a state saved while the rest is under way has
            // the new length, and then nothing behind it (`save_meta`).
            self.meta.lock().size = len;
            self.times();
            self.drop_pages(len.div_ceil(P), NEVER, false)?;
        } else {
            self.meta.lock().size = len;
            self.times();
        }
        Ok(())
    }
    fn punch(&self, off: u64, len: u64) -> Res<()> {
        self.regular()?;
        self.vol.store.room(2, false)?;
        let _turn = self.turn.take();
        self.own(u64::MAX)?;
        let size = self.meta.lock().size;
        let end = off.saturating_add(len).min(size.next_multiple_of(P));
        if off >= end {
            return Ok(());
        }
        // The parts of pages at both ends.
        let (a, b) = (off.div_ceil(P), end / P);
        for (idx, from, to) in [(off / P, off % P, if a > b { end % P } else { P }), (end / P, 0, end % P)] {
            let whole = from == 0 && to == P || from == to || a > b && idx * P + from != off;
            if whole || idx * P >= size {
                continue;
            }
            self.vol.store.still();
            while !self.has(idx) {
                self.fetch(idx, 1)?;
                self.vol.store.still();
            }
            if let Some(p) = self.pages.lock().map.get(&idx) {
                bytes(&p.frame)[from as usize..to as usize].fill(0);
            }
            self.change(idx);
        }
        self.vol.store.still();
        if a < b {
            self.drop_pages(a, b, true)?;
        }
        self.vol.store.still();
        self.times();
        Ok(())
    }
    fn page(&self, idx: u64, write: bool) -> Res<Frame> {
        if idx >= self.meta.lock().size.div_ceil(P) {
            return Err(EINVAL);
        }
        if let Some(n) = self.lent()? {
            return if write { Err(EAGAIN) } else { image::page(n + idx).ok_or(EAGAIN) };
        }
        if write && self.vol.store.collecting.get() {
            return Err(EAGAIN);
        }
        let f = {
            let mut p = self.pages.lock();
            let p = p.map.get_mut(&idx).ok_or(EAGAIN)?;
            p.recent = true;
            p.frame.clone()
        };
        if write && !self.pages.lock().changed.contains(&idx) {
            if !self.vol.store.has_room(1, true) {
                return Err(EAGAIN);
            }
            self.change(idx);
            self.times();
        }
        Ok(f)
    }
    fn bring(&self, idx: u64, write: bool) -> Res<()> {
        if let Some(n) = self.lent()?.filter(|_| !write) {
            return image::bring(n + idx);
        }
        if write {
            self.vol.store.room(1, true)?;
            self.vol.store.still();
        }
        let _turn = self.turn.take();
        self.own(u64::MAX)?;
        if self.has(idx) {
            return Ok(());
        }
        self.fetch_ahead(idx)
    }
    fn cached_page(&self, idx: u64) -> Option<Frame> {
        if idx >= self.meta.lock().size.div_ceil(P) {
            return None;
        }
        if let Some(n) = self.lent().ok()? {
            return image::page(n + idx);
        }
        self.pages.lock().map.get(&idx).map(|p| p.frame.clone())
    }
    fn watched(&self) -> bool {
        true
    }
    fn written(&self, space: u64, va: usize, idx: u64) {
        self.maps.lock().push((space, va, idx));
    }
    fn sync(&self) -> Res<()> {
        self.vol.store.sync()
    }
    fn blocks(&self) -> Option<(u64, u64)> {
        Some(self.vol.store.usage())
    }
    fn set_attr(&self, a: Attr) -> Res<()> {
        self.vol.store.room(0, false)?;
        self.vol.store.still();
        let mut m = self.meta.lock();
        if let Some(x) = a.mode {
            m.mode = m.mode & S_IFMT | x & 0o7777;
        }
        m.uid = a.uid.unwrap_or(m.uid);
        m.gid = a.gid.unwrap_or(m.gid);
        m.atime = a.atime.unwrap_or(m.atime);
        m.mtime = a.mtime.unwrap_or(m.mtime);
        m.ctime = time::real();
        drop(m);
        self.touch();
        Ok(())
    }
    fn open(&self, flags: u32) -> Res<Option<Arc<dyn Ops>>> {
        let m = *self.meta.lock();
        match m.mode & S_IFMT {
            S_IFCHR | S_IFBLK => crate::dev::open(m.rdev, flags).map(Some),
            S_IFIFO => {
                let p = self.fifo.lock().get_or_insert_with(pipe::Pipe::new_fifo).clone();
                pipe::open_fifo(p, flags).map(Some)
            }
            S_IFREG | S_IFDIR => Ok(None),
            _ => Err(ENXIO),
        }
    }
    fn stored(&self) -> Option<&Ino> {
        Some(self)
    }
    fn fs_type(&self) -> u32 {
        super::TYPE
    }
}
impl Ino {
    /// One piece of a write, as large as is put into the file at once.
    fn write_some(&self, off: u64, buf: &mut Buf) -> Res {
        // The program's memory first: to get it, this very file may be needed.
        let want = buf.left().min(CHUNK);
        let mut data: Vec<Frame> = Vec::with_capacity(want.div_ceil(PAGE));
        let mut got = 0;
        while got < want {
            let f = self.frame()?;
            let n = (want - got).min(PAGE);
            match buf.take(&mut bytes(&f)[..n]) {
                Ok(k) => {
                    got += k;
                    data.push(f);
                    if k < n {
                        break;
                    }
                }
                Err(e) if got == 0 => return Err(e),
                Err(_) => break,
            }
        }
        self.vol.store.room(got / PAGE + 2, true)?;
        let _turn = self.turn.take();
        self.own(u64::MAX)?;
        self.clean_end();
        let size = self.meta.lock().size;
        let off = if off == END { size } else { off };
        if off.checked_add(got as u64).is_none_or(|e| e > i64::MAX as u64) {
            return Err(EFBIG);
        }
        let mut k = 0;
        while k < got {
            let at = off + k as u64;
            let (idx, skip) = (at / P, (at % P) as usize);
            let n = (PAGE - skip).min(got - k);
            loop {
                self.vol.store.still(); // and from here to the change no sleep
                if self.has(idx) {
                    break;
                }
                let nothing_else = idx * P >= size || skip == 0 && at + n as u64 >= size || n == PAGE;
                if nothing_else && skip == 0 && k % PAGE == 0 {
                    // Our page becomes the file's. Behind the data it has zeros.
                    self.insert(idx, data[k / PAGE].clone());
                } else if nothing_else {
                    self.insert(idx, Frame::zeroed().ok_or(ENOMEM)?);
                } else {
                    self.fetch(idx, 1)?;
                }
            }
            let to = self.pages.lock().map.get_mut(&idx).map(|p| {
                p.recent = true;
                p.frame.clone()
            });
            let to = to.ok_or(EIO)?;
            let mut m = 0;
            while m < n {
                let (f, o) = (&data[(k + m) / PAGE], (k + m) % PAGE);
                let c = (n - m).min(PAGE - o);
                if f.pa() != to.pa() {
                    bytes(&to)[skip + m..skip + m + c].copy_from_slice(&bytes(f)[o..o + c]);
                }
                m += c;
            }
            k += n;
            let mut m = self.meta.lock();
            m.size = m.size.max(at + n as u64);
            drop(m);
            self.change(idx);
        }
        self.times();
        Ok(got)
    }
    /// Removes the pages from `a` to before `b`, here and on the disk. With
    /// `keep`, those in memory stay as zeros, for programs that see them.
    fn drop_pages(&self, a: u64, b: u64, keep: bool) -> Res<()> {
        let mut n = 0;
        let mut on_disk = self.meta.lock().blocks > 0;
        if keep {
            let have: Vec<u64> = self.pages.lock().map.range(a..b).map(|e| *e.0).collect();
            for i in have {
                if let Some(p) = self.pages.lock().map.get(&i) {
                    bytes(&p.frame).fill(0);
                }
                self.change(i);
            }
        } else {
            let mut p = self.pages.lock();
            let Pages { map, changed } = &mut *p;
            let gone = map.split_off(&a);
            self.vol.store.pages.set(self.vol.store.pages.get() - gone.len());
            n = changed.split_off(&a).len();
            // Some may be on their way to the disk right now.
            on_disk |= gone.values().any(|p| p.saved > 0);
            drop(p);
            let_go(gone);
        }
        self.vol.store.changed_pages(-(n as isize));
        if !on_disk {
            return Ok(());
        }
        self.vol.store.change(|c| {
            let (trees, v) = c.parts(self.vol.id)?;
            let gone = replace(trees, &mut v.tree, self.ino, a, b, None)?;
            let mut m = self.meta.lock();
            m.blocks = m.blocks.saturating_sub(gone);
            drop(m);
            bill(cell::here(), 0, gone);
            self.touch();
            Ok(())
        })
    }
}
