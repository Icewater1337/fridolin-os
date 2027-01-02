//! Files: names, folders, mounts, open files.
//!
//! `Inode` is what a file system provides, `Dentry` a name in the tree,
//! `Spot` that name as seen through a mount, `File` one open file, `Ops` how an
//! open file behaves.
pub mod epoll;
pub mod events;
pub mod file;
pub mod image;
pub mod locks;
mod mount;
pub mod notify;
pub mod pipe;
pub mod procfs;
pub mod ram;
pub mod store;
pub mod view;

use crate::errno::*;
use crate::mm::frame::Frame;
use crate::mm::user::Buf;
use crate::sync::{Global, Mutex, Var};
use crate::wait::Turn;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
pub use file::{FdTable, File, Ops};
pub use mount::{become_root, hide, label, mount, show, unmount, Mount, Spot, ANYWHERE, MOUNTS};

pub type Name = Vec<u8>;

pub const S_IFMT: u32 = 0o170000;
pub const S_IFSOCK: u32 = 0o140000;
pub const S_IFLNK: u32 = 0o120000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFBLK: u32 = 0o060000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFIFO: u32 = 0o010000;

/// What stat returns. Times are nanoseconds since 1970.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub size: u64,
    pub blocks: u64,
    pub atime: i64,
    pub mtime: i64,
    pub ctime: i64,
    pub btime: i64,
}
#[derive(Default, Clone, Copy)]
pub struct Attr {
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub atime: Option<i64>,
    pub mtime: Option<i64>,
}
pub enum New<'a> {
    File,
    Dir,
    Link(&'a [u8]),
    Node(u32, u64), // type bits, device number
}
#[derive(Clone)]
pub struct Entry {
    pub name: Name,
    pub ino: u64,
    pub mode: u32,
}
#[derive(Clone, Copy, PartialEq)]
pub enum Rename {
    Replace,
    Keep,
    Exchange,
}

pub trait Inode: Send + Sync {
    fn stat(&self) -> Stat;
    fn lookup(&self, _name: &[u8]) -> Res<Arc<dyn Inode>> {
        Err(ENOTDIR)
    }
    fn create(&self, _name: &[u8], _what: New, _mode: u32, _uid: u32, _gid: u32) -> Res<Arc<dyn Inode>> {
        Err(EPERM)
    }
    fn link(&self, _name: &[u8], _to: &Arc<dyn Inode>) -> Res<()> {
        Err(EPERM)
    }
    fn unlink(&self, _name: &[u8], _dir: bool) -> Res<()> {
        Err(EPERM)
    }
    fn rename(&self, _old: &[u8], _to: &Arc<dyn Inode>, _new: &[u8], _how: Rename) -> Res<()> {
        Err(EPERM)
    }
    fn list(&self) -> Res<Vec<Entry>> {
        Err(ENOTDIR)
    }
    fn readlink(&self) -> Res<Vec<u8>> {
        Err(EINVAL)
    }
    /// Links that lead straight to a file, like /proc/self/fd/3.
    fn jump(&self) -> Option<Res<Spot>> {
        None
    }
    fn read_at(&self, _off: u64, _buf: &mut Buf) -> Res {
        Err(EINVAL)
    }
    /// `file::END` as the place means behind the last byte.
    fn write_at(&self, _off: u64, _buf: &mut Buf) -> Res {
        Err(EINVAL)
    }
    fn truncate(&self, _len: u64) -> Res<()> {
        Err(EINVAL)
    }
    /// Frees the pages of a range and leaves a hole, or reserves nothing.
    fn punch(&self, _off: u64, _len: u64) -> Res<()> {
        Err(EOPNOTSUPP)
    }
    /// EAGAIN: only after `bring`, which may take a while.
    fn page(&self, _idx: u64, _write: bool) -> Res<Frame> {
        Err(ENODEV)
    }
    fn bring(&self, _idx: u64, _write: bool) -> Res<()> {
        Err(EIO)
    }
    /// Before a program may write to its pages directly.
    fn written_soon(&self) -> Res<()> {
        Ok(())
    }
    /// Does this file have to be told about writes to its shared pages?
    fn watched(&self) -> bool {
        false
    }
    /// If so: this page can now be written at this address.
    fn written(&self, _space: u64, _va: usize, _idx: u64) {}
    /// Returns once everything written so far would survive a power cut.
    fn sync(&self) -> Res<()> {
        Ok(())
    }
    /// All blocks and free blocks of the file system, if it has its own.
    fn blocks(&self) -> Option<(u64, u64)> {
        None
    }
    /// A new file without a name in this folder's file system.
    fn nameless(&self, mode: u32, uid: u32, gid: u32) -> Res<Arc<dyn Inode>> {
        let f = ram::Ram::nameless_on(self.stat().dev, 0);
        f.set_attr(Attr { mode: Some(mode), uid: Some(uid), gid: Some(gid), ..Default::default() })?;
        Ok(f)
    }
    fn cached_page(&self, _idx: u64) -> Option<Frame> {
        None
    }
    fn set_attr(&self, _a: Attr) -> Res<()> {
        Err(EPERM)
    }
    /// Devices, pipes and generated files bring their own behaviour.
    fn open(&self, _flags: u32) -> Res<Option<Arc<dyn Ops>>> {
        Ok(None)
    }
    /// Names below change by themselves and must not be remembered.
    fn changing(&self) -> bool {
        false
    }
    fn ram(&self) -> Option<&ram::Ram> {
        None
    }
    fn stored(&self) -> Option<&store::file::Ino> {
        None
    }
    fn fs_type(&self) -> u32 {
        0x0102_1994
    }
}
pub fn same_inode(a: &Arc<dyn Inode>, b: &Arc<dyn Inode>) -> bool {
    core::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}
