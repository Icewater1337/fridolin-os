//! The file system in memory. Files from the program image use the image's
//! own pages, so loading a program copies nothing. The image itself never
//! changes: buckets see the same pages. Who writes to one gets a copy.
use super::*;
use crate::mm::PAGE;
use crate::time;
use crate::wait::Turn;

#[derive(Clone, Copy)]
struct Meta {
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u32,
    atime: i64,
    mtime: i64,
    ctime: i64,
    btime: i64,
}
pub struct Data {
    len: u64,
    base: (u64, u64), // pages in a row of the image: the first, how many
    pages: BTreeMap<u64, Frame>, // all others, and those that took the place of one
    named: bool, // else it is a program's memory, only by another way
}
enum Kind {
    Dir(Mutex<BTreeMap<Name, Arc<dyn Inode>>>),
    File(Mutex<Data>),
    Link(Vec<u8>),
    Node(u64, Mutex<Option<Arc<dyn Ops>>>),
}
pub struct Ram {
    dev: u64,
    ino: u64,
    meta: Mutex<Meta>,
    kind: Kind,
    append: Turn, // copying from a program may take a while
}
static NEXT_DEV: Global<u64> = Global::new(20);

/// A number for a further file system.
pub fn new_dev() -> u64 {
    *NEXT_DEV.get() += 1;
    *NEXT_DEV.get()
}
/// What is at a place in a file.
enum Seen {
    Here(Frame),
    Nothing,
    /// This page of the image, which is still on the disk.
    Away(u64),
}
impl Data {
    /// The page of the image that still counts here.
    fn original(&self, idx: u64) -> Option<u64> {
        (idx < self.base.1 && !self.pages.contains_key(&idx)).then(|| self.base.0 + idx)
    }
    fn look(&self, idx: u64) -> Seen {
        if let Some(f) = self.pages.get(&idx) {
            return Seen::Here(f.clone());
        }
        match self.original(idx) {
            None => Seen::Nothing,
            Some(n) => image::page(n).map_or(Seen::Away(n), Seen::Here),
        }
    }
    /// A page to look at, or a new one.
    fn make(&mut self, idx: u64) -> Res<Frame> {
        match self.look(idx) {
            Seen::Here(f) => return Ok(f),
            Seen::Away(_) => return Err(EAGAIN),
            Seen::Nothing => {}
        }
        if self.named && crate::cell::here() != 0 && crate::mm::frame::for_files().1 == 0 {
            return Err(ENOSPC);
        }
        let f = Frame::zeroed().ok_or(ENOMEM)?;
        self.pages.insert(idx, f.clone());
        Ok(f)
    }
    fn cut(&mut self, len: u64) {
        let keep = len.div_ceil(PAGE as u64);
        self.base.1 = self.base.1.min(keep);
        for (n, _page) in self.pages.split_off(&keep) {
            if n % 1024 == 0 {
                crate::smp::rest();
            }
        }
    }
}
impl Drop for Data {
    fn drop(&mut self) {
        self.cut(0);
    }
}
impl Drop for Ram {
    /// A whole tree goes: in a loop, as it may be deeper than the stack.
    fn drop(&mut self) {
        let Kind::Dir(e) = &self.kind else { return };
        let mut all: Vec<Arc<dyn Inode>> = core::mem::take(&mut *e.lock()).into_values().collect();
        while let Some(i) = all.pop() {
            if all.len() % 64 == 0 {
                crate::smp::rest();
            }
            if let Some(Ram { kind: Kind::Dir(e), .. }) = i.ram().filter(|_| Arc::strong_count(&i) == 1) {
                all.extend(core::mem::take(&mut *e.lock()).into_values());
            }
        }
    }
}
impl Ram {
    fn make(dev: u64, kind: Kind, mode: u32, uid: u32, gid: u32) -> Arc<Ram> {
        let now = time::real();
        let nlink = if matches!(kind, Kind::Dir(_)) { 2 } else { 1 };
        Arc::new(Ram { dev, ino: new_ino(), meta: Mutex::new(Meta { mode, uid, gid, nlink, atime: now, mtime: now, ctime: now, btime: now }), kind, append: Turn::new() })
    }
    pub fn new_fs(mode: u32) -> Arc<Ram> {
        Ram::make(new_dev(), Kind::Dir(Mutex::new(BTreeMap::new())), S_IFDIR | mode, 0, 0)
    }
    /// A file without a name: shared memory and memfd.
    pub fn nameless(len: u64) -> Arc<Ram> {
        Self::nameless_on(1, len)
    }
    pub fn nameless_on(dev: u64, len: u64) -> Arc<Ram> {
        let f = Ram::make(dev, Kind::File(Mutex::new(Data { len, base: (0, 0), pages: BTreeMap::new(), named: false })), S_IFREG | 0o600, 0, 0);
        f.meta.lock().nlink = 0;
        f
    }
    /// For the image: a file whose pages are in there.
    pub fn add_image_file(&self, name: &[u8], mode: u32, ids: (u32, u32), mtime: i64, first: u64, len: u64) -> Arc<Ram> {
        let d = Data { len, base: (first, len.div_ceil(PAGE as u64)), pages: BTreeMap::new(), named: true };
        let f = Ram::make(self.dev, Kind::File(Mutex::new(d)), S_IFREG | mode, ids.0, ids.1);
        {
            let mut m = f.meta.lock();
            (m.mtime, m.ctime, m.atime) = (mtime, mtime, mtime);
        }
        if let Kind::Dir(e) = &self.kind {
            e.lock().insert(name.to_vec(), f.clone());
        }
        f
    }
    /// A file whose contents are those of the image, unchanged: its first page there, and
    /// how long it is.
    pub fn borrowed(&self) -> Option<(u64, u64)> {
        let d = self.data().ok()?.lock();
        (d.pages.is_empty() && d.base.1 > 0 && d.base.1 == d.len.div_ceil(PAGE as u64)).then(|| (d.base.0, d.len))
    }
    pub fn dir_size(&self) -> usize {
        match &self.kind {
            Kind::Dir(e) => e.lock().len(),
            _ => 0,
        }
    }
    fn entries(&self) -> Res<&Mutex<BTreeMap<Name, Arc<dyn Inode>>>> {
        match &self.kind {
            Kind::Dir(e) => Ok(e),
            _ => Err(ENOTDIR),
        }
    }
    fn data(&self) -> Res<&Mutex<Data>> {
        match &self.kind {
            Kind::File(d) => Ok(d),
            Kind::Dir(_) => Err(EISDIR),
            _ => Err(EINVAL),
        }
    }
    /// A page to write to. One of the image is copied before, and whoever sees
    /// the old one sees the copy from then on.
    fn own(&self, idx: u64) -> Res<Frame> {
        let data = self.data()?;
        loop {
            let Some(n) = data.lock().original(idx) else { return data.lock().make(idx) };
            let Some(old) = image::page(n) else {
                image::bring(n)?;
                continue;
            };
            let f = Frame::copy_of(old.pa()).ok_or(ENOMEM)?;
            data.lock().pages.insert(idx, f.clone());
            crate::mm::space::let_go(self, &[(idx, old.pa())]);
            return Ok(f);
        }
    }
    /// Zeros in a page, if it is there.
    fn clear(&self, idx: u64, from: usize, to: usize) -> Res<()> {
        if !matches!(self.data()?.lock().look(idx), Seen::Nothing) {
            unsafe { core::ptr::write_bytes(self.own(idx)?.ptr().add(from), 0, to - from) };
        }
        Ok(())
    }
    fn changed(&self) {
        let now = time::real();
        let mut m = self.meta.lock();
        m.mtime = now;
        m.ctime = now;
    }
    fn links(&self, d: i32) {
        let mut m = self.meta.lock();
        m.nlink = m.nlink.saturating_add_signed(d);
        m.ctime = time::real();
    }
}
impl Inode for Ram {
    fn stat(&self) -> Stat {
        let m = *self.meta.lock();
        let (size, blocks, rdev) = match &self.kind {
            Kind::File(d) => {
                let d = d.lock();
                let more = if d.base.1 == 0 { d.pages.len() } else { d.pages.range(d.base.1..).count() };
                (d.len, (d.base.1 + more as u64) * 8, 0)
            }
            Kind::Dir(e) => (e.lock().len() as u64 * 20 + 40, 0, 0),
            Kind::Link(t) => (t.len() as u64, 0, 0),
            Kind::Node(r, _) => (0, 0, *r),
        };
        Stat {
            dev: self.dev,
            ino: self.ino,
            mode: m.mode,
            nlink: m.nlink,
            uid: m.uid,
            gid: m.gid,
            rdev,
            size,
            blocks,
            atime: m.atime,
            mtime: m.mtime,
            ctime: m.ctime,
            btime: m.btime,
        }
    }
    fn lookup(&self, name: &[u8]) -> Res<Arc<dyn Inode>> {
        self.entries()?.lock().get(name).cloned().ok_or(ENOENT)
    }
    fn create(&self, name: &[u8], what: New, mode: u32, uid: u32, gid: u32) -> Res<Arc<dyn Inode>> {
        let e = self.entries()?;
        if e.lock().contains_key(name) {
            return Err(EEXIST);
        }
        let dir = matches!(what, New::Dir);
        let (kind, mode) = match what {
            New::Dir => (Kind::Dir(Mutex::new(BTreeMap::new())), S_IFDIR | mode),
            New::File => (Kind::File(Mutex::new(Data { len: 0, base: (0, 0), pages: BTreeMap::new(), named: true })), S_IFREG | mode),
            New::Link(t) => (Kind::Link(t.to_vec()), S_IFLNK | 0o777),
            New::Node(t, r) => (Kind::Node(r, Mutex::new(None)), t | mode),
        };
        let n = Ram::make(self.dev, kind, mode, uid, gid);
        e.lock().insert(name.to_vec(), n.clone());
        self.changed();
        if dir {
            self.links(1);
        }
        Ok(n)
    }
    fn link(&self, name: &[u8], to: &Arc<dyn Inode>) -> Res<()> {
        let r = to.ram().ok_or(EXDEV)?;
        let e = self.entries()?;
        if e.lock().contains_key(name) {
            return Err(EEXIST);
        }
        e.lock().insert(name.to_vec(), to.clone());
        r.links(1);
        self.changed();
        Ok(())
    }
    fn unlink(&self, name: &[u8], dir: bool) -> Res<()> {
        let e = self.entries()?;
        let n = e.lock().get(name).cloned().ok_or(ENOENT)?;
        let r = n.ram().ok_or(EPERM)?;
        if dir && r.dir_size() > 0 {
            return Err(ENOTEMPTY);
        }
        e.lock().remove(name);
        r.links(if dir { -2 } else { -1 });
        self.changed();
        if dir {
            self.links(-1);
        }
        Ok(())
    }
    fn rename(&self, old: &[u8], to: &Arc<dyn Inode>, new: &[u8], how: Rename) -> Res<()> {
        let to = to.ram().ok_or(EXDEV)?;
        let a = self.lookup(old)?;
        let b = to.lookup(new).ok();
        let (ad, bd) = (is_dir(&a), b.as_ref().is_some_and(is_dir));
        if how == Rename::Exchange {
            let b = b.ok_or(ENOENT)?;
            self.entries()?.lock().insert(old.to_vec(), b);
            to.entries()?.lock().insert(new.to_vec(), a);
            if !core::ptr::eq(self, to) && ad != bd {
                self.links(bd as i32 - ad as i32);
                to.links(ad as i32 - bd as i32);
            }
        } else {
            if let Some(b) = &b {
                let r = b.ram().ok_or(EPERM)?;
                if bd && r.dir_size() > 0 {
                    return Err(ENOTEMPTY);
                }
                r.links(if bd { -2 } else { -1 });
                if bd {
                    to.links(-1);
                }
            }
            self.entries()?.lock().remove(old);
            if ad {
                self.links(-1);
                to.links(1);
            }
            if let Some(r) = a.ram() {
                r.links(0);
            }
            to.entries()?.lock().insert(new.to_vec(), a);
        }
        self.changed();
        to.changed();
        Ok(())
    }
    fn list(&self) -> Res<Vec<Entry>> {
        Ok(self
            .entries()?
            .lock()
            .iter()
            .map(|(n, i)| {
                let s = i.stat();
                Entry { name: n.clone(), ino: s.ino, mode: s.mode }
            })
            .collect())
    }
    fn readlink(&self) -> Res<Vec<u8>> {
        match &self.kind {
            Kind::Link(t) => Ok(t.clone()),
            _ => Err(EINVAL),
        }
    }
    fn read_at(&self, off: u64, buf: &mut Buf) -> Res {
        let data = self.data()?;
        let mut at = off;
        while buf.left() > 0 {
            // Take the page, then copy with the lock released: the copy may
            // fault and need this very file.
            let (page, n) = {
                let d = data.lock();
                if at >= d.len {
                    break;
                }
                let skip = (at % PAGE as u64) as usize;
                let n = (PAGE - skip).min(buf.left()).min((d.len - at) as usize);
                (d.look(at / PAGE as u64), n)
            };
            let skip = (at % PAGE as u64) as usize;
            let k = match &page {
                Seen::Here(f) => buf.put(unsafe { core::slice::from_raw_parts(f.ptr().add(skip), n) }),
                Seen::Nothing => buf.put_zeros(n),
                Seen::Away(n) => match image::bring(*n) {
                    Ok(()) => continue,
                    Err(e) => Err(e),
                },
            };
            match k {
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
        let data = self.data()?;
        let _turn = (off == file::END).then(|| self.append.take());
        let off = if off == file::END { data.lock().len } else { off };
        if off.checked_add(buf.left() as u64).is_none_or(|e| e > i64::MAX as u64) {
            return Err(EFBIG);
        }
        let mut at = off;
        let mut err = None;
        while buf.left() > 0 {
            let skip = (at % PAGE as u64) as usize;
            let n = (PAGE - skip).min(buf.left());
            let page = match self.own(at / PAGE as u64) {
                Ok(p) => p,
                Err(_) => {
                    err = Some(ENOSPC);
                    break;
                }
            };
            match buf.take(unsafe { core::slice::from_raw_parts_mut(page.ptr().add(skip), n) }) {
                Ok(k) => {
                    at += k as u64;
                    let mut d = data.lock();
                    d.len = d.len.max(at);
                    if k < n {
                        break;
                    }
                }
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        if at > off {
            self.changed();
            return Ok((at - off) as usize);
        }
        err.map_or(Ok(0), Err)
    }
    fn truncate(&self, len: u64) -> Res<()> {
        let data = self.data()?;
        if len > i64::MAX as u64 {
            return Err(EINVAL);
        }
        let old = data.lock().len;
        if len < old {
            let tail = (len % PAGE as u64) as usize;
            if tail != 0 {
                self.clear(len / PAGE as u64, tail, PAGE)?;
            }
            data.lock().cut(len);
        }
        data.lock().len = len;
        self.changed();
        Ok(())
    }
    fn punch(&self, off: u64, len: u64) -> Res<()> {
        const P: u64 = PAGE as u64;
        let d = self.data()?.lock();
        let end = off.saturating_add(len).min(d.len);
        if off >= end {
            return Ok(());
        }
        // Only pages that are there: a file may be far longer than its contents.
        let mut all: Vec<u64> = (off / P..end.div_ceil(P).min(d.base.1)).collect();
        all.extend(d.pages.range(off / P..end.div_ceil(P)).map(|(n, _)| *n).filter(|n| *n >= d.base.1));
        drop(d);
        for n in all {
            let (a, b) = (off.max(n * P), end.min((n + 1) * P));
            self.clear(n, (a - n * P) as usize, (b - n * P) as usize)?;
        }
        Ok(())
    }
    fn page(&self, idx: u64, _write: bool) -> Res<Frame> {
        let mut d = self.data()?.lock();
        if idx >= d.len.div_ceil(PAGE as u64) {
            return Err(EINVAL);
        }
        d.make(idx)
    }
    fn bring(&self, idx: u64, _write: bool) -> Res<()> {
        let away = self.data()?.lock().original(idx);
        away.map_or(Ok(()), image::bring)
    }
    /// Written to in a way nobody sees: all pages of the image get copies now.
    fn written_soon(&self) -> Res<()> {
        let Kind::File(d) = &self.kind else { return Ok(()) };
        let count = d.lock().base.1;
        for idx in 0..count {
            crate::smp::rest();
            if d.lock().original(idx).is_some() {
                self.own(idx)?;
            }
        }
        Ok(())
    }
    fn cached_page(&self, idx: u64) -> Option<Frame> {
        let d = self.data().ok()?.lock();
        if idx >= d.len.div_ceil(PAGE as u64) {
            return None;
        }
        match d.look(idx) {
            Seen::Here(f) => Some(f),
            _ => None,
        }
    }
    fn set_attr(&self, a: Attr) -> Res<()> {
        let mut m = self.meta.lock();
        if let Some(x) = a.mode {
            m.mode = m.mode & S_IFMT | x & 0o7777;
        }
        if let Some(u) = a.uid {
            m.uid = u;
        }
        if let Some(g) = a.gid {
            m.gid = g;
        }
        if let Some(t) = a.atime {
            m.atime = t;
        }
        if let Some(t) = a.mtime {
            m.mtime = t;
        }
        m.ctime = time::real();
        Ok(())
    }
    fn open(&self, flags: u32) -> Res<Option<Arc<dyn Ops>>> {
        let Kind::Node(rdev, fifo) = &self.kind else { return Ok(None) };
        let mode = self.meta.lock().mode & S_IFMT;
        match mode {
            S_IFCHR | S_IFBLK => crate::dev::open(*rdev, flags).map(Some),
            S_IFIFO => {
                let mut g = fifo.lock();
                let p = g.get_or_insert_with(|| pipe::Pipe::new_fifo()).clone();
                drop(g);
                pipe::open_fifo(p, flags).map(Some)
            }
            _ => Err(ENXIO),
        }
    }
    fn ram(&self) -> Option<&Ram> {
        Some(self)
    }
}
