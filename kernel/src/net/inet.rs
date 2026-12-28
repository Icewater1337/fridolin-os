//! TCP and UDP on the loopback addresses.
use super::stream::{self, Conn};
use super::*;
use crate::socket_ops;
use crate::sync::{Global, Var};
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;
use alloc::sync::Weak;

/// Addresses are kept in the IPv6 form; IPv4 ones as ::ffff:a.b.c.d.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Addr {
    ip: [u8; 16],
    port: u16,
}
const MAPPED: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff];
const ANY: [u8; 16] = [0; 16];
impl Addr {
    fn v4(a: [u8; 4], port: u16) -> Addr {
        let mut ip = [0; 16];
        ip[..12].copy_from_slice(&MAPPED);
        ip[12..].copy_from_slice(&a);
        Addr { ip, port }
    }
    fn is_v4(&self) -> bool {
        self.ip[..12] == MAPPED
    }
    fn any(&self) -> bool {
        self.ip == ANY || self.is_v4() && self.ip[12..] == [0; 4]
    }
    fn local(&self) -> bool {
        self.any() || self.is_v4() && self.ip[12] == 127 || self.ip == Self::one6()
    }
    fn one6() -> [u8; 16] {
        let mut a = [0; 16];
        a[15] = 1;
        a
    }
    /// Where a connection to "any address" really goes.
    fn target(self) -> Addr {
        if !self.any() {
            self
        } else if self.is_v4() {
            Addr::v4([127, 0, 0, 1], self.port)
        } else {
            Addr { ip: Self::one6(), port: self.port }
        }
    }
    fn parse(b: &[u8], family: u16) -> Res<Addr> {
        if b.len() < 2 {
            return Err(EINVAL);
        }
        let f = u16::from_le_bytes([b[0], b[1]]);
        if f != family && !(f == 0 && family == AF_INET) {
            return Err(EAFNOSUPPORT);
        }
        if b.len() < if family == AF_INET { 16 } else { 24 } {
            return Err(EINVAL);
        }
        let port = u16::from_be_bytes([b[2], b[3]]);
        Ok(if family == AF_INET {
            Addr::v4(b[4..8].try_into().unwrap(), port)
        } else {
            Addr { ip: b[8..24].try_into().unwrap(), port }
        })
    }
    fn bytes(&self, family: u16) -> Vec<u8> {
        let mut v = family.to_le_bytes().to_vec();
        v.extend_from_slice(&self.port.to_be_bytes());
        if family == AF_INET {
            v.extend_from_slice(&self.ip[12..]);
            v.resize(16, 0);
        } else {
            v.extend_from_slice(&[0; 4]);
            v.extend_from_slice(&self.ip);
            v.extend_from_slice(&[0; 4]);
        }
        v
    }
    fn unset(family: u16) -> Addr {
        if family == AF_INET {
            Addr::v4([0; 4], 0)
        } else {
            Addr { ip: ANY, port: 0 }
        }
    }
    /// Does a socket bound here receive what is sent to `to`?
    fn takes(&self, to: &Addr, only6: bool) -> bool {
        self.port == to.port && (self.ip == to.ip || self.any() && (self.is_v4() == to.is_v4() || !self.is_v4() && !only6))
    }
    fn clashes(&self, o: &Addr, only6: bool, o_only6: bool) -> bool {
        self.port == o.port && (self.ip == o.ip || self.takes(o, only6) || o.takes(self, o_only6))
    }
}
static NEXT_PORT: Global<u16> = Global::new(0);
fn free_port(used: impl Fn(u16) -> bool) -> Res<u16> {
    let n = NEXT_PORT.get();
    if *n == 0 {
        *n = 32768 + (crate::arch::random() % 20000) as u16;
    }
    for _ in 0..28000 {
        *n = if *n >= 60999 { 32768 } else { *n + 1 };
        if !used(*n) {
            return Ok(*n);
        }
    }
    Err(EADDRINUSE)
}