pub fn is_dir(i: &Arc<dyn Inode>) -> bool {
    i.stat().mode & S_IFMT == S_IFDIR
}

pub struct Dentry {
    pub inode: Arc<dyn Inode>,
    place: Mutex<(Option<Arc<Dentry>>, Name)>,
    children: Mutex<BTreeMap<Name, Arc<Dentry>>>,
    gone: Var<bool>,
    recent: Var<bool>,
}
/// Held while names change or are fetched from a disk, so that the names in
/// memory are those of the file system.
static NAMES: Turn = Turn::new();
impl Dentry {
    pub fn new(inode: Arc<dyn Inode>, parent: Option<Arc<Dentry>>, name: Name) -> Arc<Dentry> {
        Arc::new(Dentry {
            inode,
            place: Mutex::new((parent, name)),
            children: Mutex::new(BTreeMap::new()),
            gone: Var::new(false),
            recent: Var::new(true),
        })
    }
    pub fn is_dir(&self) -> bool {
        is_dir(&self.inode)
    }
    pub fn name(&self) -> Name {
        self.place.lock().1.clone()
    }
    pub fn deleted(&self) -> bool {
        self.gone.get()
    }
    /// Is this `above`, or somewhere below it?
    fn is_within(self: &Arc<Self>, above: &Arc<Dentry>) -> bool {
        let mut a = Some(self.clone());
        while let Some(d) = a {
            if Arc::ptr_eq(&d, above) {
                return true;
            }
            a = d.place.lock().0.clone();
        }
        false
    }
    fn child(self: &Arc<Self>, name: &[u8]) -> Res<Arc<Dentry>> {
        if name.len() > 255 {
            return Err(ENAMETOOLONG);
        }
        if let Some(d) = self.children.lock().get(name) {
            d.recent.set(true);
            return Ok(d.clone());
        }
        if self.inode.changing() {
            return self.child_now(name);
        }
        let _names = NAMES.take();
        self.child_now(name)
    }
    /// The same for who holds NAMES.
    fn child_now(self: &Arc<Self>, name: &[u8]) -> Res<Arc<Dentry>> {
        if let Some(d) = self.children.lock().get(name) {
            return Ok(d.clone());
        }
        if self.gone.get() {
            return Err(ENOENT);
        }
        let inode = self.inode.lookup(name)?;
        let d = Dentry::new(inode, Some(self.clone()), name.to_vec());
        if !self.inode.changing() {
            self.children.lock().insert(name.to_vec(), d.clone());
        }
        Ok(d)
    }
    pub fn forget(&self, name: &[u8]) {
        let d = self.children.lock().remove(name);
        if let Some(d) = d {
            d.gone.set(true);
        }
    }
    /// Lets go of names below that nobody uses and that were not looked up
    /// lately. Returns how many.
    fn prune(self: &Arc<Self>) -> usize {
        // Those above come before those below.
        let mut all = Vec::from([self.clone()]);
        let mut i = 0;
        while i < all.len() {
            let below: Vec<Arc<Dentry>> = all[i].children.lock().values().cloned().collect();
            all.extend(below);
            i += 1;
        }
        let mut n = 0;
        while let Some(d) = all.pop() {
            if all.len() % 256 == 0 {
                crate::smp::rest();
            }
            if d.recent.replace(false) || Arc::strong_count(&d) > 2 || !d.children.lock().is_empty() {
                continue;
            }
            let (above, name) = d.place.lock().clone();
            let Some(above) = above else { continue };
            let old = {
                let mut c = above.children.lock();
                if c.get(&name).is_some_and(|x| Arc::ptr_eq(x, &d)) { c.remove(&name) } else { None }
            };
            n += old.is_some() as usize;
        }
        n
    }
}
impl Drop for Dentry {
    /// One name holds the one above it. Without this loop a chain of them would
    /// go away in calls inside each other, and need more stack than there is.
    fn drop(&mut self) {
        let mut above = self.place.lock().0.take();
        while let Some(d) = above.and_then(Arc::into_inner) {
            above = d.place.lock().0.take();
        }
    }
}
/// Memory is short: gives back what can be read again. Not with a lock held.
pub fn make_room() -> bool {
    let mut n = store::shrink(1024) + image::shrink(1024);
    if n == 0 && store::sync_all().is_ok() {
        n = store::shrink(1024);
    }
    n += prune();
    // Names and blocks of the trees are small pieces: many have to go before a
    // whole page is free. And the first time they are only marked as not used
    // lately.
    let mut idle = 0;
    for _ in 0..64 {
        if idle == 2 || crate::mm::frame::enough(crate::mm::frame::payer()) {
            break;
        }
        let m = store::shrink_trees() + prune();
        idle = if m == 0 { idle + 1 } else { 0 };
        n += m;
    }
    n > 0
}
/// Forgets names of files on disks that are not in use.
pub fn prune() -> usize {
    let all = MOUNTS.lock().clone();
    all.iter().filter(|m| m.root.inode.watched()).map(|m| m.root.prune()).sum()
}

