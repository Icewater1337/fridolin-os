//! Our own file system. What it promises: after a power cut everything is as
//! it was at one moment, and that moment is not before the last `fsync` that
//! returned.
//!
//! Nothing that is in use is ever overwritten. All changes since the last
//! state together make the next one: first its blocks go to free places, then,
//! when they are safe, one block that says where everything begins. Until that
//! one is written whole, the state before counts. Every block's checksum is
//! kept where the block is pointed to, so damage is noticed when it is read.
//!
//! A disk holds several volumes that share its free space: one for each cell
//! and bucket. A snapshot of a volume costs nothing but the blocks that change
//! later, and can be the start of a new volume.
//!
//! The file /dev/store is how programs manage all this (`control`).
pub mod control;
pub mod file;
mod space;
pub mod tree;

use super::*;
use crate::arch::crc32c;
use crate::cell::{self, Cell};
use crate::dev::disk::{Disk, Group, Op};
use crate::mm::PAGE;
use crate::random::{self, Blake};
use crate::wait::{Slow, WaitQueue};
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::sync::Weak;
use file::{Extent, Ino, Meta, LOST, ROOT};
use space::{Counts, Space};
use tree::{bytes, u64_at, Dead, Key, Ptr, Tree, Trees};

pub const TYPE: u32 = 0x3153_4f46;
const MAGIC: &[u8; 8] = b"FOSDISK1";
/// Blocks at both ends of the disk that are not for files.
const EDGE: u64 = 16;
/// Kinds of entries in the list of volumes.
const VOLUME: u64 = 1;
const DEAD: u64 = 2; // with the number of the list added in the lower bits

/// A volume or a snapshot of one.
#[derive(Clone, Default)]
pub struct Record {
    pub id: u64,
    pub name: String,
    pub tree: Tree,
    pub next_ino: u64,
    /// For a snapshot: the state it shows, and the volume it is of.
    pub state: u64,
    pub of: u64,
    /// The snapshot before this one, and the one this volume began as.
    pub prev: u64,
    pub origin: u64,
    pub time: i64,
}
impl Record {
    fn write(&self) -> Vec<u8> {
        let mut v = vec![0u8; 24];
        self.tree.root.write(&mut v);
        let t = &self.tree;
        for x in [t.shared, t.dead, t.floor, t.used, self.next_ino, self.state, self.of, self.prev, self.origin, self.time as u64] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.extend_from_slice(self.name.as_bytes());
        v
    }
    fn read(id: u64, b: &[u8]) -> Option<Record> {
        if b.len() < 104 {
            return None;
        }
        let n = |i: usize| u64_at(b, 24 + 8 * i);
        Some(Record {
            id,
            name: String::from_utf8(b[104..].to_vec()).ok()?,
            tree: Tree { root: Ptr::read(b), id, shared: n(0), dead: n(1), floor: n(2), used: n(3) },
            next_ino: n(4),
            state: n(5),
            of: n(6),
            prev: n(7),
            origin: n(8),
            time: n(9) as i64,
        })
    }
}

/// What a state is made of.
pub struct Core {
    pub trees: Trees,
    pool: Tree,
    vols: BTreeMap<u64, Record>,
    /// Those whose record has to be written.
    fresh: BTreeSet<u64>,
    next_id: u64,
}
impl Core {
    /// The trees, and the volume whose tree is meant.
    /// At the beginning of something: no block of the trees is in use yet.
    pub fn parts(&mut self, id: u64) -> Res<(&mut Trees, &mut Record)> {
        if self.trees.too_many() {
            self.trees.trim();
        }
        Ok((&mut self.trees, self.vols.get_mut(&id).ok_or(EIO)?))
    }
    fn named(&self, name: &str) -> Option<&Record> {
        self.vols.values().find(|v| v.name == name)
    }
}
/// A disk with our file system.
pub struct Store {
    pub disk: Arc<dyn Disk>,
    pub name: String,
    pub core: Slow<Core>,
    commit: Turn,
    pub counts: Arc<Counts>,
    /// The last state whose changes were collected, and the last one that
    /// survives a power cut.
    begun: Var<u64>,
    pub safe: Var<u64>,
    /// Changes are being collected right now. Who wants to make further ones
    /// waits, so that a state is what there was at one single moment.
    collecting: Var<bool>,
    collected: WaitQueue,
    pub pages: Var<usize>, // in memory
    unsaved: Var<usize>,   // of them changed
    pub files: Var<usize>, // changed files
    since: Var<u64>,       // when the first of them changed
    forget: Var<u64>,      // when the disk is told next what is free
    /// After a mistake of the disk nothing is written any more.
    dead: Var<bool>,
    mounted: Mutex<Vec<Arc<Volume>>>,
    secret: [u8; 32],
}
/// A volume in use.
pub struct Volume {
    pub store: Arc<Store>,
    pub id: u64,
    pub dev: u64,
    pub inodes: Mutex<BTreeMap<u64, Weak<Ino>>>,
    pub changed: Mutex<BTreeMap<u64, Arc<Ino>>>,
    pub unused: Mutex<Vec<u64>>, // files without a name that nobody has open
    hand: Var<u64>,              // where `shrink` goes on
}
static STORES: Mutex<Vec<Arc<Store>>> = Mutex::new(Vec::new());
static HURRY: WaitQueue = WaitQueue::new();

