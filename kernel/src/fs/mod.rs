//! Files: names, folders, mounts, open files.
//!
//! `Inode` is what a file system provides, `Dentry` a name in the tree,
//! `File` one open file, `Ops` how an open file behaves.
pub mod epoll;
pub mod events;
pub mod file;
pub mod image;
pub mod locks;
pub mod notify;
pub mod pipe;
pub mod procfs;
pub mod ram;
pub mod store;

use crate::errno::*;
use crate::mm::frame::Frame;
use crate::mm::user::Buf;
use crate::sync::{Global, Mutex, Var};
use crate::wait::Turn;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
pub use file::{FdTable, File, Ops};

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
    fn jump(&self) -> Option<Res<Arc<Dentry>>> {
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
    fn open(&self, _dentry: &Arc<Dentry>, _flags: u32) -> Res<Option<Arc<dyn Ops>>> {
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
    mounted: Mutex<Option<Arc<Dentry>>>,
    covers: Mutex<Option<Arc<Dentry>>>,
    gone: Var<bool>,
    ro: Var<bool>,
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
            mounted: Mutex::new(None),
            covers: Mutex::new(None),
            gone: Var::new(false),
            ro: Var::new(false),
            recent: Var::new(true),
        })
    }
    pub fn read_only(&self) -> bool {
        self.ro.get()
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
    fn into_mount(self: Arc<Self>) -> Arc<Dentry> {
        let mut d = self;
        loop {
            let m = d.mounted.lock().clone();
            match m {
                Some(m) => d = m,
                None => return d,
            }
        }
    }
    /// The folder above, across the border of a mount.
    pub fn up(self: &Arc<Self>) -> Arc<Dentry> {
        let mut d = self.clone();
        loop {
            let c = d.covers.lock().clone();
            match c {
                Some(c) => d = c,
                None => break,
            }
        }
        let p = d.place.lock().0.clone();
        match p {
            Some(p) => p.into_mount(),
            None => d.into_mount(),
        }
    }
    /// The full name, as seen from `root`.
    pub fn path(self: &Arc<Self>, root: &Arc<Dentry>) -> Vec<u8> {
        let mut parts: Vec<Name> = Vec::new();
        let mut d = self.clone();
        loop {
            if Arc::ptr_eq(&d, root) {
                break;
            }
            let c = d.covers.lock().clone();
            if let Some(c) = c {
                d = c;
                continue;
            }
            let (p, n) = {
                let g = d.place.lock();
                (g.0.clone(), g.1.clone())
            };
            let Some(p) = p else {
                if !n.is_empty() {
                    parts.push(n); // pipes, sockets and the like: just their label
                    let mut out = Vec::new();
                    for x in parts.iter().rev() {
                        out.extend_from_slice(x);
                    }
                    return out;
                }
                break;
            };
            parts.push(n);
            d = p.into_mount_below(&d);
        }
        let mut out = Vec::new();
        for p in parts.iter().rev() {
            out.push(b'/');
            out.extend_from_slice(p);
        }
        if out.is_empty() {
            out.push(b'/');
        }
        if self.gone.get() {
            out.extend_from_slice(b" (deleted)");
        }
        out
    }
    fn into_mount_below(self: Arc<Self>, _child: &Arc<Dentry>) -> Arc<Dentry> {
        self
    }
    fn forget(&self, name: &[u8]) {
        let d = self.children.lock().remove(name);
        if let Some(d) = d {
            d.gone.set(true);
        }
    }
    /// Lets go of names below that nobody uses and that were not looked up
    /// lately. Returns how many.
    fn prune(&self) -> usize {
        let all: Vec<Arc<Dentry>> = self.children.lock().values().cloned().collect();
        let mut n = 0;
        for d in all {
            n += d.prune();
            let used = d.recent.replace(false) || Arc::strong_count(&d) > 2 || d.mounted.lock().is_some() || !d.children.lock().is_empty();
            if !used {
                let name = d.name();
                let old = self.children.lock().remove(&name);
                drop(old);
                n += 1;
            }
        }
        n
    }
}
/// Memory is short: gives back what can be read again. Not with a lock held.
pub fn make_room() -> bool {
    let mut n = store::shrink(1024);
    if n == 0 && store::sync_all().is_ok() {
        n = store::shrink(1024);
    }
    n + prune() > 0 && n > 0
}
/// Forgets names of files on disks that are not in use.
pub fn prune() -> usize {
    let all = MOUNTS.lock().clone();
    all.iter().filter(|m| m.inode.watched()).map(|m| m.prune()).sum()
}

