//! Open files and the table of file numbers.
use super::*;
use crate::signal;
use crate::wait::{Turn, WaitQueue};
use alloc::sync::Weak;

pub const O_ACCMODE: u32 = 3;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_CREAT: u32 = 0o100;
pub const O_EXCL: u32 = 0o200;
pub const O_NOCTTY: u32 = 0o400;
pub const O_TRUNC: u32 = 0o1000;
pub const O_APPEND: u32 = 0o2000;
pub const O_NONBLOCK: u32 = 0o4000;
pub const O_CLOEXEC: u32 = 0o2000000;
pub const O_PATH: u32 = 0o10000000;
pub const O_TMPFILE: u32 = 0o20000000;
pub const O_DSYNC: u32 = 0o10000; // O_SYNC has it, too
/// The place behind the last byte of a file, wherever that is.
pub const END: u64 = u64::MAX;

pub const POLLIN: u32 = 1;
pub const POLLPRI: u32 = 2;
pub const POLLOUT: u32 = 4;
pub const POLLERR: u32 = 8;
pub const POLLHUP: u32 = 0x10;
pub const POLLNVAL: u32 = 0x20;
pub const POLLRDNORM: u32 = 0x40;
pub const POLLWRNORM: u32 = 0x100;
pub const POLLRDHUP: u32 = 0x2000;

/// How an open file behaves. The offset only matters for files with a position.
pub trait Ops: Send + Sync {
    fn read(&self, _f: &File, _buf: &mut Buf, _off: u64) -> Res {
        Err(EINVAL)
    }
    fn write(&self, _f: &File, _buf: &mut Buf, _off: u64) -> Res {
        Err(EINVAL)
    }
    fn seekable(&self) -> bool {
        false
    }
    /// The end, for what is no file but has one: a disk.
    fn size(&self) -> Option<u64> {
        None
    }
    /// Returns once everything written so far is safe.
    fn sync(&self, _f: &File) -> Res<()> {
        Ok(())
    }
    fn poll(&self, _f: &File) -> u32 {
        POLLIN | POLLOUT | POLLRDNORM | POLLWRNORM
    }
    /// The queues that are woken when `poll` may have changed.
    fn queues(&self, _f: &File, _add: &mut dyn FnMut(&WaitQueue)) {}
    fn ioctl(&self, _f: &File, _cmd: u32, _arg: usize) -> Res {
        Err(ENOTTY)
    }
    /// The last reference is gone.
    fn close(&self, _f: &File) {}
    /// What a memory map of this file shows: a file, or fresh memory (None).
    fn map(&self, _f: &File) -> Res<Option<Spot>> {
        Err(ENODEV)
    }
    fn any(&self) -> &dyn core::any::Any;
    fn socket(&self) -> Option<&dyn crate::net::Socket> {
        None
    }
    fn pollable(&self) -> bool {
        true
    }
}

pub struct File {
    pub ops: Arc<dyn Ops>,
    pub flags: Var<u32>,
    pub pos: Var<u64>,
    pub turn: Turn, // of threads that use the position
    pub spot: Spot,
    pub listing: Mutex<Option<Vec<Entry>>>,
    pub id: u64,
    pub owner: Var<i32>,
    pub watchers: Mutex<Vec<Weak<epoll::Epoll>>>,
}
static NEXT_ID: Global<u64> = Global::new(0);