impl Volume {
    /// The file with this number.
    pub fn get(self: &Arc<Self>, c: &mut Core, ino: u64) -> Res<Arc<Ino>> {
        let have = self.inodes.lock().get(&ino).and_then(|w| w.upgrade());
        if let Some(i) = have {
            return Ok(i);
        }
        let (trees, v) = c.parts(self.id)?;
        let m = trees.get(&v.tree, (ino, 0))?.and_then(|b| Meta::read(&b)).ok_or(EIO)?;
        Ok(Ino::new(self, ino, m))
    }
    pub fn mounted_at(&self, d: &Spot) -> bool {
        MOUNTS.lock().iter().any(|m| m.spot() == *d)
    }
    /// Has anybody a file or folder open? `root` is where it is mounted.
    pub fn in_use(&self, root: &Arc<Dentry>) -> bool {
        root.prune(); // the first time it only notes who is not used
        while root.prune() > 0 {}
        let mut other = self.inodes.lock().values().filter_map(|w| w.upgrade()).collect::<Vec<_>>();
        other.retain(|i| Arc::strong_count(i) > 1 + (i.ino == ROOT) as usize + self.changed.lock().contains_key(&i.ino) as usize);
        !other.is_empty()
    }
}
/// Numbers of one state, as the first and last blocks of the disk have them.
struct Super {
    state: u64,
    pool: Ptr,
    next_id: u64,
    secret: [u8; 32],
}
fn super_places(disk: &dyn Disk, slot: u64) -> [u64; 2] {
    [EDGE / 2 + slot, disk.blocks() - EDGE / 2 - 1 - slot]
}
fn read_block(disk: &dyn Disk, b: u64) -> Res<Frame> {
    let f = Frame::spare();
    let g = Group::new();
    g.send(disk, Op::Read, b, vec![f.clone()]);
    g.wait(0)?;
    Ok(f)
}
impl Super {
    fn write(&self, disk: &dyn Disk, g: &Arc<Group>) {
        let f = Frame::spare();
        let b = bytes(&f);
        b.fill(0);
        b[..8].copy_from_slice(MAGIC);
        b[8..16].copy_from_slice(&self.state.to_le_bytes());
        b[16..24].copy_from_slice(&disk.blocks().to_le_bytes());
        self.pool.write(&mut b[24..48]);
        b[48..56].copy_from_slice(&self.next_id.to_le_bytes());
        b[64..96].copy_from_slice(&self.secret);
        let crc = crc32c(0, &b[..PAGE - 4]);
        b[PAGE - 4..].copy_from_slice(&crc.to_le_bytes());
        for place in super_places(disk, self.state % 2) {
            g.send(disk, Op::Write, place, vec![f.clone()]);
        }
    }
    /// The newest state on the disk.
    fn find(disk: &dyn Disk) -> Option<Super> {
        let places = [super_places(disk, 0), super_places(disk, 1)].concat();
        places.into_iter().filter_map(|p| Super::read(disk, p)).max_by_key(|s| s.state)
    }
    fn read(disk: &dyn Disk, place: u64) -> Option<Super> {
        let f = read_block(disk, place).ok()?;
        let b = bytes(&f);
        let good = &b[..8] == MAGIC && intact(&b[..PAGE - 4], u32::from_le_bytes(b[PAGE - 4..].try_into().unwrap())) && u64_at(b, 16) == disk.blocks();
        good.then(|| Super { state: u64_at(b, 8), pool: Ptr::read(&b[24..]), next_id: u64_at(b, 48), secret: b[64..96].try_into().unwrap() })
    }
}
/// Marks what one volume or snapshot has, beyond what older ones have.
fn walk(trees: &mut Trees, v: &Record, known: u64, seen: &mut dyn FnMut(Key, &[u8])) -> Res<()> {
    let known = known.max(v.tree.floor);
    trees.walk(v.tree.root, known, &mut |space, k, b| {
        let good = match k.1 >> 60 {
            0 if k.0 == LOST => b.is_empty(),
            0 => k.1 == 0 && Meta::read(b).is_some(),
            1 => file::names(b).is_some_and(|l| !l.is_empty()),
            2 => Extent::read(k, b).is_some_and(|e| e.made <= known || space.mark(e.block, e.crcs.len() as u32)),
            3 => true,
            _ => false,
        };
        if good {
            seen(k, b);
        }
        good
    })
}
fn start_space(blocks: u64) -> Space {
    let mut s = Space::new(blocks);
    s.mark(0, EDGE as u32);
    s.mark(blocks - EDGE, EDGE as u32);
    s
}
/// The state of the snapshot a volume or snapshot comes after.
fn known(vols: &BTreeMap<u64, Record>, v: &Record) -> u64 {
    vols.get(&v.prev).map_or(0, |p| p.state)
}

/// Tests let damaged blocks through, to see that nothing crashes on what is in
/// them (option sums=off).
static SUMS: Var<bool> = Var::new(true);
/// May something be written where only a pointer says that it belongs?
fn sure() -> bool {
    SUMS.get()
}
pub fn intact(b: &[u8], crc: u32) -> bool {
    crc32c(0, b) == crc || !SUMS.get()
}

