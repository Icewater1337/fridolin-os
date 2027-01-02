//! Which part of the tree is seen where.
//!
//! The names of a file system exist once in memory (`Dentry`), however often it
//! is mounted. A `Spot` is a name together with the mount it was reached
//! through: that says what is above it, and what may be done with it.
//! Everybody outside of cells shares one set of mounts, and every cell has its
//! own (`view`).
use super::*;
use core::ops::Deref;

/// Something mounted: in which folder, under which name.
type Below = (Arc<Dentry>, Name, Arc<Mount>);
pub struct Mount {
    pub root: Arc<Dentry>,
    /// The folder this is in, and its name there. Nothing: the root of a view.
    on: Mutex<Option<(Spot, Name)>>,
    /// What is mounted within this one: in which folder, under which name. Of
    /// two at the same place the later one counts.
    below: Mutex<Vec<Below>>,
    pub ro: Var<bool>,
    /// Devices can be used here.
    pub devices: bool,
    /// The cell whose view this belongs to.
    pub cell: u16,
}
/// The cell number of mounts that belong to nobody: those of pipes and sockets.
pub const ANYWHERE: u16 = u16::MAX;
impl Mount {
    pub fn new(root: Arc<Dentry>, cell: u16, ro: bool, devices: bool) -> Arc<Mount> {
        Arc::new(Mount { root, on: Mutex::new(None), below: Mutex::new(Vec::new()), ro: Var::new(ro), devices, cell })
    }
    pub fn spot(self: &Arc<Self>) -> Spot {
        Spot { mnt: self.clone(), d: self.root.clone() }
    }
    pub fn on(&self) -> Option<(Spot, Name)> {
        self.on.lock().clone()
    }
    /// What is mounted under this name in this folder.
    fn over(&self, dir: &Arc<Dentry>, name: &[u8]) -> Option<Arc<Mount>> {
        self.below.lock().iter().rev().find(|(d, n, _)| Arc::ptr_eq(d, dir) && n == name).map(|b| b.2.clone())
    }
    pub fn children(&self) -> Vec<Below> {
        self.below.lock().clone()
    }
    /// Puts `m` over a name in a folder.
    pub fn attach(self: &Arc<Self>, dir: &Arc<Dentry>, name: Name, m: &Arc<Mount>) {
        *m.on.lock() = Some((Spot { mnt: self.clone(), d: dir.clone() }, name.clone()));
        self.below.lock().push((dir.clone(), name, m.clone()));
    }
    pub fn detach(self: &Arc<Self>) -> bool {
        let Some((s, _)) = self.on.lock().take() else { return false };
        let gone: Vec<_> = {
            let mut b = s.mnt.below.lock();
            let (mine, rest) = core::mem::take(&mut *b).into_iter().partition(|x| Arc::ptr_eq(&x.2, self));
            *b = rest;
            mine
        };
        drop(gone);
        true
    }
    /// Those above and below know each other, so none would ever go away.
    pub fn take_apart(&self) {
        let b = core::mem::take(&mut *self.below.lock());
        let o = self.on.lock().take();
        drop((b, o));
    }
}

