//! The files a cell sees: built up from nothing, piece by piece.
//!
//! Nothing outside changes by that. A place for a mount is made only in folders
//! that belong to the cell; in others the mount appears under its name without
//! one.
use super::*;
use crate::proc::cred;

pub struct View {
    cell: u16,
    all: Vec<Arc<Mount>>, // the root comes first
    own: Vec<Arc<Dentry>>, // file systems only this view has
    people: Option<u32>,   // the first of the cell's people, whose all this is
}
impl View {
    pub fn new(cell: u16) -> Res<View> {
        let mut v = View { cell, all: Vec::new(), own: Vec::new(), people: None };
        let root = v.memory(false)?;
        v.all.push(root);
        Ok(v)
    }
    /// From now on for a cell with people. Nothing else was said yet.
    pub fn people(&mut self, first: u32) -> Res<()> {
        self.people = Some(first);
        self.give(&*self.all[0].root.inode)
    }
    fn give(&self, i: &dyn Inode) -> Res<()> {
        let c = cred();
        let (uid, gid) = self.people.map_or((c.fsuid, c.fsgid), |first| (first, first));
        i.set_attr(Attr { uid: Some(uid), gid: Some(gid), ..Default::default() })
    }
    pub fn mounts(&self) -> Vec<Arc<Mount>> {
        self.all.clone()
    }
    pub fn root(&self) -> Spot {
        self.all[0].spot()
    }
    /// An empty folder in memory, which belongs to the caller.
    fn memory(&mut self, devices: bool) -> Res<Arc<Mount>> {
        let i: Arc<dyn Inode> = ram::Ram::new_fs(0o755);
        self.give(&*i)?;
        Ok(self.fresh(i, devices))
    }
    fn fresh(&mut self, i: Arc<dyn Inode>, devices: bool) -> Arc<Mount> {
        let d = Dentry::new(i, None, Vec::new());
        self.own.push(d.clone());
        Mount::new(d, self.cell, false, devices)
    }
    fn look(&self, path: &[u8]) -> Res<Found> {
        if path.first() != Some(&b'/') {
            return Err(EINVAL);
        }
        let root = self.root();
        follow(&Place { root: root.clone(), cwd: root.clone(), umask: 0 }, root, path, true)
    }
    /// The same, with the folders on the way made where they are missing.
    fn way(&self, path: &[u8]) -> Res<Found> {
        for i in (1..path.len()).filter(|i| path[*i] == b'/') {
            let f = self.look(&path[..i])?;
            if f.spot.is_none() {
                self.make(&f, New::Dir)?;
            }
        }
        self.look(path)
    }
    /// Does the folder belong to the cell, or to its people? Then what is missing
    /// in it can be made.
    fn is_own(&self, d: &Spot) -> bool {
        let s = d.inode.stat();
        self.own.iter().any(|o| o.inode.stat().dev == s.dev) || !d.mnt.ro.get() && self.people.is_some_and(|first| s.uid.wrapping_sub(first) < crate::proc::PEOPLE)
    }
    fn make(&self, f: &Found, what: New) -> Res<Spot> {
        if !self.is_own(&f.parent) {
            return Err(ENOENT);
        }
        let mode = if matches!(what, New::Link(_)) { 0o777 } else { 0o755 };
        let s = create(f, what, mode)?;
        self.give(&*s.inode)?;
        Ok(s)
    }
    fn put(&mut self, to: &[u8], m: &Arc<Mount>, below: Vec<Arc<Mount>>) -> Res<()> {
        if to.iter().all(|b| *b == b'/') && !to.is_empty() {
            let old = core::mem::replace(&mut self.all, vec![m.clone()]);
            old.iter().for_each(|o| o.take_apart());
        } else {
            let f = self.way(to)?;
            if f.dots {
                return Err(EINVAL);
            }
            match &f.spot {
                Some(s) if s.is_dir() != m.root.is_dir() => return Err(ENOTDIR),
                None if self.is_own(&f.parent) => drop(self.make(&f, if m.root.is_dir() { New::Dir } else { New::File })?),
                _ => {}
            }
            f.parent.mnt.attach(&f.parent.d, f.name, m);
            self.all.push(m.clone());
        }
        self.all.extend(below);
        Ok(())
    }
    /// Shows `from`, as the caller sees it, with everything mounted below.
    pub fn bind(&mut self, from: &[u8], to: &[u8], ro: bool) -> Res<()> {
        let p = crate::sched::current().place();
        let from = follow(&p, p.cwd.clone(), from, true)?.get()?;
        let mut below = Vec::new();
        let m = self.copy(&from, ro, &mut below);
        self.put(to, &m, below)
    }
    fn copy(&self, from: &Spot, ro: bool, below: &mut Vec<Arc<Mount>>) -> Arc<Mount> {
        let m = Mount::new(from.d.clone(), self.cell, ro || from.mnt.ro.get(), false);
        for (dir, name, c) in from.mnt.children() {
            if dir.is_within(&from.d) {
                let mut more = Vec::new();
                let c = self.copy(&c.spot(), ro, &mut more);
                m.attach(&dir, name, &c);
                below.push(c);
                below.extend(more);
            }
        }
        m
    }
    pub fn tmpfs(&mut self, to: &[u8]) -> Res<()> {
        let m = self.memory(false)?;
        if self.people.is_some() {
            m.root.inode.set_attr(Attr { mode: Some(0o1777), ..Default::default() })?;
        }
        self.put(to, &m, Vec::new())
    }
    pub fn proc(&mut self, to: &[u8]) -> Res<()> {
        let m = self.fresh(procfs::root(), false);
        self.put(to, &m, Vec::new())
    }
    /// A /dev with the few devices that are nobody's.
    pub fn dev(&mut self, to: &[u8]) -> Res<()> {
        let m = self.memory(true)?;
        crate::dev::fill(&m.root.inode, false)?;
        let pts = self.fresh(Arc::new(crate::tty::PtsFolder), true);
        m.attach(&m.root, b"pts".to_vec(), &pts);
        self.put(to, &m, vec![pts])
    }
    pub fn dir(&mut self, path: &[u8]) -> Res<()> {
        let f = self.way(path)?;
        match &f.spot {
            Some(s) if s.is_dir() => Ok(()),
            Some(_) => Err(ENOTDIR),
            None => self.make(&f, New::Dir).map(drop),
        }
    }
    pub fn symlink(&mut self, target: &[u8], path: &[u8]) -> Res<()> {
        let f = self.way(path)?;
        self.make(&f, New::Link(target)).map(drop)
    }
    pub fn remount_ro(&mut self, path: &[u8]) -> Res<()> {
        let s = self.look(path)?.get()?;
        if !s.is_root() {
            return Err(EINVAL);
        }
        s.mnt.ro.set(true);
        Ok(())
    }
}
/// A folder below that root, for a program to begin in.
pub fn folder(root: &Spot, path: &[u8]) -> Res<Spot> {
    if path.first() != Some(&b'/') {
        return Err(EINVAL);
    }
    let s = follow(&Place { root: root.clone(), cwd: root.clone(), umask: 0 }, root.clone(), path, true)?.get()?;
    if !s.is_dir() {
        return Err(ENOTDIR);
    }
    cred().check(&s.inode.stat(), 1)?;
    Ok(s)
}
impl Drop for View {
    fn drop(&mut self) {
        self.all.iter().for_each(|m| m.take_apart());
        self.own.iter().for_each(mount::forget_below);
    }
}