impl Store {
    /// Writes an empty file system to a disk.
    pub fn format(disk: &Arc<dyn Disk>) -> Res<()> {
        if disk.blocks() < 1024 {
            return Err(ENOSPC);
        }
        let g = Group::new();
        let mut trees = Trees::new(disk.clone(), 1);
        trees.space = start_space(disk.blocks());
        let mut pool = Tree::default();
        trees.plant(&mut pool)?;
        let mut out = Vec::new();
        trees.seal(&mut pool, &mut out);
        for (b, f) in out {
            g.send(&**disk, Op::Write, b, vec![f]);
        }
        // Old numbers must not win against the new ones.
        for slot in 0..2 {
            for p in super_places(&**disk, slot) {
                g.send(&**disk, Op::Write, p, vec![Frame::zeroed().ok_or(ENOMEM)?]);
            }
        }
        g.wait(0)?;
        g.send(&**disk, Op::Flush, 0, Vec::new());
        g.wait(0)?;
        let mut secret = [0; 32];
        random::fill(&mut secret);
        Super { state: 1, pool: pool.root, next_id: 1, secret }.write(&**disk, &g);
        g.wait(0)?;
        g.send(&**disk, Op::Flush, 0, Vec::new());
        g.wait(0)
    }
    /// Reads the newest state of a disk and finds out what is free.
    pub fn open(disk: Arc<dyn Disk>, name: &str) -> Res<Arc<Store>> {
        if disk.blocks() < 1024 {
            return Err(EINVAL);
        }
        SUMS.set(crate::option("sums") != Some("off"));
        let s = Super::find(&*disk).ok_or(EINVAL)?;
        let mut trees = Trees::new(disk.clone(), s.state + 1);
        trees.space = start_space(disk.blocks());
        let pool = Tree { root: s.pool, ..Default::default() };
        let mut vols = BTreeMap::new();
        let mut whole = trees.walk(pool.root, 0, &mut |_, k, b| match k.0 {
            VOLUME => Record::read(k.1, b).map(|r| vols.insert(k.1, r)).is_some(),
            _ => k.0 & (DEAD << 60) != 0 && b.len() == 12,
        });
        for v in vols.values() {
            if v.prev != 0 && !vols.contains_key(&v.prev) {
                whole = Err(EIO);
            }
            whole = whole.and(walk(&mut trees, v, known(&vols, v), &mut |_, _| {}));
        }
        if whole.is_err() {
            // What is free is not known for sure, so nothing may be written.
            // The rest can still be read, and copied to another disk.
            println!("disk {}: damaged. It can only be read.", name);
        }
        let counts = trees.space.counts.clone();
        counts.changed.set(false);
        let store = Arc::new(Store {
            disk,
            name: name.into(),
            core: Slow::new(Core { trees, pool, vols, fresh: BTreeSet::new(), next_id: s.next_id }),
            commit: Turn::new(),
            counts,
            begun: Var::new(s.state),
            collecting: Var::new(false),
            collected: WaitQueue::new(),
            safe: Var::new(s.state),
            pages: Var::new(0),
            unsaved: Var::new(0),
            files: Var::new(0),
            since: Var::new(0),
            forget: Var::new(crate::time::now() + forget_every()),
            dead: Var::new(whole.is_err()),
            mounted: Mutex::new(Vec::new()),
            secret: s.secret,
        });
        static KEEPER: Var<bool> = Var::new(false);
        if !KEEPER.replace(true) {
            crate::proc::kernel_thread("keeper", keeper);
        }
        Ok(store)
    }
    /// A place in a folder for a name. Nobody outside can choose names that
    /// get the same one.
    pub fn hash(&self, name: &[u8]) -> u64 {
        let mut h = Blake::keyed(&self.secret);
        h.add(name);
        u64_at(&h.end(), 0) >> 4
    }
    pub fn changed_pages(&self, by: isize) {
        self.unsaved.set(self.unsaved.get().wrapping_add_signed(by));
    }
    fn fail(&self, why: &str) {
        if !self.dead.replace(true) {
            println!("disk {}: {}. Nothing more is written to it.", self.name, why);
        }
    }
    /// Runs a change of the trees that belongs into one state as a whole.
    pub fn change<T>(&self, f: impl FnOnce(&mut Core) -> Res<T>) -> Res<T> {
        let mut c = self.core.lock();
        if self.dead.get() {
            return Err(EROFS);
        }
        let r = f(&mut c);
        if matches!(r, Err(EIO | ENOSPC)) {
            self.fail("a change of files could not be finished");
        }
        self.counts.changed.set(true);
        r
    }

