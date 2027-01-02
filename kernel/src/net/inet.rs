//! TCP and UDP sockets. What stays inside the machine takes a short way; the
//! rest goes through `tcp` and `wire`.
use super::stream::{self, Conn};
use super::tcp::{self, Tcb};
use super::wire::{self, Ip, Packet};
use super::*;
use crate::socket_ops;
use crate::sync::{Global, Var};
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Weak;

/// Addresses are kept in the IPv6 form; IPv4 ones as ::ffff:a.b.c.d.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Addr {
    pub ip: Ip,
    pub port: u16,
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
    /// The low ports belong to the system.
    fn allowed(&self) -> Res<()> {
        let c = crate::proc::cred();
        // A cell with people has all its ports to itself.
        if self.port != 0 && self.port < 1024 && c.people.is_none() && !c.has(crate::proc::cap::NET_BIND_SERVICE) {
            return Err(EACCES);
        }
        Ok(())
    }
    fn is_v4(&self) -> bool {
        self.ip[..12] == MAPPED
    }
    fn any(&self) -> bool {
        self.ip == ANY || self.is_v4() && self.ip[12..] == [0; 4]
    }
    fn loopback(&self) -> bool {
        self.is_v4() && self.ip[12] == 127 || self.ip == Self::one6()
    }
    /// Is this an address of the caller, which it can have a socket at?
    fn own(&self) -> bool {
        self.any() || self.loopback() || cell::addresses().map_or_else(|| wire::ours(&self.ip), |l| l.contains(&self.ip))
    }
    /// Is whoever has this address on this machine?
    fn local(&self) -> bool {
        self.any() || self.loopback() || wire::ours(&self.ip) || cell::at(&self.ip).is_some()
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
const PORTS: usize = 60999 - 32767;
static NEXT_PORT: Global<u16> = Global::new(0);
/// A port that nobody has, in no cell. `of`: the cells of those that are taken.
fn free_port(used: impl Fn(u16) -> bool, of: impl Iterator<Item = u16>) -> Res<u16> {
    let here = cell::here();
    if here != 0 {
        // A cell gets no more than it leaves for others.
        let (mut all, mut mine) = (0, 0);
        of.for_each(|c| (all, mine) = (all + 1, mine + (c == here) as usize));
        if mine >= PORTS.saturating_sub(all).max(16) {
            return Err(EADDRNOTAVAIL);
        }
    }
    let n = NEXT_PORT.get();
    if *n == 0 {
        *n = 32768 + (crate::random::number() % 20000) as u16;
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
    /// Connected to a socket on this machine.
    Here(Conn),
    /// Connected, or about to be, through the network.
    Wire(Arc<Tcb>),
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
    options: Arc<Options>,
    me: Weak<Tcp>,
    cell: u16,
    chosen: Var<bool>, // the program named the port itself
    /// Where callers of this listener are led to: to the cell of that user with
    /// this address.
    leads: Var<Option<(Addr, u32)>>,
    /// Whose cells may call this one at the door of their networks.
    offers: Var<Option<u32>>,
    listener: Var<i32>, // the process that listens
}
/// A socket that came across the wall of a cell is good for what it is connected
/// to, and for nothing new.
fn own(cell: u16) -> Res<()> {
    if cell == cell::here() { Ok(()) } else { Err(EPERM) }
}
/// Where a call to another machine leaves from, if it may.
fn way_out(to: &Ip, from: Option<Ip>, card: Option<&str>) -> Res<wire::Route> {
    // A cell with addresses of its own has none of the long ones. Programs try those
    // first if they seem to lead somewhere.
    if cell::mine().is_some_and(|c| !c.net) || !wire::is4(to) && cell::addresses().is_some() {
        return Err(ENETUNREACH);
    }
    if cell::taken(to) {
        return Err(EHOSTUNREACH);
    }
    wire::route(to, from, card)
}
static TCP: Mutex<Vec<Weak<Tcp>>> = Mutex::new(Vec::new());

impl Tcp {
    pub fn new(family: u16) -> Arc<Tcp> {
        Self::with(cell::here(), family, Role::Fresh, Addr::unset(family), None, Arc::new(Options::new()))
    }
    fn with(cell: u16, family: u16, role: Role, here: Addr, there: Option<Addr>, options: Arc<Options>) -> Arc<Tcp> {
        Arc::new_cyclic(|w| Tcp {
            family,
            role: Mutex::new(role),
            here: Var::new(here),
            there: Var::new(there),
            bound: Var::new(false),
            err: Var::new(0),
            progress: Var::new(0),
            changed: WaitQueue::new(),
            options,
            me: w.clone(),
            cell,
            chosen: Var::new(false),
            leads: Var::new(None),
            offers: Var::new(None),
            listener: Var::new(0),
        })
    }
    fn only6(&self) -> bool {
        self.options.flag(41, 26)
    }
    fn conn(&self) -> Option<Conn> {
        match &*self.role.lock() {
            Role::Here(c) => Some(c.clone()),
            _ => None,
        }
    }
    fn wire(&self) -> Option<Arc<Tcb>> {
        match &*self.role.lock() {
            Role::Wire(t) => Some(t.clone()),
            _ => None,
        }
    }
    pub fn options_copy(&self) -> Options {
        self.options.copy()
    }
    /// For a listener: may one more wait to be accepted?
    pub fn has_room(&self) -> bool {
        matches!(&*self.role.lock(), Role::Listening { backlog, waiting } if waiting.len() <= *backlog)
    }
    /// The listener that the callers of this one are for.
    pub fn led(self: Arc<Self>) -> Option<Arc<Tcp>> {
        match self.leads.get() {
            None => Some(self),
            Some((to, owner)) => cell::of(owner, &to.ip).and_then(|c| listener(&to, c)),
        }
    }
    pub fn cell(&self) -> u16 {
        self.cell
    }
    /// How a socket of this listener says where it is.
    fn shown(&self, at: Addr) -> Addr {
        match cell::address_of(self.cell) {
            Some(ip) => Addr { ip, port: self.here.get().port },
            None => at,
        }
    }
    /// Somebody from outside connected to this listener. False if it cannot
    /// have them any more.
    pub fn arrived(&self, t: Arc<Tcb>) -> bool {
        if !self.has_room() {
            return false;
        }
        let new = Tcp::with(self.cell, self.family, Role::Wire(t.clone()), self.shown(t.here), Some(t.there), t.options.clone());
        if let Role::Listening { waiting, .. } = &mut *self.role.lock() {
            waiting.push_back(new);
        }
        self.changed.wake();
        true
    }
    /// Begins to connect to another machine.
    fn call(&self, to: Addr) -> Res<()> {
        let from = self.here.get();
        let card = self.options.get(1, 25).map(name_of);
        let own = cell::addresses();
        let r = way_out(&to.ip, (own.is_none() && !from.any()).then_some(from.ip), card.as_deref())?;
        // A port that was chosen in a cell is one of the cell's own. Outside
        // somebody else may have it, so the call leaves by another.
        let port = self.chosen.get().then(|| self.here.get().port);
        if !self.bound.get() || self.cell != 0 && port.is_some() {
            self.take_port(Addr { ip: r.src, port: 0 })?;
        }
        let mut a = Addr { ip: r.src, port: self.here.get().port };
        let t = Tcb::open(a, to, self.options.clone());
        a.port = port.unwrap_or(a.port);
        a.ip = own.map_or(a.ip, |l| l[0]);
        self.here.set(a);
        let t = t?;
        self.there.set(Some(to));
        *self.role.lock() = Role::Wire(t);
        self.changed.wake();
        Ok(())
    }
    /// Waits until a call got through, or says how it is with it.
    fn await_call(&self, f: &File, t: &Arc<Tcb>) -> Res {
        let deadline = self.options.timeout(21).filter(|_| !f.nonblock()).map(crate::time::deadline);
        match wait::retry_for(f.nonblock(), deadline, |a| a(&t.can_write), || t.ready()) {
            Ok(()) => Ok(0),
            Err(EAGAIN) if f.nonblock() => Err(EALREADY),
            Err(EAGAIN) => Err(EINPROGRESS),
            Err(ERESTART) => Err(ERESTART),
            Err(e) => {
                *self.role.lock() = Role::Fresh;
                Err(e)
            }
        }
    }
    fn take_port(&self, mut a: Addr) -> Res<()> {
        a.allowed()?;
        let mut l = TCP.lock();
        let live: Vec<Arc<Tcp>> = l.iter().filter_map(|w| w.upgrade()).collect();
        if a.port == 0 {
            a.port = free_port(|p| live.iter().any(|t| t.here.get().port == p) || tcp::uses(p), live.iter().map(|t| t.cell))?;
        } else {
            self.chosen.set(true);
            let reuse = self.options.flag(1, 2) || self.options.flag(1, 15);
            let clash = live.iter().any(|t| {
                t.cell == self.cell && t.here.get().clashes(&a, t.only6(), self.only6()) && (t.listening() || !(reuse && (t.options.flag(1, 2) || t.options.flag(1, 15))) && t.bound.get())
            });
            if clash {
                return Err(EADDRINUSE);
            }
        }
        self.here.set(a);
        if !self.bound.replace(true) {
            l.push(self.me.clone());
        }
        Ok(())
    }
    /// Connects to a listener on this machine: one in the same cell or the cell
    /// with that address, or one of the program that keeps the cell. That is how
    /// it offers something to it. A cell with an address also reaches what leads
    /// into one, as every other machine does.
    fn reach(&self, f: &File, to: Addr) -> Res {
        let (there, mut from) = cell::at(&to.ip).unwrap_or((self.cell, to.ip));
        let door = at_door(&to);
        if let Some((_, me)) = &door {
            from = *me;
        }
        let offered = |t: &Tcp| match t.leads.get() {
            Some((_, owner)) => wire::ours(&to.ip) && cell::calls_for(owner),
            None => cell::mine().is_some_and(|c| c.is_kept_by(t.listener.get())),
        };
        let t = door.map(|d| d.0).or_else(|| listener(&to, there)).or_else(|| listener(&to, 0).filter(|t| offered(t))).ok_or(ECONNREFUSED)?;
        let led = t.leads.get().is_some();
        let t = t.led().ok_or(ECONNREFUSED)?;
        if !self.bound.get() {
            self.take_port(Addr { ip: from, port: 0 })?;
        }
        if self.here.get().any() {
            self.here.set(Addr { ip: from, port: self.here.get().port });
        }
        if led {
            // It is no neighbour that calls, and should not look like one.
            from = cell::address_of(t.cell).map_or(from, |a| cell::door(&a));
        }
        let (a, b) = stream::pair(true, me(), Peer::default());
        let here = self.here.get();
        let seen = Addr { ip: if t.cell == self.cell { here.ip } else { from }, port: here.port };
        let other = Tcp::with(t.cell, t.family, Role::Here(b), if led { t.shown(to) } else { to }, Some(seen), Arc::new(t.options.copy()));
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
        *self.role.lock() = Role::Here(a);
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
        own(self.cell)?;
        if self.bound.get() {
            return Err(EINVAL);
        }
        if !a.own() {
            return Err(EADDRNOTAVAIL);
        }
        self.take_port(a)?;
        Ok(0)
    }
    /// Leads whoever calls to somewhere else from now on.
    fn lead(&self, addr: &[u8]) -> Res<()> {
        let to = Addr::parse(addr, AF_INET)?;
        if cell::here() != 0 || self.cell != 0 {
            return Err(EPERM);
        }
        self.leads.set(Some((to, crate::proc::cred().euid)));
        Ok(())
    }
    fn offer(&self, user: u32) -> Res<()> {
        if cell::here() != 0 || self.cell != 0 {
            return Err(EPERM);
        }
        self.offers.set(Some(user));
        Ok(())
    }
    fn listen(&self, backlog: usize) -> Res {
        own(self.cell)?;
        self.listener.set(me().pid);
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
        if let Some(t) = self.wire() {
            return if t.known() { Err(EISCONN) } else { self.await_call(f, &t) };
        }
        own(self.cell)?;
        match &*self.role.lock() {
            Role::Fresh => {}
            Role::Here(_) => return Err(EISCONN),
            _ => return Err(EINVAL),
        }
        if !to.local() && at_door(&to).is_none() {
            self.call(to)?;
            return match self.wire() {
                Some(t) if !f.nonblock() => self.await_call(f, &t),
                _ => Err(EINPROGRESS),
            };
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
        let op = || match &mut *self.role.lock() {
            Role::Listening { waiting, .. } => waiting.pop_front().ok_or(EAGAIN),
            _ => Err(EINVAL),
        };
        let s = wait::retry_for(f.nonblock(), deadline, |a| a(&self.changed), op)?;
        self.changed.wake();
        Ok(file(s, flags))
    }
    fn name(&self) -> Vec<u8> {
        self.here.get().bytes(self.family)
    }
    fn peer(&self) -> Res<Vec<u8>> {
        if self.wire().is_some_and(|t| t.connecting()) {
            return Err(ENOTCONN);
        }
        Ok(self.there.get().ok_or(ENOTCONN)?.bytes(self.family))
    }
    fn send(&self, f: &File, buf: &mut Buf, mut m: Message) -> Res {
        if let Some(t) = self.wire() {
            return t.send(f, buf, &m, self.options.timeout(21));
        }
        let Some(c) = self.conn() else {
            return Err(if m.flags & MSG_NOSIGNAL == 0 { crate::fs::pipe::broken_pipe() } else { EPIPE });
        };
        m.files = Default::default();
        c.send(f, buf, &mut m, self.options.timeout(21))
    }
    fn recv(&self, f: &File, buf: &mut Buf, flags: u32) -> Res<Received> {
        if let Some(t) = self.wire() {
            return t.recv(f, buf, flags, self.options.timeout(20));
        }
        let c = self.conn().ok_or(ENOTCONN)?;
        let mut r = c.recv(f, buf, flags, self.options.timeout(20))?;
        r.peer = None;
        Ok(r)
    }
    fn shutdown(&self, how: u32) -> Res {
        if let Some(t) = self.wire() {
            t.shutdown(how)?;
            return Ok(0);
        }
        self.conn().ok_or(ENOTCONN)?.shutdown(how);
        Ok(0)
    }
    fn options(&self) -> &Options {
        &self.options
    }
    fn option_set(&self) {
        if let Some(t) = self.wire() {
            t.changed();
        }
    }
    fn error(&self) -> i32 {
        match self.wire() {
            Some(t) => t.error(),
            None => self.err.replace(0),
        }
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
            Role::Here(c) => c.poll(),
            Role::Wire(t) => t.poll(),
        }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.changed);
        if let Some(c) = self.conn() {
            c.queues(add);
        }
        if let Some(t) = self.wire() {
            add(&t.can_read);
            add(&t.can_write);
        }
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        match cmd {
            0x541b | 0x5411 => {
                let n = match (self.wire(), self.conn()) {
                    (Some(t), _) if cmd == 0x541b => t.waiting(),
                    (Some(t), _) => t.unsent(),
                    (_, Some(c)) if cmd == 0x541b => c.waiting(),
                    (_, Some(c)) => c.unsent(),
                    _ => 0,
                };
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
            Role::Here(c) => c.close(),
            Role::Wire(t) => t.close(),
            Role::Listening { waiting, .. } => {
                for w in waiting {
                    if let Some(t) = w.wire() {
                        t.abort();
                    }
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

/// The socket that takes calls to this address in a cell. Those from other
/// machines are for the sockets outside of cells only.
pub fn listener(to: &Addr, cell: u16) -> Option<Arc<Tcp>> {
    let live: Vec<Arc<Tcp>> = TCP.lock().iter().filter_map(|w| w.upgrade()).collect();
    live.into_iter().find(|t| t.cell == cell && t.listening() && t.here.get().takes(to, t.only6()))
}
/// Who takes calls at the first address of a network that the caller is in, and by
/// which of its addresses the caller comes there.
fn at_door(to: &Addr) -> Option<(Arc<Tcp>, Ip)> {
    let me = cell::addresses()?.into_iter().find(|a| cell::door(a) == to.ip)?;
    let owner = cell::owner();
    let live: Vec<Arc<Tcp>> = TCP.lock().iter().filter_map(|w| w.upgrade()).collect();
    live.into_iter().find(|t| t.cell == 0 && t.offers.get().is_some() && t.offers.get() == owner && t.listening() && t.here.get().port == to.port).map(|t| (t, me))
}
/// The name of a card, as an option holds it.
fn name_of(v: Vec<u8>) -> String {
    String::from_utf8_lossy(v.split(|b| *b == 0).next().unwrap_or(&[])).into_owned()
}

// ---- UDP ----
struct Datagram {
    from: Addr,
    data: Vec<u8>,
}
/// What may wait in one socket.
const MOST_WAITING: usize = 4 << 20;
pub struct Udp {
    family: u16,
    here: Var<Addr>,
    there: Var<Option<Addr>>,
    bound: Var<bool>,
    inbox: Mutex<VecDeque<Datagram>>,
    err: Var<i32>,
    q: WaitQueue,
    options: Options,
    me: Weak<Udp>,
    cell: u16,
    /// Of one in a cell: the port it has outside, and whom it wrote to. Only they
    /// can answer.
    outside: Var<u16>,
    asked: Mutex<VecDeque<Addr>>,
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
            cell: cell::here(),
            outside: Var::new(0),
            asked: Mutex::new(VecDeque::new()),
        })
    }
    fn only6(&self) -> bool {
        self.options.flag(41, 26)
    }
    fn any_port(live: &[Arc<Udp>]) -> Res<u16> {
        free_port(|p| live.iter().any(|t| t.here.get().port == p || t.outside.get() == p), live.iter().map(|t| t.cell))
    }
    fn take_port(&self, mut a: Addr) -> Res<()> {
        a.allowed()?;
        let mut l = UDP.lock();
        let live: Vec<Arc<Udp>> = l.iter().filter_map(|w| w.upgrade()).collect();
        if a.port == 0 {
            a.port = Self::any_port(&live)?;
            self.outside.set(a.port);
        } else if live.iter().any(|t| t.cell == self.cell && t.here.get().clashes(&a, t.only6(), self.only6()) && !(self.options.flag(1, 2) && t.options.flag(1, 2))) {
            return Err(EADDRINUSE);
        }
        self.here.set(a);
        self.bound.set(true);
        l.push(self.me.clone());
        Ok(())
    }
    /// The socket for a datagram within a cell, or from outside if that is 0:
    /// rather one that is connected to its sender.
    fn find(from: &Addr, to: &Addr, cell: u16) -> Option<Arc<Udp>> {
        let live: Vec<Arc<Udp>> = UDP.lock().iter().filter_map(|w| w.upgrade()).collect();
        let fits = |t: &&Arc<Udp>| t.cell == cell && t.here.get().takes(to, t.only6()) && t.there.get().is_none_or(|p| p == *from);
        live.iter().filter(fits).max_by_key(|t| t.there.get().is_some()).cloned()
    }
    /// The socket in a cell that a datagram from outside answers.
    fn answered(from: &Addr, to: &Addr) -> Option<Arc<Udp>> {
        let live: Vec<Arc<Udp>> = UDP.lock().iter().filter_map(|w| w.upgrade()).collect();
        live.into_iter().find(|t| t.cell != 0 && t.outside.get() == to.port && t.there.get().is_none_or(|p| p == *from) && t.asked.lock().contains(from))
    }
    fn give(&self, d: Datagram) {
        {
            let mut q = self.inbox.lock();
            if q.len() < 4096 && q.iter().map(|x| x.data.len() + 64).sum::<usize>() < MOST_WAITING {
                q.push_back(d);
            }
        }
        self.q.wake();
    }
    /// Through a card. In pieces if need be is not possible yet.
    fn send_out(&self, to: Addr, data: &[u8]) -> Res<()> {
        let card = self.options.get(1, 25).map(name_of);
        let from = self.here.get();
        let r = way_out(&to.ip, (cell::addresses().is_none() && !from.any()).then_some(from.ip), card.as_deref())?;
        if self.cell != 0 {
            if self.outside.get() == 0 {
                let live: Vec<Arc<Udp>> = UDP.lock().iter().filter_map(|w| w.upgrade()).collect();
                self.outside.set(Self::any_port(&live)?);
            }
            let mut a = self.asked.lock();
            if !a.contains(&to) {
                a.push_back(to);
                if a.len() > 256 {
                    a.pop_front();
                }
            }
        }
        let port = if self.cell == 0 { from.port } else { self.outside.get() };
        if r.everybody(&to.ip) && !self.options.flag(1, 6) {
            return Err(EACCES);
        }
        let hops = match (to.is_v4(), wire::multicast(&to.ip)) {
            (true, false) => self.options.number(0, 2).unwrap_or(64),
            (true, true) => self.options.number(0, 33).unwrap_or(1),
            (false, false) => self.options.number(41, 16).unwrap_or(64),
            (false, true) => self.options.number(41, 18).unwrap_or(1),
        };
        let len = 8 + data.len();
        wire::send(&r, &to.ip, wire::UDP, hops.clamp(1, 255) as u8, len, 6, |b| {
            b[..2].copy_from_slice(&port.to_be_bytes());
            b[2..4].copy_from_slice(&to.port.to_be_bytes());
            b[4..6].copy_from_slice(&(len as u16).to_be_bytes());
            b[8..].copy_from_slice(data);
        })
    }
}
/// A datagram came from outside. False if nobody here wants it.
pub fn udp_input(from: Addr, to: Addr, data: &[u8], p: &Packet) -> bool {
    if p.mine {
        let Some(t) = Udp::find(&from, &to, 0).or_else(|| Udp::answered(&from, &to)) else { return false };
        t.give(Datagram { from, data: data.to_vec() });
        return true;
    }
    let live: Vec<Arc<Udp>> = UDP.lock().iter().filter_map(|w| w.upgrade()).collect();
    for t in live.iter().filter(|t| t.cell == 0 && t.here.get().takes(&to, t.only6()) && t.there.get().is_none_or(|p| p == from)) {
        t.give(Datagram { from, data: data.to_vec() });
    }
    true
}
/// One that we sent did not arrive.
pub fn udp_complaint(here: &Addr, there: &Addr, e: Errno) {
    let live: Vec<Arc<Udp>> = UDP.lock().iter().filter_map(|w| w.upgrade()).collect();
    let port = |t: &Udp| if t.cell == 0 { t.here.get().port } else { t.outside.get() };
    for t in live.iter().filter(|t| t.there.get() == Some(*there) && t.here.get().ip == here.ip && port(t) == here.port) {
        t.err.set(e.0);
        t.q.wake();
    }
}
impl Socket for Udp {
    fn kind(&self) -> (u16, i32, i32) {
        (self.family, DGRAM, 17)
    }
    fn bind(&self, _f: &File, addr: &[u8]) -> Res {
        let a = Addr::parse(addr, self.family)?;
        own(self.cell)?;
        if self.bound.get() {
            return Err(EINVAL);
        }
        if !a.own() {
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
        own(self.cell)?;
        let to = Addr::parse(addr, self.family)?.target();
        let here = self.here.get();
        let own = cell::addresses();
        let ip = match cell::at(&to.ip) {
            Some((_, from)) => from,
            None if to.local() => to.ip,
            None => {
                let r = way_out(&to.ip, (own.is_none() && !here.any()).then_some(here.ip), None)?;
                own.map_or(r.src, |l| l[0])
            }
        };
        if !self.bound.get() {
            self.take_port(Addr { ip, port: 0 })?;
        } else if here.any() || self.there.get().is_some() {
            self.here.set(Addr { ip, port: here.port });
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
            Some(a) => {
                own(self.cell)?;
                Addr::parse(a, self.family)?.target()
            }
            None => self.there.get().ok_or(EDESTADDRREQ)?,
        };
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
        if !to.local() {
            self.send_out(to, &data)?;
            return Ok(n);
        }
        let here = self.here.get();
        // Nobody outside of a network could be answered.
        let (there, me) = cell::at(&to.ip).filter(|_| self.cell != 0).unwrap_or((self.cell, to.ip));
        let from = Addr { port: here.port, ip: if here.any() || there != self.cell { me } else { here.ip } };
        match Udp::find(&from, &to, there) {
            Some(t) => t.give(Datagram { from, data }),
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
        let op = || {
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
        wait::retry_for(f.nonblock() || flags & MSG_DONTWAIT != 0, deadline, |a| a(&self.q), op)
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
/// What programs are told about a network card.
pub struct Card {
    pub index: u32,
    pub name: String,
    pub loopback: bool,
    pub mac: [u8; 6],
    pub mtu: u32,
    /// Addresses, with their prefix as it is written (24 for IPv4).
    pub own: Vec<(Ip, u8)>,
}
impl Card {
    pub fn flags(&self) -> u32 {
        // up, running; loopback, or broadcast and multicast
        if self.loopback { 0x49 } else { 0x1043 }
    }
    pub fn kind(&self) -> u16 {
        if self.loopback { 772 } else { 1 }
    }
}
pub fn cards() -> Vec<Card> {
    let lo = Card { index: 1, name: "lo".into(), loopback: true, mac: [0; 6], mtu: 65536, own: vec![(wire::v4([127, 0, 0, 1]), 8), (Addr::one6(), 128)] };
    if let Some(l) = cell::addresses() {
        let card = |(i, ip): (usize, Ip)| Card { index: i as u32 + 2, name: format!("eth{i}"), loopback: false, mac: [2, 0x42, ip[12], ip[13], ip[14], ip[15]], mtu: 1500, own: vec![(ip, 16)] };
        return core::iter::once(lo).chain(l.into_iter().enumerate().map(card)).collect();
    }
    let out = cell::mine().is_none_or(|c| c.net);
    let more = wire::all().into_iter().filter(|_| out).map(|i| Card {
        index: i.index,
        name: i.name.clone(),
        loopback: false,
        mac: i.mac,
        mtu: i.mtu.get() as u32,
        own: i.own.lock().iter().filter(|o| o.trial.is_none()).map(|o| (o.ip, if wire::is4(&o.ip) { o.prefix - 96 } else { o.prefix })).collect(),
    });
    core::iter::once(lo).chain(more).collect()
}
/// The old way to ask about network cards.
pub fn interface_ioctl(cmd: u32, arg: usize) -> Res {
    use crate::mm::user;
    let mut req = [0u8; 40];
    let all = cards();
    let four = |c: &Card| c.own.iter().find(|a| wire::is4(&a.0)).copied();
    let put_name = |req: &mut [u8], c: &Card| {
        req[..16].fill(0);
        req[..c.name.len()].copy_from_slice(c.name.as_bytes());
    };
    if cmd == 0x8912 {
        // SIOCGIFCONF: those with an IPv4 address
        let [len, _] = user::get::<[i32; 2]>(arg)?;
        let at = user::get::<usize>(arg.wrapping_add(8))?;
        let with: Vec<_> = all.iter().filter_map(|c| Some((c, four(c)?.0))).collect();
        let mut n = 0;
        for (c, ip) in &with {
            if at != 0 {
                if len < n + 40 {
                    break;
                }
                put_name(&mut req, c);
                req[16..18].copy_from_slice(&AF_INET.to_le_bytes());
                req[20..24].copy_from_slice(&ip[12..]);
                user::write(at.wrapping_add(n as usize), &req)?;
            }
            n += 40;
        }
        user::put(arg, n)?;
        return Ok(0);
    }
    if !(0x8910..=0x8942).contains(&cmd) {
        return Err(ENOTTY);
    }
    user::read(arg, &mut req)?;
    let c = if cmd == 0x8910 {
        let want = u32::from_le_bytes(req[16..20].try_into().unwrap());
        all.iter().find(|c| c.index == want)
    } else {
        let name = name_of(req[..16].to_vec());
        all.iter().find(|c| c.name == name)
    };
    let c = c.ok_or(ENODEV)?;
    match cmd {
        0x8910 => put_name(&mut req, c),
        0x8913 => req[16..18].copy_from_slice(&(c.flags() as u16).to_le_bytes()),
        0x8915 | 0x8919 | 0x891b => {
            let (ip, prefix) = four(c).ok_or(EADDRNOTAVAIL)?;
            let ip = u32::from_be_bytes(ip[12..].try_into().unwrap());
            let mask = u32::MAX.checked_shl(32 - prefix as u32).unwrap_or(0);
            let v = match cmd {
                0x891b => mask,
                0x8919 if !c.loopback => ip | !mask,
                _ => ip,
            };
            req[16..18].copy_from_slice(&AF_INET.to_le_bytes());
            req[20..24].copy_from_slice(&v.to_be_bytes());
        }
        0x8921 => req[16..20].copy_from_slice(&c.mtu.to_le_bytes()),
        0x8927 => {
            req[16..18].copy_from_slice(&c.kind().to_le_bytes());
            req[18..24].copy_from_slice(&c.mac);
        }
        0x8933 => req[16..20].copy_from_slice(&c.index.to_le_bytes()),
        _ => return Err(ENOTTY),
    }
    user::write(arg, &req)?;
    Ok(0)
}
