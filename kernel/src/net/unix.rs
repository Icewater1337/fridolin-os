//! Unix sockets: named by a file, by an abstract name, or not at all.
use super::stream::{self, Conn};
use super::*;
use crate::fs::{New, S_IFMT, S_IFSOCK};
use crate::socket_ops;
use crate::sync::Var;
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;
use alloc::sync::Weak;

struct Datagram {
    data: Vec<u8>,
    from: Vec<u8>,
    files: Files,
    peer: Peer,
}
enum Role {
    Fresh,
    Listening { backlog: usize, waiting: VecDeque<Arc<Unix>> },
    Connected(Conn),
}
/// The part of a datagram socket others can send to.
struct Inbox {
    q: Mutex<(VecDeque<Datagram>, bool)>, // and: closed
    can_read: WaitQueue,
    can_write: WaitQueue,
    carrying: Var<usize>, // how many of them have files with them
}
pub struct Unix {
    kind: i32,
    role: Mutex<Role>,
    name: Mutex<Vec<u8>>, // address bytes behind the family
    peer_name: Mutex<Vec<u8>>,
    inbox: Arc<Inbox>,
    to: Mutex<Option<Arc<Inbox>>>,
    changed: WaitQueue,
    options: Options,
    me: Weak<Unix>,
    owner: Peer,
    shut: Var<u32>,
}
/// Bound names. A file's key is its inode's address, which the entry keeps.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone)]
enum Key {
    File(usize),
    Abstract(u16, Vec<u8>), // every cell has names of its own
}
type Entry = (Weak<Unix>, Option<Arc<dyn fs::Inode>>);
static BOUND: Mutex<BTreeMap<Key, Entry>> = Mutex::new(BTreeMap::new());