    // ---- space ----
    /// Blocks that only deleting may use, so that it is always possible.
    fn reserve(&self) -> u64 {
        (self.disk.blocks() / 50).clamp(128, 16384)
    }
    /// Every changed page needs its new block and, at worst, new blocks of the
    /// tree above it, each of them twice.
    fn wanted(&self, pages: usize) -> u64 {
        5 * (self.unsaved.get() + pages) as u64 + 10 * self.files.get() as u64
    }
    /// All blocks, and those a program can still fill.
    pub fn usage(&self) -> (u64, u64) {
        let free = self.counts.free.get() + self.counts.held.get();
        let free = free.saturating_sub(self.reserve() + self.wanted(0));
        (self.disk.blocks(), cell::mine().map_or(free, |c| self.share(c, free).max(0) as u64))
    }
    /// How much more a cell may take of what is free. It leaves at least as much
    /// to the others as it takes, and the last sixteenth of the disk to those
    /// outside of cells.
    fn share(&self, c: &Cell, free: u64) -> i64 {
        let last = (self.disk.blocks() / 16).min(1 << 20);
        (free as i64 - last as i64 - c.stored.get() / PAGE as i64) / 2
    }
    pub fn has_room(&self, pages: usize, new: bool) -> bool {
        if let Some(c) = cell::mine().filter(|_| new) {
            // Nor may it keep the others from changing anything.
            let free = self.counts.free.get().saturating_sub(self.reserve() + self.wanted(0));
            if self.share(c, free) < pages as i64 || self.unsaved.get() > most_unsaved() / 4 {
                return false;
            }
        }
        let keep = if new { self.reserve() } else { self.reserve() / 4 };
        !self.dead.get() && !self.counts.full.get() && self.unsaved.get() <= most_unsaved() && self.counts.free.get() >= keep + self.wanted(pages)
    }
    /// Makes sure that changes to so many pages can be saved, before they are
    /// made. Not with the trees locked.
    pub fn room(&self, pages: usize, new: bool) -> Res<()> {
        for _ in 0..4 {
            if self.has_room(pages, new) {
                return Ok(());
            }
            if self.dead.get() {
                return Err(EROFS);
            }
            // What was deleted can be used again two states later.
            self.save(true)?;
        }
        Err(ENOSPC)
    }

    // ---- saving ----
    /// Returns once everything up to now would survive a power cut.
    pub fn sync(&self) -> Res<()> {
        self.save(false)
    }
    /// Before a change to a file, with the trees not locked. Until the caller
    /// sleeps again no new state begins.
    pub fn still(&self) {
        crate::wait::surely(&self.collected, || !self.collecting.get());
    }
    fn unsaved(&self) -> bool {
        self.counts.changed.get() || self.unsaved.get() > 0 || self.files.get() > 0
    }
    fn save(&self, always: bool) -> Res<()> {
        // While changes are collected nobody can have made one that is not
        // among them.
        let more = always || self.unsaved() && !self.collecting.get();
        let want = self.begun.get() + more as u64;
        while self.safe.get() < want && !self.dead.get() {
            // Whoever comes first saves for all who wait.
            let _turn = self.commit.take();
            if self.safe.get() < want {
                self.commit(&[])?;
            }
        }
        if self.dead.get() {
            return Err(EIO);
        }
        Ok(())
    }
    /// Makes the next state and writes it, with `snaps` (volume, name) as
    /// snapshots. Holds `commit`.
    fn commit(&self, snaps: &[(u64, String)]) -> Res<()> {
        let r = self.write_state(snaps);
        if r.is_err() {
            self.fail("writing failed");
        }
        r.map_err(|_| EIO)
    }
    fn write_state(&self, snaps: &[(u64, String)]) -> Res<()> {
        if self.dead.get() {
            return Err(EIO);
        }
        let g = Group::new();
        if self.unsaved.get() > 1024 {
            // Most of it first, while others can still use the trees.
            let all = self.mounted.lock().clone();
            for v in all {
                let l: Vec<Arc<Ino>> = v.changed.lock().values().cloned().collect();
                for i in l {
                    i.save_pages(&mut self.core.lock(), &g)?;
                }
            }
        }
        // Files stay in memory until what they wrote has arrived. Else somebody
        // could read it from the disk too early.
        let mut files = Vec::new();
        let new = {
            let mut c = self.core.lock();
            self.collecting.set(true);
            let new = self.freeze(&mut c, &g, snaps, &mut files);
            self.collecting.set(false);
            self.collected.wake();
            new?
        };
        let disk = &*self.disk;
        g.wait(0)?;
        g.send(disk, Op::Flush, 0, Vec::new());
        g.wait(0)?;
        new.write(disk, &g);
        g.wait(0)?;
        g.send(disk, Op::Flush, 0, Vec::new());
        g.wait(0)?;
        self.safe.set(new.state);
        let mut c = self.core.lock();
        c.trees.safe = new.state;
        let changed = self.counts.changed.get();
        c.trees.space.settle(new.state);
        self.counts.changed.set(changed);
        c.trees.trim();
        drop(files);
        if forget_every() == 0 {
            self.forget.set(0);
            HURRY.wake();
        }
        Ok(())
    }
    /// Everything that changed goes into the trees, and the trees to the disk.
    /// After this the next state begins.
    fn freeze(&self, c: &mut Core, g: &Arc<Group>, snaps: &[(u64, String)], files: &mut Vec<Arc<Ino>>) -> Res<Super> {
        self.begun.set(c.trees.now);
        let mounted = self.mounted.lock().clone();
        for v in &mounted {
            // Now, for all, before anything here waits for the disk.
            v.changed.lock().values().for_each(|i| i.stop_writes());
        }
        for v in &mounted {
            let l = core::mem::take(&mut *v.changed.lock());
            self.files.set(self.files.get() - l.len());
            for (_, i) in l {
                if Arc::strong_count(&i) == 1 && i.meta.lock().nlink == 0 {
                    i.forget_changes();
                    continue;
                }
                i.save_pages(c, g)?;
                i.save_meta(c)?;
                files.push(i);
            }
            let unused = core::mem::take(&mut *v.unused.lock());
            for ino in unused {
                let (trees, r) = c.parts(v.id)?;
                if !file::remove(trees, &mut r.tree, ino)? {
                    v.unused.lock().push(ino); // the rest next time
                }
            }
        }
        let now = c.trees.now;
        let mut out = Vec::new();
        for r in c.vols.values_mut() {
            if r.tree.root.made == now {
                c.trees.seal(&mut r.tree, &mut out);
                c.fresh.insert(r.id);
            }
        }
        for (of, name) in snaps {
            let id = c.next_id;
            c.next_id += 2; // and one for a new list
            let v = c.vols.get_mut(of).ok_or(ENOENT)?;
            let s = Record { id, name: name.clone(), state: now, of: *of, origin: 0, time: crate::time::real(), ..v.clone() };
            v.prev = id;
            v.tree.shared = now;
            v.tree.dead = id + 1;
            c.fresh.extend([id, *of]);
            c.vols.insert(id, s);
        }
        for id in core::mem::take(&mut c.fresh) {
            if let Some(r) = c.vols.get(&id) {
                c.trees.put(&mut c.pool, (VOLUME, id), r.write())?;
            }
        }
        self.bury(c)?;
        c.trees.seal(&mut c.pool, &mut out);
        // Neighbours on the disk in one go.
        out.sort_by_key(|o| o.0);
        let mut out = out.into_iter().peekable();
        while let Some((b, f)) = out.next() {
            let mut run = vec![f];
            while run.len() < self.disk.longest() && out.peek().is_some_and(|n| n.0 == b + run.len() as u64) {
                run.push(out.next().unwrap().1);
            }
            g.send(&*self.disk, Op::Write, b, run);
        }
        c.trees.now += 1;
        self.counts.changed.set(mounted.iter().any(|v| !v.unused.lock().is_empty()));
        Ok(Super { state: now, pool: c.pool.root, next_id: c.next_id, secret: self.secret })
    }
    /// Blocks that only snapshots still need go to the lists on the disk.
    fn bury(&self, c: &mut Core) -> Res<()> {
        for d in core::mem::take(&mut c.trees.dead) {
            c.trees.put(&mut c.pool, (DEAD << 60 | d.list, d.start), dead_value(&d))?;
        }
        Ok(())
    }