impl File {
    pub fn new(ops: Arc<dyn Ops>, spot: Spot, flags: u32) -> Arc<File> {
        *NEXT_ID.get() += 1;
        Arc::new(File {
            ops,
            flags: Var::new(flags & !(O_CREAT | O_EXCL | O_NOCTTY | O_TRUNC | O_CLOEXEC)),
            pos: Var::new(0),
            turn: Turn::new(),
            spot,
            listing: Mutex::new(None),
            id: *NEXT_ID.get(),
            owner: Var::new(0),
            watchers: Mutex::new(Vec::new()),
        })
    }
    /// Opens what a name stands for.
    pub fn open(d: &Spot, flags: u32) -> Res<Arc<File>> {
        if flags & O_PATH != 0 {
            return Ok(File::new(Arc::new(PathOnly), d.clone(), flags));
        }
        if matches!(d.inode.stat().mode & S_IFMT, S_IFCHR | S_IFBLK) && !d.mnt.devices {
            return Err(EACCES);
        }
        let ops = match d.inode.open(flags)? {
            Some(o) => o,
            None => Arc::new(Regular { dir: d.is_dir() }),
        };
        let f = File::new(ops, d.clone(), flags);
        notify::file_event(&f, notify::OPEN);
        Ok(f)
    }
    pub fn nonblock(&self) -> bool {
        self.flags.get() & O_NONBLOCK != 0
    }
    pub fn can_read(&self) -> Res<()> {
        let f = self.flags.get();
        if f & O_ACCMODE == O_WRONLY || f & O_PATH != 0 {
            Err(EBADF)
        } else {
            Ok(())
        }
    }
    pub fn can_write(&self) -> Res<()> {
        let f = self.flags.get();
        if f & O_ACCMODE == 0 || f & O_PATH != 0 {
            Err(EBADF)
        } else {
            Ok(())
        }
    }
    pub fn read(&self, buf: &mut Buf, at: Option<u64>) -> Res {
        self.can_read()?;
        let _turn = (at.is_none() && self.ops.seekable()).then(|| self.turn.take());
        let off = at.unwrap_or(self.pos.get());
        if at.is_some() && !self.ops.seekable() {
            return Err(ESPIPE);
        }
        let n = self.ops.read(self, buf, off)?;
        if self.ops.seekable() {
            if at.is_none() {
                self.pos.set(off + n as u64);
            }
            if n > 0 {
                notify::file_event(self, notify::ACCESS);
            }
        }
        Ok(n)
    }
    pub fn write(&self, buf: &mut Buf, at: Option<u64>) -> Res {
        self.can_write()?;
        let seekable = self.ops.seekable();
        if at.is_some() && !seekable {
            return Err(ESPIPE);
        }
        let _turn = (at.is_none() && seekable).then(|| self.turn.take());
        let mut off = at.unwrap_or(self.pos.get());
        if seekable && self.flags.get() & O_APPEND != 0 && self.ops.size().is_none() {
            off = END;
        }
        let n = self.ops.write(self, buf, off)?;
        if seekable {
            if at.is_none() {
                self.pos.set(if off == END { self.spot.inode.stat().size } else { off + n as u64 });
            }
            if n > 0 {
                if self.flags.get() & O_DSYNC != 0 {
                    self.ops.sync(self)?;
                }
                notify::file_event(self, notify::MODIFY);
            }
        }
        Ok(n)
    }
    pub fn poll(&self) -> u32 {
        self.ops.poll(self)
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let w = core::mem::take(&mut *self.watchers.lock());
        for e in w {
            if let Some(e) = e.upgrade() {
                e.forget(self);
            }
        }
        self.ops.close(self);
        if self.flags.get() & O_PATH == 0 {
            locks::drop_file(self);
            notify::file_event(self, if self.flags.get() & O_ACCMODE != 0 { notify::CLOSE_WRITE } else { notify::CLOSE_NOWRITE });
        }
    }
}