enum Role {
    Fresh,
    Listening { backlog: usize, waiting: VecDeque<Arc<Tcp>> },
    Connected(Conn),
}
pub struct Tcp {
    family: u16,
    role: Mutex<Role>,
    here: Var<Addr>,
    there: Var<Option<Addr>>,
    bound: Var<bool>,
    err: Var<i32>,
    progress: Var<u8>, // a connect in progress: 1 it worked, 2 it failed
    changed: WaitQueue,
    options: Options,
    me: Weak<Tcp>,
}
static TCP: Mutex<Vec<Weak<Tcp>>> = Mutex::new(Vec::new());

impl Tcp {
    pub fn new(family: u16) -> Arc<Tcp> {
        Self::with(family, Role::Fresh, Addr::unset(family), None)
    }
    fn with(family: u16, role: Role, here: Addr, there: Option<Addr>) -> Arc<Tcp> {
        Arc::new_cyclic(|w| Tcp {
            family,
            role: Mutex::new(role),
            here: Var::new(here),
            there: Var::new(there),
            bound: Var::new(false),
            err: Var::new(0),
            progress: Var::new(0),
            changed: WaitQueue::new(),
            options: Options::new(),
            me: w.clone(),
        })
    }
    fn only6(&self) -> bool {
        self.options.flag(41, 26)
    }
    fn conn(&self) -> Option<Conn> {
        match &*self.role.lock() {
            Role::Connected(c) => Some(c.clone()),
            _ => None,
        }
    }
    fn take_port(&self, mut a: Addr) -> Res<()> {
        let mut l = TCP.lock();
        let live: Vec<Arc<Tcp>> = l.iter().filter_map(|w| w.upgrade()).collect();
        if a.port == 0 {
            a.port = free_port(|p| live.iter().any(|t| t.here.get().port == p))?;
        } else {
            let reuse = self.options.flag(1, 2) || self.options.flag(1, 15);
            let clash = live.iter().any(|t| {
                t.here.get().clashes(&a, t.only6(), self.only6()) && (t.listening() || !(reuse && (t.options.flag(1, 2) || t.options.flag(1, 15))) && t.bound.get())
            });
            if clash {
                return Err(EADDRINUSE);
            }
        }
        self.here.set(a);
        self.bound.set(true);
        l.push(self.me.clone());
        Ok(())
    }
    /// Connects to a listener on this machine.
    fn reach(&self, f: &File, to: Addr) -> Res {
        let live: Vec<Arc<Tcp>> = TCP.lock().iter().filter_map(|w| w.upgrade()).collect();
        let Some(t) = live.into_iter().find(|t| t.listening() && t.here.get().takes(&to, t.only6())) else {
            return Err(ECONNREFUSED);
        };
        if !self.bound.get() {
            self.take_port(Addr { ip: to.ip, port: 0 })?;
        }
        if self.here.get().any() {
            self.here.set(Addr { ip: to.ip, port: self.here.get().port });
        }
        let (a, b) = stream::pair(true, me(), (0, 0, 0));
        let other = Tcp::with(t.family, Role::Connected(b), to, Some(self.here.get()));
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
        *self.role.lock() = Role::Connected(a);
        self.there.set(Some(to));
        t.changed.wake();
        self.changed.wake();
        Ok(0)
    }
}
impl Socket for Tcp {
    fn kind(&self) -> (u16, i32, i32) {
        (self.family, STREAM, 6)
    }
    fn bind(&self, _f: &File, addr: &[u8]) -> Res {
        let a = Addr::parse(addr, self.family)?;
        if self.bound.get() {
            return Err(EINVAL);
        }
        if !a.local() {
            return Err(EADDRNOTAVAIL);
        }
        self.take_port(a)?;
        Ok(0)
    }
    fn listen(&self, backlog: usize) -> Res {
        if !self.bound.get() {
            self.take_port(Addr::unset(self.family))?;
        }
        let backlog = backlog.clamp(1, 4096);
        let mut r = self.role.lock();
        match &mut *r {
            Role::Fresh => *r = Role::Listening { backlog, waiting: VecDeque::new() },
            Role::Listening { backlog: b, .. } => *b = backlog,
            _ => return Err(EINVAL),
        }
        Ok(0)
    }
    fn connect(&self, f: &File, addr: &[u8]) -> Res {
        let to = Addr::parse(addr, self.family)?.target();
        // A non-blocking connect says "in progress" even though loopback is
        // at once ready: programs count on hearing how it went later.
        match self.progress.replace(0) {
            0 => {}
            1 => return Ok(0),
            _ => return Err(Errno(self.err.replace(0))),
        }
        match &*self.role.lock() {
            Role::Fresh => {}
            Role::Connected(_) => return Err(EISCONN),
            _ => return Err(EINVAL),
        }
        if !to.local() {
            return Err(ENETUNREACH);
        }
        match self.reach(f, to) {
            Err(EAGAIN | ERESTART) if !f.nonblock() => Err(ERESTART),
            r if !f.nonblock() => r,
            Ok(_) => {
                self.progress.set(1);
                Err(EINPROGRESS)
            }
            Err(e) => {
                self.progress.set(2);
                self.err.set(if e == EAGAIN { ECONNREFUSED.0 } else { e.0 });
                self.changed.wake();
                Err(EINPROGRESS)
            }
        }
    }
    fn accept(&self, f: &File, flags: u32) -> Res<Arc<File>> {
        let deadline = self.options.timeout(20).filter(|_| !f.nonblock()).map(crate::time::deadline);
        let mut op = || match &mut *self.role.lock() {
            Role::Listening { waiting, .. } => waiting.pop_front().ok_or(EAGAIN),
            _ => Err(EINVAL),
        };
        let s = if f.nonblock() {
            op()?
        } else {
            wait::until(|a| a(&self.changed), deadline, || match op() {
                Err(EAGAIN) => None,
                r => Some(r),
            })
            .unwrap_or_else(|e| Err(if e == ETIMEDOUT { EAGAIN } else { e }))?
        };
        self.changed.wake();
        Ok(file(s, flags))
    }
    fn name(&self) -> Vec<u8> {
        self.here.get().bytes(self.family)
    }
    fn peer(&self) -> Res<Vec<u8>> {
        Ok(self.there.get().ok_or(ENOTCONN)?.bytes(self.family))
    }
    fn send(&self, f: &File, buf: &mut Buf, mut m: Message) -> Res {
        let Some(c) = self.conn() else {
            return Err(if m.flags & MSG_NOSIGNAL == 0 { crate::fs::pipe::broken_pipe() } else { EPIPE });
        };
        m.files.clear();
        c.send(f, buf, &mut m, self.options.timeout(21))
    }
    fn recv(&self, f: &File, buf: &mut Buf, flags: u32) -> Res<Received> {
        let c = self.conn().ok_or(ENOTCONN)?;
        let mut r = c.recv(f, buf, flags, self.options.timeout(20))?;
        r.peer = None;
        Ok(r)
    }
    fn shutdown(&self, how: u32) -> Res {
        self.conn().ok_or(ENOTCONN)?.shutdown(how);
        Ok(0)
    }
    fn options(&self) -> &Options {
        &self.options
    }
    fn error(&self) -> i32 {
        self.err.replace(0)
    }
    fn listening(&self) -> bool {
        matches!(*self.role.lock(), Role::Listening { .. })
    }
}
impl Ops for Tcp {
    socket_ops!();
    fn poll(&self, _: &File) -> u32 {
        match &*self.role.lock() {
            Role::Fresh if self.err.get() != 0 => POLLIN | POLLOUT | POLLERR | POLLHUP,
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
        if let Some(c) = self.conn() {
            c.queues(add);
        }
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        match cmd {
            0x541b | 0x5411 => {
                let n = self.conn().map_or(0, |c| if cmd == 0x541b { c.waiting() } else { c.unsent() });
                crate::mm::user::put(arg, n as i32)?;
                Ok(0)
            }
            _ => interface_ioctl(cmd, arg),
        }
    }
    fn close(&self, _: &File) {
        let old = core::mem::replace(&mut *self.role.lock(), Role::Fresh);
        TCP.lock().retain(|w| w.strong_count() > 0 && !core::ptr::eq(w.as_ptr(), self));
        match old {
            Role::Connected(c) => c.close(),
            Role::Listening { waiting, .. } => {
                for w in waiting {
                    if let Some(c) = w.conn() {
                        c.close();
                    }
                }
            }
            Role::Fresh => {}
        }
        self.changed.wake();
    }
}

// ---- UDP ----
struct Packet {
    from: Addr,
    data: Vec<u8>,
}
pub struct Udp {
    family: u16,
    here: Var<Addr>,
    there: Var<Option<Addr>>,
    bound: Var<bool>,
    inbox: Mutex<VecDeque<Packet>>,
    err: Var<i32>,
    q: WaitQueue,
    options: Options,
    me: Weak<Udp>,
}
static UDP: Mutex<Vec<Weak<Udp>>> = Mutex::new(Vec::new());
impl Udp {
    pub fn new(family: u16) -> Arc<Udp> {
        Arc::new_cyclic(|w| Udp {
            family,
            here: Var::new(Addr::unset(family)),
            there: Var::new(None),
            bound: Var::new(false),
            inbox: Mutex::new(VecDeque::new()),
            err: Var::new(0),
            q: WaitQueue::new(),
            options: Options::new(),
            me: w.clone(),
        })
    }
    fn only6(&self) -> bool {
        self.options.flag(41, 26)
    }
    fn take_port(&self, mut a: Addr) -> Res<()> {
        let mut l = UDP.lock();
        let live: Vec<Arc<Udp>> = l.iter().filter_map(|w| w.upgrade()).collect();
        if a.port == 0 {
            a.port = free_port(|p| live.iter().any(|t| t.here.get().port == p))?;
        } else if live.iter().any(|t| t.here.get().clashes(&a, t.only6(), self.only6()) && !(self.options.flag(1, 2) && t.options.flag(1, 2))) {
            return Err(EADDRINUSE);
        }
        self.here.set(a);
        self.bound.set(true);
        l.push(self.me.clone());
        Ok(())
    }
}
impl Socket for Udp {
    fn kind(&self) -> (u16, i32, i32) {
        (self.family, DGRAM, 17)
    }
    fn bind(&self, _f: &File, addr: &[u8]) -> Res {
        let a = Addr::parse(addr, self.family)?;
        if self.bound.get() {
            return Err(EINVAL);
        }
        if !a.local() {
            return Err(EADDRNOTAVAIL);
        }
        self.take_port(a)?;
        Ok(0)
    }
    fn connect(&self, _f: &File, addr: &[u8]) -> Res {
        if addr.len() >= 2 && addr[0] == 0 && addr[1] == 0 {
            self.there.set(None);
            return Ok(0);
        }
        let to = Addr::parse(addr, self.family)?.target();
        if !to.local() {
            return Err(ENETUNREACH);
        }
        if !self.bound.get() {
            self.take_port(Addr { ip: to.ip, port: 0 })?;
        } else if self.here.get().any() {
            self.here.set(Addr { ip: to.ip, port: self.here.get().port });
        }
        self.there.set(Some(to));
        Ok(0)
    }
    fn name(&self) -> Vec<u8> {
        self.here.get().bytes(self.family)
    }
    fn peer(&self) -> Res<Vec<u8>> {
        Ok(self.there.get().ok_or(ENOTCONN)?.bytes(self.family))
    }
    fn send(&self, _f: &File, buf: &mut Buf, m: Message) -> Res {
        let to = match &m.to {
            Some(a) => Addr::parse(a, self.family)?.target(),
            None => self.there.get().ok_or(EDESTADDRREQ)?,
        };
        if !to.local() {
            return Err(ENETUNREACH);
        }
        if buf.left() > 65507 {
            return Err(EMSGSIZE);
        }
        let e = self.err.replace(0);
        if e != 0 {
            return Err(Errno(e));
        }
        if !self.bound.get() {
            self.take_port(Addr::unset(self.family))?;
        }
        let data = buf.take_all()?;
        let n = data.len();
        let from = Addr { port: self.here.get().port, ip: if self.here.get().any() { to.ip } else { self.here.get().ip } };
        let live: Vec<Arc<Udp>> = UDP.lock().iter().filter_map(|w| w.upgrade()).collect();
        match live.iter().find(|t| t.here.get().takes(&to, t.only6()) && t.there.get().is_none_or(|p| p == from)) {
            Some(t) => {
                if t.inbox.lock().len() < 4096 {
                    t.inbox.lock().push_back(Packet { from, data });
                }
                t.q.wake();
            }
            None => {
                if self.there.get().is_some() {
                    self.err.set(ECONNREFUSED.0);
                    self.q.wake();
                }
            }
        }
        Ok(n)
    }
    fn recv(&self, f: &File, buf: &mut Buf, flags: u32) -> Res<Received> {
        let deadline = self.options.timeout(20).map(crate::time::deadline);
        let mut op = || {
            let e = self.err.replace(0);
            if e != 0 {
                return Err(Errno(e));
            }
            let mut q = self.inbox.lock();
            let p = q.front().ok_or(EAGAIN)?;
            let n = buf.put(&p.data)?;
            let r = Received { n, full: p.data.len(), from: p.from.bytes(self.family), flags: if n < p.data.len() { MSG_TRUNC } else { 0 }, ..Default::default() };
            if flags & MSG_PEEK == 0 {
                q.pop_front();
            }
            Ok(r)
        };
        if f.nonblock() || flags & MSG_DONTWAIT != 0 {
            return op();
        }
        wait::until(|a| a(&self.q), deadline, || match op() {
            Err(EAGAIN) => None,
            r => Some(r),
        })
        .unwrap_or_else(|e| Err(if e == ETIMEDOUT { EAGAIN } else { e }))
    }
    fn shutdown(&self, _how: u32) -> Res {
        if self.there.get().is_none() {
            return Err(ENOTCONN);
        }
        Ok(0)
    }
    fn options(&self) -> &Options {
        &self.options
    }
    fn error(&self) -> i32 {
        self.err.replace(0)
    }
}
impl Ops for Udp {
    socket_ops!();
    fn poll(&self, _: &File) -> u32 {
        let e = if self.err.get() != 0 { POLLERR } else { 0 };
        e | POLLOUT | POLLWRNORM | if self.inbox.lock().is_empty() { 0 } else { POLLIN | POLLRDNORM }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.q);
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        if cmd == 0x541b {
            let n = self.inbox.lock().front().map_or(0, |p| p.data.len());
            crate::mm::user::put(arg, n as i32)?;
            return Ok(0);
        }
        interface_ioctl(cmd, arg)
    }
    fn close(&self, _: &File) {
        UDP.lock().retain(|w| w.strong_count() > 0 && !core::ptr::eq(w.as_ptr(), self));
    }
}
/// The old way to ask about network cards: there is only "lo".
pub fn interface_ioctl(cmd: u32, arg: usize) -> Res {
    use crate::mm::user;
    let mut req = [0u8; 40];
    if cmd == 0x8912 {
        // SIOCGIFCONF
        let [len, _] = user::get::<[i32; 2]>(arg)?;
        let at = user::get::<usize>(arg.wrapping_add(8))?;
        if at != 0 && len >= 40 {
            req[..2].copy_from_slice(b"lo");
            req[16..18].copy_from_slice(&AF_INET.to_le_bytes());
            req[20..24].copy_from_slice(&[127, 0, 0, 1]);
            user::write(at, &req)?;
        }
        user::put(arg, 40i32)?;
        return Ok(0);
    }
    if !(0x8910..=0x8942).contains(&cmd) {
        return Err(ENOTTY);
    }
    user::read(arg, &mut req)?;
    let name = &req[..16];
    if cmd != 0x8910 && !name.starts_with(b"lo\0") {
        return Err(ENODEV);
    }
    match cmd {
        0x8910 if req[16..20] != 1i32.to_le_bytes() => return Err(ENODEV),
        0x8910 => req[..16].copy_from_slice(b"lo\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
        0x8913 => req[16..18].copy_from_slice(&0x49u16.to_le_bytes()),
        0x8915 | 0x8919 | 0x891b => {
            req[16..18].copy_from_slice(&AF_INET.to_le_bytes());
            req[20..24].copy_from_slice(if cmd == 0x891b { &[255, 0, 0, 0] } else { &[127, 0, 0, 1] });
        }
        0x8921 => req[16..20].copy_from_slice(&65536i32.to_le_bytes()),
        0x8927 => req[16..18].copy_from_slice(&772u16.to_le_bytes()),
        0x8933 => req[16..20].copy_from_slice(&1i32.to_le_bytes()),
        _ => return Err(ENOTTY),
    }
    user::write(arg, &req)?;
    Ok(0)
}