    /// Tells the disk about some of what is free now. True if there may be more.
    fn forget(&self) -> bool {
        // Nobody else saves, compares or closes meanwhile.
        let _turn = self.commit.take();
        if self.dead.get() {
            return false;
        }
        // Programs must not notice that some is missing for a moment.
        let (mut left, mut l, mut more) = ((self.counts.free.get() / 8).min(1 << 18), Vec::new(), true);
        {
            let mut c = self.core.lock();
            while left > 0 && l.len() < 256 && more {
                match c.trees.space.take_free(left) {
                    Some((_, 0)) => {}
                    Some((s, n)) => {
                        left -= n;
                        l.push((s, n));
                    }
                    None => more = false,
                }
            }
        }
        let g = Group::new();
        l.iter().for_each(|(s, n)| g.send(&*self.disk, Op::Forget(*n), *s, Vec::new()));
        let _ = g.wait(0); // no harm if it did not
        let mut c = self.core.lock();
        l.iter().for_each(|(s, n)| c.trees.space.forgotten(*s, *n));
        more && !l.is_empty()
    }

    // ---- volumes ----
    pub fn create(&self, name: &str, (uid, gid): (u32, u32)) -> Res<()> {
        self.room(4, true)?;
        self.change(|c| {
            if c.named(name).is_some() {
                return Err(EEXIST);
            }
            let id = c.next_id;
            c.next_id += 2;
            let now = crate::time::real();
            let mut r = Record { id, name: name.into(), next_ino: ROOT + 1, time: now, ..Default::default() };
            r.tree.id = id;
            r.tree.dead = id + 1;
            c.trees.plant(&mut r.tree)?;
            let m = Meta { mode: S_IFDIR | 0o755, uid, gid, nlink: 2, atime: now, mtime: now, ctime: now, btime: now, ..Default::default() };
            c.trees.put(&mut r.tree, (ROOT, 0), m.write())?;
            c.vols.insert(id, r);
            c.fresh.insert(id);
            Ok(())
        })?;
        self.sync()
    }
    /// Keeps a volume as it is now under a further name.
    pub fn snapshot(&self, name: &str, new: &str) -> Res<()> {
        self.room(4, true)?;
        let _turn = self.commit.take();
        let of = {
            let c = self.core.lock();
            if c.named(new).is_some() {
                return Err(EEXIST);
            }
            let v = c.named(name).ok_or(ENOENT)?;
            if v.state != 0 {
                return Err(EINVAL);
            }
            v.id
        };
        self.commit(&[(of, new.into())])
    }
    /// A new volume that begins as a snapshot is.
    pub fn copy(&self, from: &str, new: &str) -> Res<()> {
        self.room(4, true)?;
        self.change(|c| {
            if c.named(new).is_some() {
                return Err(EEXIST);
            }
            let s = c.named(from).ok_or(ENOENT)?.clone();
            if s.state == 0 {
                return Err(EINVAL);
            }
            let id = c.next_id;
            c.next_id += 2;
            let tree = Tree { id, shared: s.state, floor: s.state, dead: id + 1, ..s.tree };
            c.vols.insert(id, Record { id, name: new.into(), tree, next_ino: s.next_ino, origin: s.id, time: crate::time::real(), ..Default::default() });
            c.fresh.insert(id);
            Ok(())
        })?;
        self.sync()
    }
    /// Gives a volume another name. Not one that is in use, nor one with snapshots, whose
    /// names begin with its own.
    pub fn rename(&self, name: &str, new: &str) -> Res<()> {
        self.room(4, false)?;
        self.change(|c| {
            if c.named(new).is_some() {
                return Err(EEXIST);
            }
            let v = c.named(name).ok_or(ENOENT)?;
            let (id, state) = (v.id, v.state);
            if state != 0 {
                return Err(EINVAL);
            }
            if c.vols.values().any(|o| o.of == id) || self.mounted.lock().iter().any(|m| m.id == id) {
                return Err(EBUSY);
            }
            c.vols.get_mut(&id).ok_or(EIO)?.name = new.into();
            c.fresh.insert(id);
            Ok(())
        })?;
        self.sync()
    }
    pub fn delete(&self, name: &str) -> Res<()> {
        self.room(4, false)?;
        self.change(|c| {
            let v = c.named(name).ok_or(ENOENT)?.clone();
            if c.vols.values().any(|o| o.origin == v.id || o.of == v.id) || self.mounted.lock().iter().any(|m| m.id == v.id) {
                return Err(EBUSY);
            }
            self.bury(c)?;
            if v.state != 0 {
                self.delete_snapshot(c, &v)?;
            } else {
                // Everything a snapshot or its origin does not have.
                let mut gone = Vec::new();
                let known = v.tree.shared.max(v.tree.floor);
                c.trees.blocks(v.tree.root, known, &mut |b, n| gone.push((b, n)))?;
                let now = c.trees.now;
                for (b, n) in gone {
                    c.trees.space.release(b, n, now);
                }
                self.dead_list(c, v.tree.dead, |_| None)?;
            }
            c.vols.remove(&v.id);
            c.fresh.remove(&v.id);
            c.trees.del(&mut c.pool, (VOLUME, v.id))?;
            Ok(())
        })?;
        self.sync()
    }
    /// Goes through a list of blocks only snapshots need, and empties it:
    /// `f` says to which list each one goes instead.
    fn dead_list(&self, c: &mut Core, list: u64, f: impl Fn(&Dead) -> Option<u64>) -> Res<()> {
        let key = DEAD << 60 | list;
        while let Some((k, v)) = c.trees.next(&c.pool, (key, 0))?.filter(|e| e.0 .0 == key) {
            let mut d = Dead { list, start: k.1, len: u32::from_le_bytes(v[..4].try_into().unwrap()), made: u64_at(&v, 4) };
            c.trees.del(&mut c.pool, k)?;
            if let Some(to) = f(&d) {
                d.list = to;
                c.trees.put(&mut c.pool, (DEAD << 60 | to, d.start), dead_value(&d))?;
            }
            crate::sched::breathe();
        }
        Ok(())
    }
    /// What came after the snapshot before and went before the next has only
    /// this one. The rest is needed by the one before.
    fn delete_snapshot(&self, c: &mut Core, s: &Record) -> Res<()> {
        let next = c.vols.values().find(|v| v.prev == s.id).ok_or(EIO)?.clone();
        let before = known(&c.vols, s).max(s.tree.floor);
        // First free, in a round of its own: the closure below cannot.
        let mut free = Vec::new();
        let key = DEAD << 60 | next.tree.dead;
        c.trees.each(&c.pool, (key, 0), (key, u64::MAX), &mut |k, v| {
            if u64_at(v, 4) > before {
                free.push((k.1, u32::from_le_bytes(v[..4].try_into().unwrap())));
            }
        })?;
        let now = c.trees.now;
        for (b, n) in free {
            c.trees.space.release(b, n, now);
        }
        self.dead_list(c, next.tree.dead, |d| (d.made <= before).then_some(s.tree.dead))?;
        let n = c.vols.get_mut(&next.id).ok_or(EIO)?;
        n.prev = s.prev;
        n.tree.dead = s.tree.dead;
        if n.state == 0 {
            n.tree.shared = before;
        }
        c.fresh.insert(next.id);
        Ok(())
    }