/// A place in the tree.
#[derive(Clone)]
pub struct Spot {
    pub mnt: Arc<Mount>,
    pub d: Arc<Dentry>,
}
impl Deref for Spot {
    type Target = Dentry;
    fn deref(&self) -> &Dentry {
        &self.d
    }
}
impl PartialEq for Spot {
    fn eq(&self, o: &Spot) -> bool {
        Arc::ptr_eq(&self.d, &o.d) && Arc::ptr_eq(&self.mnt, &o.mnt)
    }
}
impl Spot {
    /// The root of its mount?
    pub fn is_root(&self) -> bool {
        Arc::ptr_eq(&self.d, &self.mnt.root)
    }
    fn with(&self, d: Arc<Dentry>) -> Spot {
        Spot { mnt: self.mnt.clone(), d }
    }
    /// What this folder has under a name: what is mounted there, or else its own.
    /// A name that was covered stays so, whatever becomes of what is below.
    pub fn child(&self, name: &[u8]) -> Res<Spot> {
        match self.mnt.over(&self.d, name) {
            Some(m) => Ok(m.spot()),
            None => self.d.child(name).map(|d| self.with(d)),
        }
    }
    /// The same for who holds NAMES.
    pub(super) fn child_now(&self, name: &[u8]) -> Res<Spot> {
        match self.mnt.over(&self.d, name) {
            Some(m) => Ok(m.spot()),
            None => self.d.child_now(name).map(|d| self.with(d)),
        }
    }
    /// All names in this folder.
    pub fn list(&self) -> Res<Vec<Entry>> {
        let mut l = self.d.inode.list()?;
        for (dir, name, m) in self.mnt.below.lock().iter() {
            if Arc::ptr_eq(dir, &self.d) && !l.iter().any(|e| e.name == *name) {
                let s = m.root.inode.stat();
                l.push(Entry { name: name.clone(), ino: s.ino, mode: s.mode });
            }
        }
        Ok(l)
    }
    /// Is something mounted under this name?
    pub fn is_covered(&self, name: &[u8]) -> bool {
        self.mnt.over(&self.d, name).is_some()
    }
    /// What is seen at this place, if something was mounted over it.
    pub fn top(self) -> Spot {
        let (dir, name) = match (self.is_root(), self.mnt.on()) {
            (true, Some(on)) => on,
            (true, None) => return self,
            _ => {
                let (p, n) = self.d.place.lock().clone();
                match p {
                    Some(p) => (self.with(p), n),
                    None => return self,
                }
            }
        };
        match dir.mnt.over(&dir.d, &name) {
            Some(m) if !Arc::ptr_eq(&m, &self.mnt) => m.spot(),
            _ => self,
        }
    }
    /// The folder above, across the border of a mount. The root of everything
    /// is above itself. None: somebody moved this out of what the mount shows,
    /// and what is above now is none of the caller's business.
    pub fn up(&self) -> Option<Spot> {
        if self.is_root() {
            return Some(self.mnt.on().map_or_else(|| self.clone(), |(s, _)| s.top()));
        }
        let Some(p) = self.d.place.lock().0.clone() else { return Some(self.clone()) };
        if self.mnt.root.place.lock().0.is_some() {
            // The mount shows only a part of its file system.
            let mut a = p.clone();
            while !Arc::ptr_eq(&a, &self.mnt.root) {
                let next = a.place.lock().0.clone();
                a = next?;
            }
        }
        Some(self.with(p).top())
    }
    /// The full name, as seen from `root`, for people to read.
    pub fn path(&self, root: &Spot) -> Vec<u8> {
        self.full(root).unwrap_or(b"(too long)".to_vec())
    }
    /// The same for programs. A folder can be deeper than any name may be long.
    pub fn full(&self, root: &Spot) -> Res<Vec<u8>> {
        let mut parts: Vec<Name> = Vec::new();
        let mut len = 0;
        let mut at = self.clone();
        let mut lost = false;
        while at != *root {
            if at.is_root() {
                let Some((s, n)) = at.mnt.on() else {
                    lost = !self.is_foreign();
                    break;
                };
                len += n.len() + 1;
                parts.push(n);
                at = s;
                continue;
            }
            let (p, n) = at.d.place.lock().clone();
            let Some(p) = p else {
                if !n.is_empty() {
                    return Ok(n); // pipes, sockets and the like: just their label
                }
                lost = true;
                break;
            };
            len += n.len() + 1;
            parts.push(n);
            if len >= 4096 {
                return Err(ENAMETOOLONG);
            }
            at = at.with(p);
        }
        let mut out = Vec::new();
        if lost {
            out.extend_from_slice(b"(unreachable)");
            if root.mnt.cell != 0 {
                return Ok(out); // the names are of a part it does not see
            }
        }
        for p in parts.iter().rev() {
            out.push(b'/');
            out.extend_from_slice(p);
        }
        if out.is_empty() {
            out.push(b'/');
        }
        if self.d.gone.get() {
            out.extend_from_slice(b" (deleted)");
        }
        Ok(out)
    }
    /// Does this belong to a view the caller is not in? A program in a cell can
    /// be given open files from outside. They are of use as they are, but not
    /// to get anywhere from there.
    pub fn is_foreign(&self) -> bool {
        let here = crate::cell::here();
        here != 0 && self.mnt.cell != here && self.mnt.cell != ANYWHERE
    }
    /// May anything be changed that is reached this way?
    pub fn writable(&self) -> Res<()> {
        if self.mnt.ro.get() || self.is_foreign() {
            Err(EROFS)
        } else {
            Ok(())
        }
    }
}

