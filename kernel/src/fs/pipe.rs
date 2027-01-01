//! Pipes, named and unnamed, and the ring buffer they share with sockets
//! and terminals.
use super::file::*;
use super::*;
use crate::signal::{self, Info, SIGPIPE};
use crate::sync::Var;
use crate::wait::{self, WaitQueue};

/// Bytes waiting to be read. Grows up to what it is asked to hold.
pub struct Ring {
    buf: Vec<u8>,
    head: usize,
    len: usize,
}
impl Ring {
    pub const fn new() -> Ring {
        Ring { buf: Vec::new(), head: 0, len: 0 }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    fn grow(&mut self, need: usize) {
        if need <= self.buf.len() {
            return;
        }
        let mut n = vec![0u8; need.next_power_of_two().max(4096)];
        let first = self.len.min(self.buf.len() - self.head);
        n[..first].copy_from_slice(&self.buf[self.head..self.head + first]);
        n[first..self.len].copy_from_slice(&self.buf[..self.len - first]);
        self.buf = n;
        self.head = 0;
    }
    /// Takes from `b` until the ring holds `cap` bytes.
    pub fn fill(&mut self, b: &mut Buf, cap: usize) -> Res {
        let want = b.left().min(cap.saturating_sub(self.len));
        self.grow(self.len + want);
        let mut done = 0;
        while done < want {
            let at = (self.head + self.len) % self.buf.len();
            let n = (want - done).min(self.buf.len() - at);
            match b.take(&mut self.buf[at..at + n]) {
                Ok(k) => {
                    self.len += k;
                    done += k;
                    if k < n {
                        break;
                    }
                }
                Err(e) => return if done > 0 { Ok(done) } else { Err(e) },
            }
        }
        Ok(done)
    }
    /// Puts back in front what was taken.
    fn unread(&mut self, b: &[u8]) {
        self.grow(self.len + b.len());
        let (size, n) = (self.buf.len(), b.len());
        if n > 0 {
            self.head = (self.head + size - n) % size;
            let first = n.min(size - self.head);
            self.buf[self.head..self.head + first].copy_from_slice(&b[..first]);
            self.buf[..n - first].copy_from_slice(&b[first..]);
            self.len += n;
        }
    }
    pub fn push(&mut self, b: &[u8]) {
        let _ = self.fill(&mut Buf::kernel(b.as_ptr() as *mut u8, b.len()), usize::MAX);
    }
    /// Copies to `b`; with `keep` the bytes stay.
    pub fn drain(&mut self, b: &mut Buf, keep: bool) -> Res {
        self.drain_some(b, usize::MAX, keep)
    }
    /// No more than `most` bytes.
    pub fn drain_some(&mut self, b: &mut Buf, most: usize, keep: bool) -> Res {
        let want = b.left().min(self.len).min(most);
        let mut done = 0;
        while done < want {
            let at = (self.head + done) % self.buf.len();
            let n = (want - done).min(self.buf.len() - at);
            match b.put(&self.buf[at..at + n]) {
                Ok(k) => {
                    done += k;
                    if k < n {
                        break;
                    }
                }
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            }
        }
        if !keep {
            self.skip(done);
        }
        Ok(done)
    }
    pub fn skip(&mut self, n: usize) {
        self.len -= n;
        if self.len == 0 {
            self.head = 0;
            if self.buf.len() > 65536 {
                self.buf = Vec::new();
            }
        } else {
            self.head = (self.head + n) % self.buf.len();
        }
    }
    pub fn clear(&mut self) {
        self.skip(self.len);
    }
}

const ATOMIC: usize = 4096;
struct State {
    ring: Ring,
    cap: usize,
    readers: u32,
    writers: u32,
    opened: (u64, u64), // how often each side was opened, for FIFOs
}
pub struct Pipe {
    s: Mutex<State>,
    can_read: WaitQueue,
    can_write: WaitQueue,
    ino: u64,
    time: i64,
    who: Var<(u32, u32)>,
}
pub struct End {
    pipe: Arc<Pipe>,
    read: bool,
    write: bool,
}
impl Pipe {
    fn new() -> Arc<Pipe> {
        let c = crate::proc::cred();
        Arc::new(Pipe {
            s: Mutex::new(State { ring: Ring::new(), cap: 65536, readers: 0, writers: 0, opened: (0, 0) }),
            can_read: WaitQueue::new(),
            can_write: WaitQueue::new(),
            ino: new_ino(),
            time: crate::time::real(),
            who: Var::new((c.fsuid, c.fsgid)),
        })
    }
    fn end(self: &Arc<Self>, read: bool, write: bool) -> Arc<End> {
        {
            let mut s = self.s.lock();
            s.readers += read as u32;
            s.writers += write as u32;
            s.opened.0 += read as u64;
            s.opened.1 += write as u64;
        }
        self.can_read.wake();
        self.can_write.wake();
        Arc::new(End { pipe: self.clone(), read, write })
    }
    pub fn new_fifo() -> Arc<dyn Ops> {
        Arc::new(End { pipe: Pipe::new(), read: false, write: false })
    }
}
/// Both ends: (reading, writing).
pub fn pair(flags: u32) -> (Arc<File>, Arc<File>) {
    let p = Pipe::new();
    let d = label(Arc::new(PipeInode(p.clone())), format!("pipe:[{}]", p.ino));
    (File::new(p.end(true, false), d.clone(), flags), File::new(p.end(false, true), d, flags | O_WRONLY))
}
pub fn open_fifo(like: Arc<dyn Ops>, flags: u32) -> Res<Arc<dyn Ops>> {
    let p = like.any().downcast_ref::<End>().ok_or(ENXIO)?.pipe.clone();
    let mode = flags & O_ACCMODE;
    let (r, w) = (mode != O_WRONLY, mode != 0);
    if w && !r && flags & O_NONBLOCK != 0 && p.s.lock().readers == 0 {
        return Err(ENXIO);
    }
    let before = p.s.lock().opened;
    let e = p.end(r, w);
    if flags & O_NONBLOCK == 0 && r != w {
        let other = |s: &State| if r { s.writers > 0 || s.opened.1 > before.1 } else { s.readers > 0 || s.opened.0 > before.0 };
        let q = if r { &p.can_read } else { &p.can_write };
        if let Err(x) = wait::on(q, || other(&p.s.lock()).then_some(())) {
            e.leave();
            return Err(x);
        }
    }
    Ok(e)
}
struct PipeInode(Arc<Pipe>);
impl Inode for PipeInode {
    fn stat(&self) -> Stat {
        let (t, (uid, gid)) = (self.0.time, self.0.who.get());
        Stat { dev: 13, ino: self.0.ino, mode: S_IFIFO | 0o600, nlink: 1, uid, gid, atime: t, mtime: t, ctime: t, ..Default::default() }
    }
    fn set_attr(&self, a: Attr) -> Res<()> {
        let (uid, gid) = self.0.who.get();
        self.0.who.set((a.uid.unwrap_or(uid), a.gid.unwrap_or(gid)));
        Ok(())
    }
    fn open(&self, flags: u32) -> Res<Option<Arc<dyn Ops>>> {
        let m = flags & O_ACCMODE;
        Ok(Some(self.0.end(m != O_WRONLY, m != 0)))
    }
}
impl End {
    fn leave(&self) {
        {
            let mut s = self.pipe.s.lock();
            s.readers -= self.read as u32;
            s.writers -= self.write as u32;
            if s.readers == 0 && s.writers == 0 {
                s.ring.clear();
            }
        }
        self.pipe.can_read.wake();
        self.pipe.can_write.wake();
    }
}
pub fn broken_pipe() -> Errno {
    let t = crate::sched::current_arc();
    signal::to_thread(&t, Info::kill(SIGPIPE, t.proc.pid, 0));
    EPIPE
}
/// The pipe a file is, if it is one.
pub fn of(f: &File) -> Option<&End> {
    f.ops.any().downcast_ref()
}
/// For `splice`, which must not lose what only one of its two ends has taken.
impl End {
    pub fn same(&self, o: &End) -> bool {
        Arc::ptr_eq(&self.pipe, &o.pipe)
    }
    /// For how much there is room, as soon as there is any.
    pub fn room(&self, nonblock: bool) -> Res {
        let p = &self.pipe;
        let r = wait::retry(nonblock, |a| a(&p.can_write), || {
            let s = p.s.lock();
            match s.cap.saturating_sub(s.ring.len()) {
                _ if s.readers == 0 => Err(EPIPE),
                0 => Err(EAGAIN),
                n => Ok(n),
            }
        });
        r.map_err(|e| if e == EPIPE { broken_pipe() } else { e })
    }
    /// All of it, even if others have filled the pipe since `room`.
    pub fn put(&self, b: &[u8]) {
        self.pipe.s.lock().ring.push(b);
        self.pipe.can_read.wake();
    }
    /// The next one to read gets this.
    pub fn unread(&self, b: &[u8]) {
        self.pipe.s.lock().ring.unread(b);
        self.pipe.can_read.wake();
    }
    pub fn take(&self, nonblock: bool, buf: &mut Buf) -> Res {
        if buf.left() == 0 {
            return Ok(0);
        }
        let p = &self.pipe;
        let r = wait::retry(nonblock, |a| a(&p.can_read), || {
            let mut s = p.s.lock();
            if s.ring.len() > 0 {
                return s.ring.drain(buf, false);
            }
            if s.writers == 0 {
                return Ok(0);
            }
            Err(EAGAIN)
        })?;
        if r > 0 {
            p.can_write.wake();
        }
        Ok(r)
    }
}
impl Ops for End {
    fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        self.take(f.nonblock(), buf)
    }
    fn write(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        let p = &self.pipe;
        let total = buf.left();
        let mut done = 0;
        while done < total {
            let need = if total <= ATOMIC { total } else { 1 };
            let r = wait::retry(f.nonblock(), |a| a(&p.can_write), || {
                let mut s = p.s.lock();
                if s.readers == 0 {
                    return Err(EPIPE);
                }
                if s.ring.len() + need > s.cap {
                    return Err(EAGAIN);
                }
                let cap = s.cap;
                s.ring.fill(buf, cap)
            });
            match r {
                Ok(n) => {
                    done += n;
                    p.can_read.wake();
                }
                Err(EPIPE) if done == 0 => return Err(broken_pipe()),
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            }
        }
        Ok(done)
    }
    fn poll(&self, _: &File) -> u32 {
        let s = self.pipe.s.lock();
        let mut e = 0;
        if self.read {
            if s.ring.len() > 0 {
                e |= POLLIN | POLLRDNORM;
            }
            if s.writers == 0 {
                e |= POLLHUP;
            }
        }
        if self.write {
            if s.ring.len() + ATOMIC <= s.cap {
                e |= POLLOUT | POLLWRNORM;
            }
            if s.readers == 0 {
                e |= POLLERR;
            }
        }
        e
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        if self.read {
            add(&self.pipe.can_read);
        }
        if self.write {
            add(&self.pipe.can_write);
        }
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        match cmd {
            0x541b => {
                let n = self.pipe.s.lock().ring.len() as i32;
                crate::mm::user::put(arg, n)?;
                Ok(0)
            }
            _ => Err(ENOTTY),
        }
    }
    fn close(&self, _: &File) {
        self.leave();
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
/// F_GETPIPE_SZ and F_SETPIPE_SZ.
pub fn size(f: &File, set: Option<usize>) -> Res {
    let e = f.ops.any().downcast_ref::<End>().ok_or(EBADF)?;
    let mut s = e.pipe.s.lock();
    if let Some(n) = set {
        let n = n.max(4096).checked_next_power_of_two().ok_or(EINVAL)?;
        if n > 1 << 20 {
            return Err(EPERM);
        }
        if n < s.ring.len() {
            return Err(EBUSY);
        }
        s.cap = n;
    }
    Ok(s.cap)
}