    // ---- use ----
    pub fn mount(self: &Arc<Self>, name: &str, at: &Spot) -> Res<()> {
        let v = {
            let mut c = self.core.lock();
            let r = c.named(name).ok_or(ENOENT)?;
            if r.state != 0 {
                return Err(EROFS); // copy it to a volume first
            }
            let id = r.id;
            if self.mounted.lock().iter().any(|m| m.id == id) {
                return Err(EBUSY);
            }
            let (trees, r) = c.parts(id)?;
            let mut unused = Vec::new();
            let r = trees.each(&r.tree, (LOST, 0), (LOST, u64::MAX), &mut |k, _| unused.push(k.1));
            if !self.dead.get() {
                r?;
            }
            let v = Arc::new(Volume {
                store: self.clone(),
                id,
                dev: ram::new_dev(),
                inodes: Mutex::new(BTreeMap::new()),
                changed: Mutex::new(BTreeMap::new()),
                unused: Mutex::new(unused),
                hand: Var::new(0),
            });
            let root = v.get(&mut c, ROOT)?;
            self.mounted.lock().push(v);
            root
        };
        mount(at, Dentry::new(v, None, Vec::new()));
        Ok(())
    }
    /// Everything is saved, unless `drop` says that it does not matter. Then
    /// it may also be in use.
    pub fn close(self: &Arc<Self>, drop: bool) -> Res<()> {
        let _turn = self.commit.take();
        let mut r = Ok(());
        if !drop && !self.dead.get() && self.unsaved() {
            r = self.commit(&[]);
        }
        let mut all = MOUNTS.lock().clone();
        all.retain(|m| m.root.inode.stored().is_some_and(|i| Arc::ptr_eq(&i.vol.store, self)));
        if !drop && all.iter().any(|m| m.root.inode.stored().is_some_and(|i| i.vol.in_use(&m.root))) {
            return Err(EBUSY);
        }
        for m in all {
            unmount(&m)?;
        }
        if !drop && !self.dead.get() && self.unsaved() {
            r = self.commit(&[]); // what came while we saved
        }
        self.dead.set(true); // files that are still open cannot write any more
        let l = core::mem::take(&mut *self.mounted.lock());
        for v in l {
            let changed = core::mem::take(&mut *v.changed.lock());
            core::mem::drop(changed);
        }
        STORES.lock().retain(|s| !Arc::ptr_eq(s, self));
        r
    }
    /// Goes through everything and compares it with what we believe.
    /// With `data` all contents are read, too.
    pub fn check(&self, data: bool) -> Res<String> {
        self.sync()?;
        let _turn = self.commit.take();
        let mut c = self.core.lock();
        let c = &mut *c;
        let mut found = start_space(self.disk.blocks());
        found.counts = Counts::new(0);
        let ours = core::mem::replace(&mut c.trees.space, found);
        let mut bad: Vec<String> = Vec::new();
        c.trees.thorough = true;
        let mut r = c.trees.walk(c.pool.root, 0, &mut |_, _, _| true);
        let mut files = 0;
        for (id, v) in &c.vols {
            let mut all: BTreeMap<u64, (Option<Meta>, u64, u64, u32)> = BTreeMap::new(); // blocks, end, names
            all.entry(ROOT).or_default().3 = 2;
            let mut going = BTreeSet::new(); // very long ones are removed in several rounds
            if r.is_ok() {
                r = walk(&mut c.trees, v, known(&c.vols, v), &mut |_, _| {});
            }
            // The whole tree again, for what is not only this one's.
            let e = c.trees.each(&v.tree, (0, 0), (u64::MAX, u64::MAX), &mut |k, b| match k.1 >> 60 {
                0 if k.0 != LOST => all.entry(k.0).or_default().0 = Meta::read(b),
                0 => _ = going.insert(k.1),
                1 => {
                    for (ino, mode, _) in file::names(b).unwrap_or_default() {
                        let dir = mode == S_IFDIR;
                        all.entry(ino).or_default().3 += if dir { 2 } else { 1 };
                        if dir {
                            all.entry(k.0).or_default().3 += 1;
                        }
                    }
                }
                2 => {
                    if let Some(x) = Extent::read(k, b) {
                        let f = all.entry(k.0).or_default();
                        f.1 += x.crcs.len() as u64;
                        f.2 = f.2.max(x.end());
                    }
                }
                _ => {}
            });
            r = r.and(e);
            files += all.len();
            // Names are in the trees at once, and what a file says about itself with the next
            // state. So who was changed since the last one does not have to fit.
            for m in self.mounted.lock().iter().filter(|m| m.id == *id) {
                all.retain(|ino, _| !m.changed.lock().contains_key(ino));
            }
            for (ino, (m, blocks, end, links)) in all {
                let Some(m) = m else {
                    if links == 0 && going.contains(&ino) {
                        continue;
                    }
                    bad.push(format!("{}: file {} is missing", v.name, ino));
                    continue;
                };
                if m.blocks != blocks || end > m.size.div_ceil(PAGE as u64) || m.nlink != links {
                    bad.push(format!("{}: file {}: {} blocks, found {}; size {}, last page {}; {} names, found {}", v.name, ino, m.blocks, blocks, m.size, end, m.nlink, links));
                }
            }
        }
        c.trees.thorough = false;
        let mut found = core::mem::replace(&mut c.trees.space, ours);
        let c1 = &self.counts.mended;
        c1.set(c1.get() + found.counts.mended.get());
        for v in c.vols.values().filter(|_| data) {
            r = r.and_then(|_| self.read_all(&mut c.trees, v, known(&c.vols, v).max(v.tree.floor), &mut bad));
        }
        if let Some(b) = c.trees.space.compare(&mut found) {
            bad.push(format!("block {} is not what it should be", b));
        }
        r?;
        if bad.is_empty() {
            Ok(format!("good, {} files, {} blocks free, {} held", files, self.counts.free.get(), self.counts.held.get()))
        } else {
            bad.truncate(20);
            println!("disk {}: {}", self.name, bad.join("; "));
            Err(EIO)
        }
    }
}
impl Store {
    /// Compares what files contain with its checksums.
    fn read_all(&self, trees: &mut Trees, v: &Record, known: u64, bad: &mut Vec<String>) -> Res<()> {
        let mut at = (0, 0);
        while let Some((k, b)) = trees.next(&v.tree, at)? {
            if trees.too_many() {
                trees.trim();
            }
            at = if k.1 == u64::MAX { (k.0 + 1, 0) } else { (k.0, k.1 + 1) };
            let Some(e) = Extent::read(k, &b).filter(|e| k.1 >> 60 == 2 && e.made > known) else { continue };
            let g = Group::new();
            let pages: Vec<Frame> = e.crcs.iter().map(|_| Frame::spare()).collect();
            for (i, l) in pages.chunks(self.disk.longest()).enumerate() {
                g.send(&*self.disk, Op::Read, e.block + (i * self.disk.longest()) as u64, l.to_vec());
            }
            g.wait(0)?;
            for (i, _) in pages.iter().enumerate().filter(|(i, p)| crc32c(0, bytes(p)) != e.crcs[*i]) {
                bad.push(format!("{}: page {} of file {} is damaged", v.name, e.first + i as u64, k.0));
            }
            crate::sched::breathe();
        }
        Ok(())
    }
}
fn dead_value(d: &Dead) -> Vec<u8> {
    let mut v = d.len.to_le_bytes().to_vec();
    v.extend_from_slice(&d.made.to_le_bytes());
    v
}