/// The inode behind things that only exist as an open file.
pub struct Anon {
    pub ino: u64,
    pub mode: u32,
}
impl Inode for Anon {
    fn stat(&self) -> Stat {
        Stat { dev: 14, ino: self.ino, mode: self.mode, nlink: 1, ..Default::default() }
    }
}
pub fn anon_file(ops: Arc<dyn Ops>, what: &str, flags: u32) -> Arc<File> {
    let ino = new_ino();
    let d = label(Arc::new(Anon { ino, mode: 0o600 }), format!("anon_inode:[{}]", what));
    File::new(ops, d, flags)
}

static NEXT_INO: Global<u64> = Global::new(2);
pub fn new_ino() -> u64 {
    let n = NEXT_INO.get();
    *n += 1;
    *n
}

#[derive(Clone)]
pub struct Place {
    pub root: Spot,
    pub cwd: Spot,
    pub umask: u32,
}
/// The result of following a path to its last part.
pub struct Found {
    pub parent: Spot,
    pub name: Name,
    pub spot: Option<Spot>,
    pub slash: bool,
    pub dots: bool,
}
impl Found {
    pub fn get(self) -> Res<Spot> {
        self.spot.ok_or(ENOENT)
    }
}

/// Follows `path`. The last part may be missing; everything before must exist.
pub fn follow(place: &Place, start: Spot, path: &[u8], last_link: bool) -> Res<Found> {
    if path.is_empty() {
        return Err(ENOENT);
    }
    let cred = crate::proc::cred();
    let mut cur = if path[0] == b'/' { place.root.clone() } else { start };
    let mut todo: Vec<Name> = Vec::new(); // reversed
    let mut slash = false;
    let push = |todo: &mut Vec<Name>, p: &[u8]| {
        for c in p.split(|&b| b == b'/').rev() {
            if !c.is_empty() {
                todo.push(c.to_vec());
            }
        }
    };
    push(&mut todo, path);
    if path.ends_with(b"/") {
        slash = true;
    }
    let mut links = 0;
    let mut found = Found { parent: cur.clone(), name: b".".to_vec(), spot: Some(cur.clone()), slash, dots: true };
    while let Some(name) = todo.pop() {
        let st = cur.inode.stat();
        if st.mode & S_IFMT != S_IFDIR {
            return Err(ENOTDIR);
        }
        cred.check(&st, 1)?;
        let last = todo.is_empty();
        if name == b"." {
            found = Found { parent: cur.clone(), name, spot: Some(cur.clone()), slash: true, dots: true };
            continue;
        }
        if name == b".." {
            if cur != place.root {
                cur = cur.up().ok_or(ENOENT)?;
            }
            found = Found { parent: cur.clone(), name, spot: Some(cur.clone()), slash: true, dots: true };
            continue;
        }
        let d = match cur.child(&name) {
            Ok(d) => d,
            Err(ENOENT) if last => return Ok(Found { parent: cur, name, spot: None, slash, dots: false }),
            Err(e) => return Err(e),
        };
        if d.inode.stat().mode & S_IFMT == S_IFLNK && (!last || last_link || slash) {
            links += 1;
            if links > 40 {
                return Err(ELOOP);
            }
            if let Some(j) = d.inode.jump() {
                let to = j?;
                found = Found { parent: cur.clone(), name, spot: Some(to.clone()), slash, dots: false };
                cur = to;
                continue;
            }
            let to = d.inode.readlink()?;
            if to.is_empty() {
                return Err(ENOENT);
            }
            if to[0] == b'/' {
                cur = place.root.clone();
                found = Found { parent: cur.clone(), name: b".".to_vec(), spot: Some(cur.clone()), slash, dots: true };
            }
            if last && to.ends_with(b"/") {
                slash = true;
            }
            push(&mut todo, &to);
            continue;
        }
        if last && slash && !d.is_dir() {
            return Err(ENOTDIR);
        }
        found = Found { parent: cur, name, spot: Some(d.clone()), slash, dots: false };
        cur = d;
    }
    Ok(found)
}