struct PathOnly;
impl Ops for PathOnly {
    fn read(&self, _: &File, _: &mut Buf, _: u64) -> Res {
        Err(EBADF)
    }
    fn write(&self, _: &File, _: &mut Buf, _: u64) -> Res {
        Err(EBADF)
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
/// The program's own limit for the size of files is reached.
fn too_large() -> Errno {
    let t = crate::sched::current_arc();
    signal::to_thread(&t, signal::Info::kill(signal::SIGXFSZ, t.proc.pid, 0));
    EFBIG
}
pub fn may_grow(inode: &Arc<dyn super::Inode>, len: u64) -> Res<()> {
    if len > crate::proc::limit(crate::proc::RLIMIT_FSIZE) && len > inode.stat().size {
        return Err(too_large());
    }
    Ok(())
}
/// Ordinary files and folders: everything goes to the inode.
pub struct Regular {
    dir: bool,
}
impl Ops for Regular {
    fn read(&self, f: &File, buf: &mut Buf, off: u64) -> Res {
        if self.dir {
            return Err(EISDIR);
        }
        f.spot.inode.read_at(off, buf)
    }
    fn write(&self, f: &File, buf: &mut Buf, off: u64) -> Res {
        let limit = crate::proc::limit(crate::proc::RLIMIT_FSIZE);
        if limit != u64::MAX && buf.left() > 0 {
            let from = if off == END { f.spot.inode.stat().size } else { off };
            if from >= limit {
                return Err(too_large());
            }
            buf.shorten((limit - from).min(usize::MAX as u64) as usize);
        }
        f.spot.inode.write_at(off, buf)
    }
    fn seekable(&self) -> bool {
        true
    }
    fn sync(&self, f: &File) -> Res<()> {
        f.spot.inode.sync()
    }
    fn map(&self, f: &File) -> Res<Option<Spot>> {
        if self.dir {
            return Err(ENODEV);
        }
        Ok(Some(f.spot.clone()))
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
    fn pollable(&self) -> bool {
        false
    }
    fn ioctl(&self, f: &File, cmd: u32, arg: usize) -> Res {
        match cmd {
            0x541b if !self.dir => {
                let left = f.spot.inode.stat().size.saturating_sub(f.pos.get());
                crate::mm::user::put(arg, left.min(i32::MAX as u64) as i32)?;
                Ok(0)
            }
            0xc020660b => Err(EOPNOTSUPP), // FIEMAP
            _ => Err(ENOTTY),
        }
    }
}

#[derive(Clone)]
pub struct FdTable {
    slots: Vec<Option<(Arc<File>, bool)>>,
    low: usize,
}
impl Drop for FdTable {
    fn drop(&mut self) {
        for (n, s) in core::mem::take(&mut self.slots).into_iter().enumerate() {
            if n % 64 == 0 {
                crate::smp::rest();
            }
            if let Some((f, _)) = s {
                crate::net::flight::closed(&f);
            }
        }
    }
}
impl FdTable {
    pub fn new() -> FdTable {
        FdTable { slots: Vec::new(), low: 0 }
    }
    pub fn get(&self, fd: i32) -> Res<&Arc<File>> {
        let (i, n) = (fd as usize, self.slots.len());
        if i >= n {
            return Err(EBADF);
        }
        self.slots[crate::arch::below(i, n)].as_ref().map(|s| &s.0).ok_or(EBADF)
    }
    /// Puts the file at the lowest free number from `min` on.
    pub fn add(&mut self, f: Arc<File>, min: usize, cloexec: bool) -> Res<i32> {
        let limit = crate::proc::limit(crate::proc::RLIMIT_NOFILE).min(1 << 20) as usize;
        if min >= limit {
            return Err(EINVAL);
        }
        let mut i = min.max(self.low);
        while i < self.slots.len() && self.slots[i].is_some() {
            i += 1;
        }
        if i >= limit {
            return Err(EMFILE);
        }
        self.put(i, f, cloexec)?;
        if min <= self.low {
            self.low = i + 1;
        }
        Ok(i as i32)
    }
    fn put(&mut self, i: usize, f: Arc<File>, cloexec: bool) -> Res<Option<Arc<File>>> {
        if i >= self.slots.len() {
            // A program chooses the number, so this may be a lot.
            self.slots.try_reserve(i + 1 - self.slots.len()).map_err(|_| ENOMEM)?;
            self.slots.resize_with(i + 1, || None);
        }
        Ok(self.slots[i].replace((f, cloexec)).map(|s| s.0))
    }
    /// Returns the file that was there; drop it after releasing the table.
    pub fn set(&mut self, fd: i32, f: Arc<File>, cloexec: bool) -> Res<Option<Arc<File>>> {
        if fd < 0 || fd as u64 >= crate::proc::limit(crate::proc::RLIMIT_NOFILE).min(1 << 20) {
            return Err(EBADF);
        }
        self.put(fd as usize, f, cloexec)
    }
    pub fn take(&mut self, fd: i32) -> Res<Arc<File>> {
        let s = self.slots.get_mut(fd as usize).ok_or(EBADF)?.take().ok_or(EBADF)?;
        self.low = self.low.min(fd as usize);
        Ok(s.0)
    }
    pub fn cloexec(&mut self, fd: i32) -> Res<&mut bool> {
        self.slots.get_mut(fd as usize).and_then(|s| s.as_mut()).map(|s| &mut s.1).ok_or(EBADF)
    }
    pub fn numbers(&self) -> Vec<i32> {
        (0..self.slots.len()).filter(|i| self.slots[*i].is_some()).map(|i| i as i32).collect()
    }
    /// Removes the files that end with an exec.
    pub fn exec(&mut self) -> Vec<Arc<File>> {
        let mut out = Vec::new();
        for i in 0..self.slots.len() {
            if self.slots[i].as_ref().is_some_and(|s| s.1) {
                out.push(self.slots[i].take().unwrap().0);
                self.low = self.low.min(i);
            }
        }
        out
    }
}