/// A name for something that is not in the tree: a pipe, a socket, an epoll.
pub fn label(inode: Arc<dyn Inode>, text: alloc::string::String) -> Arc<Dentry> {
    Dentry::new(inode, None, text.into_bytes())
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
    pub root: Arc<Dentry>,
    pub cwd: Arc<Dentry>,
    pub umask: u32,
}
/// The result of following a path to its last part.
pub struct Found {
    pub parent: Arc<Dentry>,
    pub name: Name,
    pub dentry: Option<Arc<Dentry>>,
    pub slash: bool,
    pub dots: bool,
}
impl Found {
    pub fn get(self) -> Res<Arc<Dentry>> {
        self.dentry.ok_or(ENOENT)
    }
}

/// Follows `path`. The last part may be missing; everything before must exist.
pub fn follow(place: &Place, start: Arc<Dentry>, path: &[u8], last_link: bool) -> Res<Found> {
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
    let mut found = Found { parent: cur.clone(), name: b".".to_vec(), dentry: Some(cur.clone()), slash, dots: true };
    while let Some(name) = todo.pop() {
        let st = cur.inode.stat();
        if st.mode & S_IFMT != S_IFDIR {
            return Err(ENOTDIR);
        }
        cred.check(&st, 1)?;
        let last = todo.is_empty();
        if name == b"." {
            found = Found { parent: cur.clone(), name, dentry: Some(cur.clone()), slash: true, dots: true };
            continue;
        }
        if name == b".." {
            if !Arc::ptr_eq(&cur, &place.root) {
                cur = cur.up();
            }
            found = Found { parent: cur.clone(), name, dentry: Some(cur.clone()), slash: true, dots: true };
            continue;
        }
        let d = match cur.child(&name) {
            Ok(d) => d,
            Err(ENOENT) if last => return Ok(Found { parent: cur, name, dentry: None, slash, dots: false }),
            Err(e) => return Err(e),
        };
        let d = d.into_mount();
        if d.inode.stat().mode & S_IFMT == S_IFLNK && (!last || last_link || slash) {
            links += 1;
            if links > 40 {
                return Err(ELOOP);
            }
            if let Some(j) = d.inode.jump() {
                let to = j?;
                found = Found { parent: cur.clone(), name, dentry: Some(to.clone()), slash, dots: false };
                cur = to;
                continue;
            }
            let to = d.inode.readlink()?;
            if to.is_empty() {
                return Err(ENOENT);
            }
            if to[0] == b'/' {
                cur = place.root.clone();
                found = Found { parent: cur.clone(), name: b".".to_vec(), dentry: Some(cur.clone()), slash, dots: true };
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
        found = Found { parent: cur, name, dentry: Some(d.clone()), slash, dots: false };
        cur = d;
    }
    Ok(found)
}

// ---- changes to the tree, with everything that hangs on them ----

fn may_change(parent: &Arc<Dentry>) -> Res<()> {
    if parent.gone.get() {
        return Err(ENOENT);
    }
    crate::proc::cred().check(&parent.inode.stat(), 3)
}
pub fn create(f: &Found, what: New, mode: u32) -> Res<Arc<Dentry>> {
    if f.dentry.is_some() {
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
pub fn link(old: &Arc<Dentry>, new: &Found) -> Res<()> {
    if new.dentry.is_some() {
        return Err(EEXIST);
    }
    if old.is_dir() {
        return Err(EPERM);
    }
    if old.inode.stat().dev != new.parent.inode.stat().dev {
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
    if f.dentry.is_none() {
        return Err(ENOENT);
    }
    let _names = NAMES.take();
    let d = &f.parent.child_now(&f.name)?.into_mount(); // it may be another by now
    if d.covers.lock().is_some() {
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
    if old.dentry.is_none() {
        return Err(ENOENT);
    }
    let _names = NAMES.take();
    let od = old.parent.child_now(&old.name)?.into_mount();
    let nd = match new.parent.child_now(&new.name) {
        Ok(d) => Some(d.into_mount()),
        Err(ENOENT) => None,
        Err(e) => return Err(e),
    };
    if od.covers.lock().is_some() || nd.as_ref().is_some_and(|d| d.covers.lock().is_some()) {
        return Err(EBUSY);
    }
    if old.parent.inode.stat().dev != new.parent.inode.stat().dev {
        return Err(EXDEV);
    }
    if new.slash && !od.is_dir() {
        return Err(ENOTDIR);
    }
    may_change(&old.parent)?;
    may_change(&new.parent)?;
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
        let mut p = new.parent.clone();
        loop {
            if Arc::ptr_eq(&p, &od) {
                return Err(EINVAL);
            }
            let up = p.up();
            if Arc::ptr_eq(&up, &p) {
                break;
            }
            p = up;
        }
    }
    let dir = od.is_dir();
    old.parent.inode.rename(&old.name, &new.parent.inode, &new.name, how)?;
    let a = old.parent.children.lock().remove(&old.name);
    let b = new.parent.children.lock().remove(&new.name);
    if let Some(a) = a {
        *a.place.lock() = (Some(new.parent.clone()), new.name.clone());
        new.parent.children.lock().insert(new.name.clone(), a);
    }
    if let Some(b) = b {
        if how == Rename::Exchange {
            *b.place.lock() = (Some(old.parent.clone()), old.name.clone());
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
pub fn mount(at: &Arc<Dentry>, root: Arc<Dentry>) {
    *root.covers.lock() = Some(at.clone());
    *at.mounted.lock() = Some(root.clone());
    MOUNTS.lock().push(root);
}
/// Takes away what is mounted at `root`. Files that are open stay usable.
pub fn unmount(root: &Arc<Dentry>) -> Res<()> {
    let at = root.covers.lock().take().ok_or(EINVAL)?;
    *at.mounted.lock() = None;
    MOUNTS.lock().retain(|m| !Arc::ptr_eq(m, root));
    // What is remembered below holds what is above it and the other way round,
    // so it would stay in memory for ever. Files still open keep working.
    let mut all = Vec::from([root.clone()]);
    while let Some(d) = all.pop() {
        let below = core::mem::take(&mut *d.children.lock());
        all.extend(below.into_values());
    }
    Ok(())
}
pub static MOUNTS: Mutex<Vec<Arc<Dentry>>> = Mutex::new(Vec::new());
static ROOT: Global<Option<Arc<Dentry>>> = Global::new(None);

pub fn root_place() -> Place {
    let r = ROOT.get().clone().expect("file system");
    Place { root: r.clone(), cwd: r, umask: 0o022 }
}
/// For the kernel's own use during start.
pub fn at(path: &str) -> Res<Arc<Dentry>> {
    let p = root_place();
    follow(&p, p.root.clone(), path.as_bytes(), true)?.get()
}
fn folder(path: &str) -> Arc<Dentry> {
    let p = root_place();
    let f = follow(&p, p.root.clone(), path.as_bytes(), true).expect(path);
    match &f.dentry {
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
    *ROOT.get() = Some(Dentry::new(root, None, Vec::new()));
    for p in ["/proc", "/dev", "/sys", "/tmp", "/run", "/root"] {
        folder(p);
    }
    mount(&folder("/proc"), Dentry::new(procfs::root(), None, Vec::new()));
    mount(&folder("/sys"), Dentry::new(procfs::sys(), None, Vec::new()));
    mount(&folder("/dev"), Dentry::new(ram::Ram::new_fs(0o755), None, Vec::new()));
    crate::dev::populate();
    mount(&folder("/tmp"), Dentry::new(ram::Ram::new_fs(0o1777), None, Vec::new()));
}
pub fn make_node(path: &str, what: New, mode: u32) {
    let p = root_place();
    let f = follow(&p, p.root.clone(), path.as_bytes(), false).expect(path);
    if f.dentry.is_none() {
        create(&f, what, mode).expect(path);
    }
}