// ---- changes to the tree, with everything that hangs on them ----

/// May names in this folder be changed?
fn may_change(parent: &Spot) -> Res<()> {
    parent.writable()?;
    if parent.gone.get() {
        return Err(ENOENT);
    }
    crate::proc::cred().check(&parent.inode.stat(), 3)
}
pub fn create(f: &Found, what: New, mode: u32) -> Res<Spot> {
    if f.spot.is_some() {
        return Err(EEXIST);
    }
    if f.slash && !matches!(what, New::Dir) {
        return Err(ENOENT);
    }
    if f.name.len() > 255 {
        return Err(ENAMETOOLONG);
    }
    let _names = NAMES.take();
    may_change(&f.parent)?;
    let c = crate::proc::cred();
    let dir = matches!(what, New::Dir);
    let ps = f.parent.inode.stat();
    let gid = if ps.mode & 0o2000 != 0 { ps.gid } else { c.fsgid };
    let mode = if ps.mode & 0o2000 != 0 && dir { mode | 0o2000 } else { mode };
    f.parent.inode.create(&f.name, what, mode, c.fsuid, gid)?;
    let d = f.parent.child_now(&f.name)?;
    notify::event(&f.parent, notify::CREATE, &f.name, dir, 0);
    Ok(d)
}
pub fn link(old: &Spot, new: &Found) -> Res<()> {
    if new.spot.is_some() {
        return Err(EEXIST);
    }
    if old.is_dir() {
        return Err(EPERM);
    }
    if !Arc::ptr_eq(&old.mnt, &new.parent.mnt) && old.mnt.cell != ANYWHERE || old.inode.stat().dev != new.parent.inode.stat().dev {
        return Err(EXDEV);
    }
    let _names = NAMES.take();
    may_change(&new.parent)?;
    new.parent.inode.link(&new.name, &old.inode)?;
    notify::event(&new.parent, notify::CREATE, &new.name, false, 0);
    Ok(())
}
pub fn unlink(f: &Found, dir: bool) -> Res<()> {
    if f.dots {
        return Err(if !dir { EISDIR } else if f.name == b"." { EINVAL } else { ENOTEMPTY });
    }
    if f.spot.is_none() {
        return Err(ENOENT);
    }
    let _names = NAMES.take();
    let d = &f.parent.child_now(&f.name)?; // it may be another by now
    if f.parent.is_covered(&f.name) {
        return Err(EBUSY);
    }
    if dir && !d.is_dir() {
        return Err(ENOTDIR);
    }
    if !dir && d.is_dir() {
        return Err(EISDIR);
    }
    may_change(&f.parent)?;
    crate::proc::cred().check_sticky(&f.parent.inode.stat(), &d.inode.stat())?;
    f.parent.inode.unlink(&f.name, dir)?;
    f.parent.forget(&f.name);
    d.gone.set(true);
    notify::event(&f.parent, notify::DELETE, &f.name, dir, 0);
    notify::inode_event(&d.inode, if dir || d.inode.stat().nlink == 0 { notify::DELETE_SELF } else { notify::ATTRIB });
    Ok(())
}
pub fn rename(old: &Found, new: &Found, how: Rename) -> Res<()> {
    if old.dots || new.dots {
        return Err(EBUSY);
    }
    if old.spot.is_none() {
        return Err(ENOENT);
    }
    let _names = NAMES.take();
    let od = old.parent.child_now(&old.name)?;
    let nd = match new.parent.child_now(&new.name) {
        Ok(d) => Some(d),
        Err(ENOENT) => None,
        Err(e) => return Err(e),
    };
    if old.parent.is_covered(&old.name) || new.parent.is_covered(&new.name) {
        return Err(EBUSY);
    }
    if !Arc::ptr_eq(&old.parent.mnt, &new.parent.mnt) || old.parent.inode.stat().dev != new.parent.inode.stat().dev {
        return Err(EXDEV);
    }
    if new.slash && !od.is_dir() {
        return Err(ENOTDIR);
    }
    may_change(&old.parent)?;
    may_change(&new.parent)?;
    let cred = crate::proc::cred();
    cred.check_sticky(&old.parent.inode.stat(), &od.inode.stat())?;
    if let Some(nd) = &nd {
        cred.check_sticky(&new.parent.inode.stat(), &nd.inode.stat())?;
    }
    // A folder that moves gets another "..", which is a change to it.
    if !same_inode(&old.parent.inode, &new.parent.inode) {
        for d in [Some(&od), nd.as_ref().filter(|_| how == Rename::Exchange)].into_iter().flatten() {
            if d.is_dir() {
                cred.check(&d.inode.stat(), 2)?;
            }
        }
    }
    if let Some(nd) = &nd {
        if same_inode(&nd.inode, &od.inode) {
            return Ok(());
        }
        if how == Rename::Keep {
            return Err(EEXIST);
        }
        if how == Rename::Replace {
            match (od.is_dir(), nd.is_dir()) {
                (true, false) => return Err(ENOTDIR),
                (false, true) => return Err(EISDIR),
                _ => {}
            }
        }
    } else if how == Rename::Exchange {
        return Err(ENOENT);
    }
    if od.is_dir() {
        // A folder must not move into itself.
        if new.parent.d.is_within(&od.d) {
            return Err(EINVAL);
        }
    }
    let dir = od.is_dir();
    old.parent.inode.rename(&old.name, &new.parent.inode, &new.name, how)?;
    let a = old.parent.children.lock().remove(&old.name);
    let b = new.parent.children.lock().remove(&new.name);
    if let Some(a) = a {
        *a.place.lock() = (Some(new.parent.d.clone()), new.name.clone());
        new.parent.children.lock().insert(new.name.clone(), a);
    }
    if let Some(b) = b {
        if how == Rename::Exchange {
            *b.place.lock() = (Some(old.parent.d.clone()), old.name.clone());
            old.parent.children.lock().insert(old.name.clone(), b);
        } else {
            b.gone.set(true);
            notify::inode_event(&b.inode, notify::DELETE_SELF);
        }
    }
    let cookie = notify::cookie();
    notify::event(&old.parent, notify::MOVED_FROM, &old.name, dir, cookie);
    notify::event(&new.parent, notify::MOVED_TO, &new.name, dir, cookie);
    notify::inode_event(&od.inode, notify::MOVE_SELF);
    Ok(())
}
static ROOT: Global<Option<Spot>> = Global::new(None);