/// The mounts everybody outside of cells sees.
pub static MOUNTS: Mutex<Vec<Arc<Mount>>> = Mutex::new(Vec::new());
pub fn mount(at: &Spot, root: Arc<Dentry>) {
    put(at, Mount::new(root, 0, false, true));
}
/// Shows something that is in the tree at a second place too, where it cannot be changed.
pub fn show(from: &Spot, at: &Spot) -> Res<()> {
    if from.is_dir() != at.is_dir() {
        return Err(ENOTDIR);
    }
    if at.mnt.cell != 0 || from.d.place.lock().0.is_none() {
        return Err(EINVAL); // whole file systems are mounted
    }
    put(at, Mount::new(from.d.clone(), 0, true, false));
    Ok(())
}
/// And no longer. Files that are open stay usable, and the other place as it is.
pub fn hide(at: &Spot) -> Res<()> {
    if !at.is_root() || at.d.place.lock().0.is_none() || !at.mnt.detach() {
        return Err(EINVAL);
    }
    take_out(&at.mnt);
    Ok(())
}
/// Makes what is mounted at a place the root of everything, for the caller and whoever it
/// starts from now on. What was mounted in the old root is in the new one.
pub fn become_root(at: &Spot) -> Res<()> {
    let old = ROOT.get().clone().ok_or(EINVAL)?;
    let place = crate::sched::current().place.lock().clone();
    if !at.is_root() || at.mnt.cell != 0 || *at == old || place.lock().root != old {
        return Err(EINVAL);
    }
    at.mnt.detach();
    for (dir, name, m) in old.mnt.children() {
        if Arc::ptr_eq(&dir, &old.d) && m.detach() {
            at.mnt.attach(&at.d, name, &m);
        }
    }
    *ROOT.get() = Some(at.clone());
    take_out(&old.mnt);
    take_out(&at.mnt);
    MOUNTS.lock().insert(0, at.mnt.clone()); // the first is the root (procfs)
    let mut p = place.lock();
    let before = (core::mem::replace(&mut p.root, at.clone()), core::mem::replace(&mut p.cwd, at.clone()));
    drop(p);
    drop(before);
    Ok(())
}
fn put(at: &Spot, m: Arc<Mount>) {
    let (dir, name) = match (at.is_root(), at.mnt.on()) {
        (true, Some(on)) => on,
        _ => {
            let (p, n) = at.d.place.lock().clone();
            (at.with(p.expect("a place for a mount")), n)
        }
    };
    dir.mnt.attach(&dir.d, name, &m);
    MOUNTS.lock().push(m);
}
/// Takes a mount away. Files that are open stay usable.
pub fn unmount(m: &Arc<Mount>) -> Res<()> {
    if !m.detach() {
        return Err(EINVAL);
    }
    take_out(m);
    forget_below(&m.root);
    Ok(())
}
fn take_out(m: &Arc<Mount>) {
    let gone: Vec<_> = {
        let mut l = MOUNTS.lock();
        let (mine, rest) = core::mem::take(&mut *l).into_iter().partition(|x| Arc::ptr_eq(x, m));
        *l = rest;
        mine
    };
    drop(gone);
}
/// A file system is no longer seen anywhere. What is remembered below holds what
/// is above it and the other way round, so it would stay in memory for ever.
/// Files still open keep working.
pub(super) fn forget_below(root: &Arc<Dentry>) {
    let mut all = Vec::from([root.clone()]);
    while let Some(d) = all.pop() {
        let below = core::mem::take(&mut *d.children.lock());
        all.extend(below.into_values());
        if all.len() % 256 == 0 {
            crate::smp::rest();
        }
    }
}

/// Where pipes and sockets are: nowhere.
static NOWHERE: Global<Option<Arc<Mount>>> = Global::new(None);
/// A name for something that is not in the tree: a pipe, a socket, an epoll.
pub fn label(inode: Arc<dyn Inode>, text: alloc::string::String) -> Spot {
    let none = || Mount::new(Dentry::new(Arc::new(Anon { ino: 0, mode: 0 }), None, Vec::new()), ANYWHERE, false, true);
    Spot { mnt: NOWHERE.get().get_or_insert_with(none).clone(), d: Dentry::new(inode, None, text.into_bytes()) }
}