fn address(name: &[u8]) -> Vec<u8> {
    let mut v = AF_UNIX.to_le_bytes().to_vec();
    v.extend_from_slice(name);
    v
}
fn path_of(name: &[u8]) -> &[u8] {
    &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())]
}
fn find(addr: &[u8]) -> Res<Arc<Unix>> {
    if addr.len() < 2 || u16::from_le_bytes([addr[0], addr[1]]) != AF_UNIX {
        return Err(EINVAL);
    }
    let name = &addr[2..];
    if name.is_empty() {
        return Err(EINVAL);
    }
    let key = if name[0] == 0 {
        Key::Abstract(cell::here(), name.to_vec())
    } else {
        let p = crate::sched::current().place();
        let d = fs::follow(&p, p.cwd.clone(), path_of(name), true)?.get()?;
        let s = d.inode.stat();
        crate::proc::cred().check(&s, 2)?;
        if s.mode & S_IFMT != S_IFSOCK {
            return Err(ECONNREFUSED);
        }
        // Whoever may only read cannot speak to what is there either.
        d.writable()?;
        Key::File(Arc::as_ptr(&d.inode) as *const u8 as usize)
    };
    BOUND.lock().get(&key).and_then(|e| e.0.upgrade()).ok_or(ECONNREFUSED)
}
impl Unix {
    pub fn new(kind: i32) -> Arc<Unix> {
        Self::with(kind, Role::Fresh)
    }
    fn with(kind: i32, role: Role) -> Arc<Unix> {
        Arc::new_cyclic(|w| Unix {
            kind,
            role: Mutex::new(role),
            name: Mutex::new(Vec::new()),
            peer_name: Mutex::new(Vec::new()),
            inbox: Arc::new(Inbox { q: Mutex::new((VecDeque::new(), false)), can_read: WaitQueue::new(), can_write: WaitQueue::new(), carrying: Var::new(0) }),
            to: Mutex::new(None),
            changed: WaitQueue::new(),
            options: Options::new(),
            me: w.clone(),
            owner: me(),
            shut: Var::new(0),
        })
    }
    fn conn(&self) -> Option<Conn> {
        match &*self.role.lock() {
            Role::Connected(c) => Some(c.clone()),
            _ => None,
        }
    }
    /// Shows the files that wait to be received here, or at a connection that
    /// waits to be accepted. Whoever takes them out takes all.
    pub fn carries(&self, f: &mut dyn FnMut(&mut Files)) {
        if let Some(c) = self.conn() {
            c.carries(f);
        }
        if self.inbox.carrying.get() > 0 {
            self.inbox.q.lock().0.iter_mut().for_each(|d| f(&mut d.files));
        }
        let waiting: Vec<Arc<Unix>> = match &*self.role.lock() {
            Role::Listening { waiting, .. } => waiting.iter().cloned().collect(),
            _ => return,
        };
        waiting.iter().for_each(|w| w.carries(f));
    }
    fn packets(&self) -> bool {
        self.kind != STREAM
    }
    fn send_packet(&self, f: &File, buf: &mut Buf, m: Message, to: Arc<Inbox>) -> Res {
        if buf.left() > 212_992 {
            return Err(EMSGSIZE);
        }
        let data = buf.take_all()?;
        let n = data.len();
        let mut d = Some(Datagram { data, from: address(&self.name.lock()), files: m.files, peer: me() });
        wait::retry(f.nonblock() || m.flags & MSG_DONTWAIT != 0, |a| a(&to.can_write), || {
            let mut q = to.q.lock();
            if q.1 {
                return Err(if self.kind == SEQPACKET { EPIPE } else { ECONNREFUSED });
            }
            if q.0.len() >= 512 {
                return Err(EAGAIN);
            }
            if d.as_ref().is_some_and(|d| !d.files.is_empty()) {
                to.carrying.set(to.carrying.get() + 1);
            }
            q.0.extend(d.take());
            Ok(())
        })?;
        to.can_read.wake();
        Ok(n)
    }
}
pub fn pair(kind: i32, flags: u32) -> Res<(Arc<File>, Arc<File>)> {
    if !matches!(kind, STREAM | DGRAM | SEQPACKET) {
        return Err(ESOCKTNOSUPPORT);
    }
    let (a, b) = if kind == STREAM {
        let (x, y) = stream::pair(false, me(), me());
        (Unix::with(kind, Role::Connected(x)), Unix::with(kind, Role::Connected(y)))
    } else {
        let (a, b) = (Unix::new(kind), Unix::new(kind));
        *a.to.lock() = Some(b.inbox.clone());
        *b.to.lock() = Some(a.inbox.clone());
        (a, b)
    };
    Ok((file(a, flags), file(b, flags)))
}
impl Socket for Unix {
    fn kind(&self) -> (u16, i32, i32) {
        (AF_UNIX, self.kind, 0)
    }
    fn bind(&self, _f: &File, addr: &[u8]) -> Res {
        if addr.len() < 2 || u16::from_le_bytes([addr[0], addr[1]]) != AF_UNIX || addr.len() > 110 {
            return Err(EINVAL);
        }
        if !self.name.lock().is_empty() {
            return Err(EINVAL);
        }
        let mut name = addr[2..].to_vec();
        if name.is_empty() {
            name = vec![0];
            name.extend_from_slice(format!("{:05x}", fs::new_ino()).as_bytes());
        }
        let (key, inode) = if name[0] == 0 {
            (Key::Abstract(cell::here(), name.clone()), None)
        } else {
            let p = crate::sched::current().place();
            let found = fs::follow(&p, p.cwd.clone(), path_of(&name), false)?;
            if found.spot.is_some() {
                return Err(EADDRINUSE);
            }
            let d = fs::create(&found, New::Node(S_IFSOCK, 0), 0o777 & !p.umask)?;
            name.truncate(path_of(&name).len());
            name.push(0);
            (Key::File(Arc::as_ptr(&d.inode) as *const u8 as usize), Some(d.inode.clone()))
        };
        let mut b = BOUND.lock();
        if b.get(&key).is_some_and(|e| e.0.upgrade().is_some()) {
            return Err(EADDRINUSE);
        }
        b.insert(key, (self.me.clone(), inode));
        *self.name.lock() = name;
        Ok(0)
    }
    fn listen(&self, backlog: usize) -> Res {
        if self.name.lock().is_empty() || self.kind == DGRAM {
            return Err(if self.kind == DGRAM { EOPNOTSUPP } else { EINVAL });
        }
        let mut r = self.role.lock();
        match &mut *r {
            Role::Fresh => *r = Role::Listening { backlog: backlog.clamp(1, 4096), waiting: VecDeque::new() },
            Role::Listening { backlog: b, .. } => *b = backlog.clamp(1, 4096),
            Role::Connected(_) => return Err(EINVAL),
        }
        Ok(0)
    }
    fn connect(&self, f: &File, addr: &[u8]) -> Res {
        if self.kind == DGRAM {
            if addr.len() >= 2 && addr[0] == 0 && addr[1] == 0 {
                *self.to.lock() = None;
                return Ok(0);
            }
            let t = find(addr)?;
            if t.kind != DGRAM {
                return Err(EPROTOTYPE);
            }
            *self.to.lock() = Some(t.inbox.clone());
            *self.peer_name.lock() = t.name.lock().clone();
            return Ok(0);
        }
        if !matches!(*self.role.lock(), Role::Fresh) || self.to.lock().is_some() {
            return Err(EISCONN);
        }
        let t = find(addr)?;
        if t.kind != self.kind {
            return Err(EPROTOTYPE);
        }
        let other = Unix::new(self.kind);
        *other.name.lock() = t.name.lock().clone();
        *other.peer_name.lock() = self.name.lock().clone();
        let mut mine = None;
        if self.packets() {
            *other.to.lock() = Some(self.inbox.clone());
        } else {
            let (a, b) = stream::pair(false, me(), t.owner);
            mine = Some(a);
            *other.role.lock() = Role::Connected(b);
        }
        wait::retry(f.nonblock(), |a| a(&t.changed), || match &mut *t.role.lock() {
            Role::Listening { backlog, waiting } => {
                if waiting.len() > *backlog {
                    return Err(EAGAIN);
                }
                waiting.push_back(other.clone());
                Ok(())
            }
            _ => Err(ECONNREFUSED),
        })?;
        match mine {
            Some(c) => *self.role.lock() = Role::Connected(c),
            None => *self.to.lock() = Some(other.inbox.clone()),
        }
        *self.peer_name.lock() = t.name.lock().clone();
        t.changed.wake();
        self.changed.wake();
        Ok(0)
    }
    fn accept(&self, f: &File, flags: u32) -> Res<Arc<File>> {
        let s = wait::retry(f.nonblock(), |a| a(&self.changed), || match &mut *self.role.lock() {
            Role::Listening { waiting, .. } => waiting.pop_front().ok_or(EAGAIN),
            _ => Err(EINVAL),
        })?;
        self.changed.wake();
        Ok(file(s, flags))
    }
    fn name(&self) -> Vec<u8> {
        address(&self.name.lock())
    }
    fn peer(&self) -> Res<Vec<u8>> {
        if self.conn().is_none() && self.to.lock().is_none() {
            return Err(ENOTCONN);
        }
        Ok(address(&self.peer_name.lock()))
    }
    fn send(&self, f: &File, buf: &mut Buf, mut m: Message) -> Res {
        if self.packets() {
            if self.shut.get() & 2 != 0 {
                return Err(EPIPE);
            }
            let to = match &m.to {
                Some(a) => find(a)?.inbox.clone(),
                None => self.to.lock().clone().ok_or(ENOTCONN)?,
            };
            return self.send_packet(f, buf, m, to);
        }
        let Some(c) = self.conn() else { return Err(ENOTCONN) };
        c.send(f, buf, &mut m, self.options.timeout(21))
    }
    fn recv(&self, f: &File, buf: &mut Buf, flags: u32) -> Res<Received> {
        if self.packets() {
            let i = &self.inbox;
            let connected = self.kind == SEQPACKET;
            let deadline = self.options.timeout(20).map(crate::time::deadline);
            let nonblock = f.nonblock() || flags & MSG_DONTWAIT != 0;
            let op = || -> Res<Received> {
                let mut q = i.q.lock();
                let Some(d) = q.0.front_mut() else {
                    let gone = connected && self.to.lock().as_ref().is_none_or(|t| t.q.lock().1);
                    return if gone || self.shut.get() & 1 != 0 { Ok(Received::default()) } else { Err(EAGAIN) };
                };
                let n = buf.put(&d.data)?;
                let mut r = Received { n, full: d.data.len(), from: d.from.clone(), peer: Some(d.peer), ..Default::default() };
                if n < d.data.len() {
                    r.flags |= MSG_TRUNC;
                }
                if flags & MSG_PEEK == 0 {
                    let files = core::mem::take(&mut d.files);
                    if !files.is_empty() {
                        i.carrying.set(i.carrying.get() - 1);
                        r.files = files.land();
                    }
                    q.0.pop_front();
                }
                Ok(r)
            };
            let r = wait::retry_for(nonblock, deadline, |a| a(&i.can_read), op)?;
            i.can_write.wake();
            return Ok(r);
        }
        let Some(c) = self.conn() else { return Err(if self.listening() { EINVAL } else { ENOTCONN }) };
        c.recv(f, buf, flags, self.options.timeout(20))
    }
    fn shutdown(&self, how: u32) -> Res {
        if self.packets() {
            self.shut.set(self.shut.get() | how + 1);
            self.inbox.can_read.wake();
            return Ok(0);
        }
        self.conn().ok_or(ENOTCONN)?.shutdown(how);
        Ok(0)
    }
    fn options(&self) -> &Options {
        &self.options
    }
    fn listening(&self) -> bool {
        matches!(*self.role.lock(), Role::Listening { .. })
    }
    fn peer_cred(&self) -> Option<Peer> {
        Some(self.conn().map_or(self.owner, |c| c.peer))
    }
}
impl Ops for Unix {
    socket_ops!();
    fn poll(&self, _: &File) -> u32 {
        if self.packets() {
            if let Role::Listening { waiting, .. } = &*self.role.lock() {
                return if waiting.is_empty() { 0 } else { POLLIN | POLLRDNORM };
            }
            let to = self.to.lock().clone();
            let mut e = 0;
            if !self.inbox.q.lock().0.is_empty() || self.shut.get() & 1 != 0 {
                e |= POLLIN | POLLRDNORM;
            }
            match to {
                Some(t) => {
                    let q = t.q.lock();
                    if q.0.len() < 512 {
                        e |= POLLOUT | POLLWRNORM;
                    }
                    if q.1 && self.kind == SEQPACKET {
                        e |= POLLIN | POLLHUP | POLLRDHUP;
                    }
                }
                None => e |= POLLOUT | POLLWRNORM,
            }
            return e;
        }
        match &*self.role.lock() {
            Role::Fresh => POLLOUT | POLLHUP,
            Role::Listening { waiting, .. } => {
                if waiting.is_empty() {
                    0
                } else {
                    POLLIN | POLLRDNORM
                }
            }
            Role::Connected(c) => c.poll(),
        }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.changed);
        if self.packets() {
            add(&self.inbox.can_read);
            let to = self.to.lock().clone();
            if let Some(t) = to {
                add(&t.can_write);
            }
        } else if let Some(c) = self.conn() {
            c.queues(add);
        }
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        let n = match cmd {
            0x541b if self.packets() => self.inbox.q.lock().0.front().map_or(0, |d| d.data.len()),
            0x541b => self.conn().map_or(0, |c| c.waiting()),
            0x5411 => self.conn().map_or(0, |c| c.unsent()),
            _ => return super::inet::interface_ioctl(cmd, arg),
        };
        crate::mm::user::put(arg, n as i32)?;
        Ok(0)
    }
    fn close(&self, _: &File) {
        {
            let mut b = BOUND.lock();
            let gone: Vec<Key> = b.iter().filter(|(_, e)| core::ptr::eq(e.0.as_ptr(), self)).map(|(k, _)| k.clone()).collect();
            let dead: Vec<Entry> = gone.iter().filter_map(|k| b.remove(k)).collect();
            drop(b);
            drop(dead);
        }
        let old = core::mem::replace(&mut *self.role.lock(), Role::Fresh);
        match old {
            Role::Connected(c) => c.close(),
            Role::Listening { waiting, .. } => {
                for w in waiting {
                    if let Some(c) = w.conn() {
                        c.close();
                    }
                    w.inbox.q.lock().1 = true;
                    w.inbox.can_write.wake();
                }
            }
            Role::Fresh => {}
        }
        let left = {
            let mut q = self.inbox.q.lock();
            q.1 = true;
            self.inbox.carrying.set(0);
            core::mem::take(&mut q.0)
        };
        drop(left);
        self.inbox.can_write.wake();
        let to = self.to.lock().take();
        if let Some(t) = to {
            t.can_read.wake();
        }
        self.changed.wake();
    }
}