pub fn root_place() -> Place {
    let r = ROOT.get().clone().expect("file system");
    Place { root: r.clone(), cwd: r, umask: 0o022 }
}
/// For the kernel's own use during start.
pub fn at(path: &str) -> Res<Spot> {
    let p = root_place();
    follow(&p, p.root.clone(), path.as_bytes(), true)?.get()
}
pub fn folder(path: &str) -> Spot {
    let p = root_place();
    let f = follow(&p, p.root.clone(), path.as_bytes(), true).expect(path);
    match &f.spot {
        Some(d) => d.clone(),
        None => create(&f, New::Dir, 0o755).expect(path),
    }
}

/// Builds the tree: the program image as root, then /proc, /dev, /sys, /tmp.
pub fn init(image: &'static [u8]) {
    let root = ram::Ram::new_fs(0o755);
    if let Err(e) = image::load(&root, image) {
        println!("program image: {}", e);
    }
    let root = Mount::new(Dentry::new(root, None, Vec::new()), 0, false, true);
    *ROOT.get() = Some(root.spot());
    MOUNTS.lock().push(root);
    for p in ["/proc", "/dev", "/sys", "/tmp", "/run", "/root"] {
        folder(p);
    }
    mount(&folder("/proc"), Dentry::new(procfs::root(), None, Vec::new()));
    mount(&folder("/sys"), Dentry::new(procfs::sys(), None, Vec::new()));
    mount(&folder("/dev"), Dentry::new(ram::Ram::new_fs(0o755), None, Vec::new()));
    crate::dev::populate(&folder("/dev"));
    mount(&folder("/tmp"), Dentry::new(ram::Ram::new_fs(0o1777), None, Vec::new()));
}