// ---- memory ----
fn most_unsaved() -> usize {
    (crate::mm::frame::total_pages() / 10).clamp(1024, 65536)
}
/// How much memory stays free when files are read.
pub fn low() -> usize {
    crate::mm::frame::total_pages() / 16
}
/// So many pages may be on their way to the disk at a time: each is a copy.
pub fn most_moving() -> usize {
    (crate::mm::frame::free_pages() / 8).clamp(64, 4096)
}
impl Store {
    /// Before a further page of a file goes into memory. Not with the trees
    /// locked.
    pub fn keep_free(&self) {
        if crate::mm::frame::free_pages() < low() && shrink(256) + super::image::shrink(256) == 0 && self.unsaved.get() > 256 && !self.dead.get() {
            // Nothing is left that could be read again: save, then it is.
            let _ = self.save(false);
            shrink(1024);
        }
    }
}
/// Pages of files in memory. What of them is not changed can be read again.
pub fn pages() -> usize {
    STORES.lock().iter().map(|s| s.pages.get()).sum()
}
/// Gives back about `want` pages of files that can be read again.
pub fn shrink(want: usize) -> usize {
    let mut n = 0;
    let vols: Vec<Arc<Volume>> = STORES.lock().iter().flat_map(|s| s.mounted.lock().clone()).collect();
    for round in 0..5 {
        for v in &vols {
            // Goes on where it stopped last time, and round once.
            let hand = v.hand.get();
            let l: Vec<Arc<Ino>> = {
                let a = v.inodes.lock();
                a.range(hand..).chain(a.range(..hand)).filter_map(|e| e.1.upgrade()).take(if round < 2 { 4096 } else { usize::MAX }).collect()
            };
            for i in l {
                if n >= want {
                    return n;
                }
                if round > 2 {
                    // Only pages in use are left.
                    i.unmap(2 * want);
                }
                n += i.shrink(want - n);
                v.hand.set(i.ino + 1);
            }
        }
    }
    n
}
/// And blocks of the trees, unless somebody works with them just now.
pub fn shrink_trees() -> usize {
    let all = STORES.lock().clone();
    all.iter().filter_map(|s| s.core.try_lock()).map(|mut c| c.trees.shrink()).sum()
}
pub fn sync_all() -> Res<()> {
    let all = STORES.lock().clone();
    all.iter().try_for_each(|s| s.sync())
}
/// How often disks are told what is free. It makes them faster and last longer, and
/// is not urgent. Tests want it all the time (trim=0).
fn forget_every() -> u64 {
    crate::option("trim").and_then(|t| t.parse::<u64>().ok()).unwrap_or(600) * 1_000_000_000
}
/// The kernel's own thread: saves what is older than five seconds and looks
/// after the memory.
fn keeper() {
    loop {
        let _ = crate::wait::until(|a| a(&HURRY), Some(crate::time::now() + 1_000_000_000), || None::<()>);
        if crate::mm::frame::free_pages() < low() {
            shrink(low() / 4);
            super::image::shrink(low() / 4);
        }
        let all = STORES.lock().clone();
        let mut files = 0;
        for s in all {
            files += s.mounted.lock().iter().map(|v| v.inodes.lock().len()).sum::<usize>();
            let now = crate::time::now();
            if s.dead.get() || !s.unsaved() {
                s.since.set(0);
            } else if s.since.get() == 0 {
                s.since.set(now);
            } else if now - s.since.get() > 4_000_000_000 || s.unsaved.get() > most_unsaved() / 2 {
                s.since.set(0);
                let _ = s.sync();
            }
            while now > s.forget.get() {
                if !s.forget() {
                    s.forget.set(now + forget_every());
                } else if forget_every() > 0 {
                    break; // the rest in a second
                }
            }
        }
        if files > crate::mm::frame::total_pages() / 16 {
            prune();
        }
    }
}
