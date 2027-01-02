//! Terminals: the serial console and pseudo terminals (PTYs), with the line
//! editing, signals and job control programs expect.
use crate::cell;
use crate::errno::*;
use crate::fs::file::*;
use crate::fs::pipe::Ring;
use crate::fs::{self, Entry, Inode, Stat};
use crate::mm::user::{self, Buf};
use crate::proc;
use crate::sched;
use crate::signal::{self, Info};
use crate::sync::{Mutex, Var};
use crate::time;
use crate::wait::{self, WaitQueue};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;

#[derive(Clone, Copy)]
#[repr(C)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
}
// input flags
const ISTRIP: u32 = 0o40;
const INLCR: u32 = 0o100;
const IGNCR: u32 = 0o200;
const ICRNL: u32 = 0o400;
const IXON: u32 = 0o2000;
const IUTF8: u32 = 0o40000;
// output flags
const OPOST: u32 = 1;
const ONLCR: u32 = 4;
const OCRNL: u32 = 0o10;
// local flags
const ISIG: u32 = 1;
const ICANON: u32 = 2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const ECHOK: u32 = 0o40;
const ECHONL: u32 = 0o100;
const NOFLSH: u32 = 0o200;
const TOSTOP: u32 = 0o400;
const ECHOCTL: u32 = 0o1000;
const ECHOKE: u32 = 0o4000;
const IEXTEN: u32 = 0o100000;
// places in cc
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VTIME: usize = 5;
const VMIN: usize = 6;
const VSTART: usize = 8;
const VSTOP: usize = 9;
const VSUSP: usize = 10;
const VEOL: usize = 11;
const VREPRINT: usize = 12;
const VWERASE: usize = 14;
const VLNEXT: usize = 15;
const VEOL2: usize = 16;

const DEFAULT: Termios = Termios {
    iflag: ICRNL | IXON,
    oflag: OPOST | ONLCR,
    cflag: 0o277, // 38400 baud, 8 bits, receiver on
    lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN,
    line: 0,
    cc: [3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0, 0, 0],
};
const ROOM: usize = 65536;

struct State {
    t: Termios,
    size: [u16; 4],
    ready: Ring,            // what a read may take
    marks: VecDeque<usize>, // in line mode: lengths of the finished lines
    line: Vec<u8>,          // the line being typed
    literal: bool,
    out: Ring, // for the master of a PTY
    held: bool, // output stopped with ^S
    session: i32,
    side: u16, // the cell of the session's leader: signals reach nobody else then
    group: i32,
    slaves: u32,
    used: bool,
    master: bool,
    locked: bool,
    packet: bool,
}
pub struct Tty {
    number: i32, // of the PTY, -1 for the console
    cell: u16,   // that opened it
    shown: Var<u16>, // the cell with people that it is the terminal of
    s: Mutex<State>,
    can_read: WaitQueue,
    can_write: WaitQueue,
    master: WaitQueue,
    meta: Mutex<Stat>,
}
static CONSOLE: Mutex<Option<Arc<Tty>>> = Mutex::new(None);
static PTYS: Mutex<BTreeMap<i32, Arc<Tty>>> = Mutex::new(BTreeMap::new());

impl Tty {
    fn is_seen(&self) -> bool {
        let here = cell::here();
        here == 0 || self.cell == here || self.shown.get() == here
    }
    fn new(number: i32) -> Arc<Tty> {
        let now = time::real();
        let c = proc::cred();
        let size = match crate::option("term").and_then(|s| s.split_once('x')) {
            Some((c, r)) if number < 0 => [r.parse().unwrap_or(24), c.parse().unwrap_or(80), 0, 0],
            _ if number < 0 => crate::screen::size().map_or([24, 80, 0, 0], |(c, r)| [r, c, 0, 0]),
            _ => [0; 4],
        };
        Arc::new(Tty {
            number,
            cell: cell::here(),
            shown: Var::new(0),
            s: Mutex::new(State {
                t: DEFAULT,
                size,
                ready: Ring::new(),
                marks: VecDeque::new(),
                line: Vec::new(),
                literal: false,
                out: Ring::new(),
                held: false,
                session: 0,
                side: 0,
                group: 0,
                slaves: 0,
                used: false,
                master: true,
                locked: number >= 0,
                packet: false,
            }),
            can_read: WaitQueue::new(),
            can_write: WaitQueue::new(),
            master: WaitQueue::new(),
            meta: Mutex::new(Stat {
                dev: 24,
                ino: 3 + number.max(0) as u64,
                mode: fs::S_IFCHR | 0o620,
                nlink: 1,
                uid: c.fsuid,
                gid: 5,
                rdev: 136 << 8 | number.max(0) as u64,
                atime: now,
                mtime: now,
                ctime: now,
                ..Default::default()
            }),
        })
    }
    pub fn device(&self) -> u64 {
        if self.number < 0 {
            5 << 8 | 1
        } else {
            136 << 8 | self.number as u64
        }
    }
    pub fn group(&self) -> i32 {
        self.s.lock().group
    }
    /// Sends output on its way, with the usual newline treatment.
    fn emit(&self, s: &mut State, b: &[u8]) {
        let mut put = |x: &[u8]| {
            if self.number < 0 {
                x.iter().for_each(|c| crate::print::put(*c));
                crate::print::flush();
            } else if s.master {
                s.out.push(x);
            }
        };
        if s.t.oflag & OPOST == 0 {
            put(b);
            return;
        }
        let mut from = 0;
        for (i, c) in b.iter().enumerate() {
            let special: &[u8] = match c {
                b'\n' if s.t.oflag & ONLCR != 0 => b"\r\n",
                b'\r' if s.t.oflag & OCRNL != 0 => b"\n",
                _ => continue,
            };
            put(&b[from..i]);
            put(special);
            from = i + 1;
        }
        put(&b[from..]);
    }
    fn echo(&self, s: &mut State, c: u8) {
        if s.t.lflag & ECHO == 0 {
            if c == b'\n' && s.t.lflag & ECHONL != 0 {
                self.emit(s, b"\n");
            }
            return;
        }
        if s.t.lflag & ECHOCTL != 0 && (c < 32 && c != b'\n' && c != b'\t' || c == 127) {
            self.emit(s, &[b'^', c ^ 64]);
        } else {
            self.emit(s, &[c]);
        }
    }
    fn erase(&self, s: &mut State) -> bool {
        let Some(mut c) = s.line.pop() else { return false };
        if s.t.iflag & IUTF8 != 0 {
            while c & 0xc0 == 0x80 {
                match s.line.pop() {
                    Some(x) => c = x,
                    None => break,
                }
            }
        }
        if s.t.lflag & (ECHO | ECHOE) == ECHO | ECHOE {
            let n = if c < 32 && s.t.lflag & ECHOCTL != 0 { 2 } else { 1 };
            for _ in 0..n {
                self.emit(s, b"\x08 \x08");
            }
        }
        true
    }
    /// The session's leader is in a cell from now on.
    pub fn moves_to(&self, cell: u16, people: bool) {
        self.s.lock().side = cell;
        if people {
            self.shown.set(cell);
        }
    }
    /// A key press arrives, from the outside or (`by`) from a program in a cell.
    fn input(&self, bytes: &[u8], by: u16) {
        let mut signals = Vec::new();
        let side;
        {
            let mut g = self.s.lock();
            let s = &mut *g;
            side = if by != 0 { by } else { s.side };
            for &c in bytes {
                self.key(s, c, &mut signals);
            }
        }
        for (g, n) in signals {
            signal::to_group(g, Info::kernel(n), side);
        }
        self.can_read.wake();
        self.master.wake();
    }
    fn key(&self, s: &mut State, mut c: u8, signals: &mut Vec<(i32, i32)>) {
        let t = s.t;
        if t.iflag & ISTRIP != 0 {
            c &= 0x7f;
        }
        let literal = core::mem::take(&mut s.literal);
        if !literal {
            if c == b'\r' {
                if t.iflag & IGNCR != 0 {
                    return;
                }
                if t.iflag & ICRNL != 0 {
                    c = b'\n';
                }
            } else if c == b'\n' && t.iflag & INLCR != 0 {
                c = b'\r';
            }
        }
        let is = |i: usize| t.cc[i] != 0 && t.cc[i] == c;
        if !literal {
            if t.iflag & IXON != 0 {
                if is(VSTOP) {
                    s.held = true;
                    return;
                }
                if is(VSTART) {
                    s.held = false;
                    self.can_write.wake();
                    return;
                }
            }
            if t.lflag & ISIG != 0 {
                let sig = if is(VINTR) {
                    signal::SIGINT
                } else if is(VQUIT) {
                    signal::SIGQUIT
                } else if is(VSUSP) {
                    signal::SIGTSTP
                } else {
                    0
                };
                if sig != 0 {
                    if t.lflag & NOFLSH == 0 {
                        s.line.clear();
                        s.ready.clear();
                        s.marks.clear();
                        s.out.clear();
                    }
                    self.echo(s, c);
                    if s.group > 0 {
                        signals.push((s.group, sig));
                    }
                    return;
                }
            }
            if t.lflag & ICANON != 0 {
                let ext = t.lflag & IEXTEN != 0;
                if is(VERASE) || c == 8 && t.cc[VERASE] == 127 {
                    self.erase(s);
                    return;
                }
                if ext && is(VWERASE) {
                    while s.line.last().is_some_and(|c| *c == b' ') && self.erase(s) {}
                    while s.line.last().is_some_and(|c| *c != b' ') && self.erase(s) {}
                    return;
                }
                if is(VKILL) {
                    while self.erase(s) {}
                    return;
                }
                if ext && is(VLNEXT) {
                    s.literal = true;
                    return;
                }
                if ext && is(VREPRINT) {
                    self.emit(s, b"^R\n");
                    let l = s.line.clone();
                    self.emit(s, &l);
                    return;
                }
                if is(VEOF) {
                    let l = core::mem::take(&mut s.line);
                    s.ready.push(&l);
                    s.marks.push_back(l.len());
                    return;
                }
                if c == b'\n' || is(VEOL) || ext && is(VEOL2) {
                    self.echo(s, c);
                    let mut l = core::mem::take(&mut s.line);
                    l.push(c);
                    s.ready.push(&l);
                    s.marks.push_back(l.len());
                    return;
                }
            }
        }
        if t.lflag & ICANON != 0 {
            if s.line.len() < 4095 {
                self.echo(s, c);
                s.line.push(c);
            }
        } else if s.ready.len() < ROOM {
            if t.lflag & ECHO != 0 {
                self.echo(s, c);
            }
            s.ready.push(&[c]);
        }
    }
    /// May this process use the terminal now? `sig` is what it gets if not.
    fn foreground(&self, sig: i32) -> Res<()> {
        let t = sched::current();
        let p = &t.proc;
        let mine = p.tty.lock().as_ref().is_some_and(|x| core::ptr::eq(&**x, self));
        let g = self.s.lock().group;
        if !mine || g == 0 || g == p.pgid.get() {
            return Ok(());
        }
        let b = signal::bit(sig);
        let h = t.hand.lock().clone();
        let off = t.sig.lock().mask & b != 0 || h.lock().get(sig).handler == 1;
        if off {
            return if sig == signal::SIGTTIN { Err(EIO) } else { Ok(()) };
        }
        let held = proc::every().iter().any(|m| {
            m.pgid.get() == p.pgid.get()
                && m.parent.lock().upgrade().is_some_and(|q| q.pgid.get() != p.pgid.get() && q.sid.get() == p.sid.get())
        });
        if !held {
            return Err(EIO);
        }
        signal::to_group(p.pgid.get(), Info::kernel(sig), cell::here());
        Err(ERESTART)
    }
    fn set_termios(&self, t: Termios, flush: bool) {
        let mut g = self.s.lock();
        let s = &mut *g;
        if flush {
            s.ready.clear();
            s.marks.clear();
            s.line.clear();
        }
        if (s.t.lflag ^ t.lflag) & ICANON != 0 {
            let l = core::mem::take(&mut s.line);
            s.ready.push(&l);
            s.marks.clear();
            if t.lflag & ICANON != 0 && s.ready.len() > 0 {
                let n = s.ready.len();
                s.marks.push_back(n);
            }
        }
        s.t = t;
        if t.iflag & IXON == 0 {
            s.held = false;
        }
        drop(g);
        self.can_read.wake();
        self.can_write.wake();
    }
    fn resize(&self, w: [u16; 4]) {
        let here = cell::here();
        let (g, side) = {
            let mut s = self.s.lock();
            if s.size == w {
                return;
            }
            s.size = w;
            (s.group, if here != 0 { here } else { s.side })
        };
        if g > 0 {
            signal::to_group(g, Info::kernel(signal::SIGWINCH), side);
        }
    }
    /// Makes this the controlling terminal of the caller's session.
    fn adopt(self: &Arc<Self>, force: bool) -> Res<()> {
        let p = &sched::current().proc;
        if p.sid.get() != p.pid {
            return Err(EPERM);
        }
        if let Some(t) = &*p.tty.lock() {
            return if Arc::ptr_eq(t, self) { Ok(()) } else { Err(EPERM) };
        }
        let old = self.s.lock().session;
        if old != 0 && old != p.sid.get() {
            if !force || !proc::cred().has(proc::cap::SYS_ADMIN) {
                return Err(EPERM);
            }
            for q in proc::every() {
                if q.sid.get() == old {
                    q.tty.lock().take();
                }
            }
        }
        {
            let mut s = self.s.lock();
            s.session = p.sid.get();
            s.side = p.cell_id();
            s.group = p.pgid.get();
        }
        *p.tty.lock() = Some(self.clone());
        Ok(())
    }
    /// The leader of the session that owned this terminal has ended.
    pub fn session_ends(&self, sid: i32) {
        let (g, side) = {
            let mut s = self.s.lock();
            if s.session != sid {
                return;
            }
            s.session = 0;
            (core::mem::take(&mut s.group), core::mem::take(&mut s.side))
        };
        if g > 0 {
            signal::to_group(g, Info::kernel(signal::SIGHUP), side);
            signal::to_group(g, Info::kernel(signal::SIGCONT), side);
        }
        for p in proc::every() {
            if p.sid.get() == sid {
                p.tty.lock().take();
            }
        }
    }
    fn hang_up(&self) {
        let (sid, g, side) = {
            let mut s = self.s.lock();
            s.master = false;
            (s.session, s.group, s.side)
        };
        if sid > 0 {
            if let Some(p) = proc::any_process(sid) {
                signal::to_process(&p, Info::kernel(signal::SIGHUP));
                signal::to_process(&p, Info::kernel(signal::SIGCONT));
            }
            if g > 0 && g != sid {
                signal::to_group(g, Info::kernel(signal::SIGHUP), side);
                signal::to_group(g, Info::kernel(signal::SIGCONT), side);
            }
        }
        self.can_read.wake();
        self.can_write.wake();
    }
    fn ioctl(self: &Arc<Self>, cmd: u32, arg: usize, master: bool) -> Res {
        match cmd {
            0x5401 => {
                let t = self.s.lock().t;
                user::write(arg, unsafe { core::slice::from_raw_parts(&t as *const _ as *const u8, 36) })?;
            }
            0x802c_542a => {
                let t = self.s.lock().t;
                user::write(arg, unsafe { core::slice::from_raw_parts(&t as *const _ as *const u8, 36) })?;
                user::put(arg.wrapping_add(36), [38400u32; 2])?;
            }
            0x5402..=0x5404 | 0x402c_542b..=0x402c_542d => {
                let mut t = DEFAULT;
                user::read(arg, unsafe { core::slice::from_raw_parts_mut(&mut t as *mut _ as *mut u8, 36) })?;
                if !master {
                    self.foreground(signal::SIGTTOU)?;
                }
                self.set_termios(t, cmd & 0xf == 4 || cmd == 0x402c_542d);
            }
            0x5409 | 0x540c | 0x540d | 0x5425 | 0x5427 | 0x5428 => {} // break, exclusive
            0x540a => {
                self.s.lock().held = arg == 0;
                self.can_write.wake();
            }
            0x540b => {
                let mut s = self.s.lock();
                if arg == 0 || arg == 2 {
                    s.ready.clear();
                    s.marks.clear();
                    s.line.clear();
                }
                if arg == 1 || arg == 2 {
                    s.out.clear();
                }
            }
            0x540e => self.adopt(arg == 1)?,
            0x540f => {
                let s = self.s.lock();
                let mine = sched::current().proc.tty.lock().as_ref().is_some_and(|t| Arc::ptr_eq(t, self));
                if !mine && !master {
                    return Err(ENOTTY);
                }
                let g = s.group;
                drop(s);
                let seen = proc::all().iter().any(|p| p.pgid.get() == g);
                user::put(arg, if seen || cell::here() == 0 { cell::seen(g) } else { 0 })?;
            }
            0x5410 => {
                let g = cell::meant(user::get(arg)?);
                let p = &sched::current().proc;
                let mine = p.tty.lock().as_ref().is_some_and(|t| Arc::ptr_eq(t, self));
                if !mine && !master {
                    return Err(ENOTTY);
                }
                if g < 0 {
                    return Err(EINVAL);
                }
                self.foreground(signal::SIGTTOU)?;
                let sid = self.s.lock().session;
                if !proc::all().iter().any(|q| q.pgid.get() == g && q.sid.get() == sid) {
                    return Err(EPERM);
                }
                self.s.lock().group = g;
            }
            0x5411 => user::put(arg, 0i32)?,
            // Whoever has a terminal in common with others could type for them.
            0x5412 if cell::here() != 0 || !proc::cred().has(proc::cap::SYS_ADMIN) => return Err(EPERM),
            0x5412 => {
                let c: u8 = user::get(arg)?;
                self.input(&[c], 0);
            }
            0x5413 => {
                let w = self.s.lock().size;
                user::put(arg, w)?;
            }
            0x5414 => self.resize(user::get(arg)?),
            0x541b => {
                let s = self.s.lock();
                let n = if master {
                    s.out.len()
                } else if s.t.lflag & ICANON != 0 {
                    s.marks.front().copied().unwrap_or(0)
                } else {
                    s.ready.len()
                };
                drop(s);
                user::put(arg, n as i32)?;
            }
            0x5422 => {
                let p = &sched::current().proc;
                let t = p.tty.lock().take();
                if let Some(t) = t {
                    if p.sid.get() == p.pid {
                        t.session_ends(p.pid);
                    }
                }
            }
            0x5423 => user::put(arg, 0i32)?,
            0x5424 => {}
            0x5429 => {
                let sid = self.s.lock().session;
                if sid == 0 {
                    return Err(ENOTTY);
                }
                user::put(arg, cell::seen(sid))?;
            }
            _ if self.number < 0 => return Err(ENOTTY),
            0x5420 if master => self.s.lock().packet = user::get::<i32>(arg)? != 0,
            0x8004_5430 if master => user::put(arg, self.number)?,
            0x4004_5431 if master => self.s.lock().locked = user::get::<i32>(arg)? != 0,
            0x8004_5439 if master => {
                let l = self.s.lock().locked as i32;
                user::put(arg, l)?;
            }
            0x5441 if master => {
                let p = sched::current().place();
                let d = fs::follow(&p, p.root.clone(), format!("/dev/pts/{}", self.number).as_bytes(), true)?.get()?;
                let f = File::open(&d, arg as u32 & !O_CLOEXEC)?;
                return Ok(sched::current().files().lock().add(f, 0, arg as u32 & O_CLOEXEC != 0)? as usize);
            }
            _ => return Err(ENOTTY),
        }
        Ok(0)
    }
}
/// Was the last key one of this computer's own? At first: is there no serial line?
static HERE: crate::sync::Var<Option<bool>> = crate::sync::Var::new(None);
pub fn at_screen() -> bool {
    HERE.get().unwrap_or(!crate::arch::has_serial())
}
/// A byte from the serial line.
pub fn serial_input(b: u8) {
    HERE.set(Some(false));
    console_input(b);
}
pub fn key_input(b: &[u8]) {
    HERE.set(Some(true));
    b.iter().for_each(|b| console_input(*b));
}
pub fn console_input(b: u8) {
    let _all = crate::mm::frame::no_charge();
    let c = CONSOLE.lock().clone();
    if let Some(c) = c {
        c.input(&[b], 0);
    }
}

pub struct Slave(Arc<Tty>);
pub struct Master(Arc<Tty>);

fn slave(t: Arc<Tty>, flags: u32) -> Res<Arc<dyn Ops>> {
    {
        let mut s = t.s.lock();
        if t.number >= 0 && (s.locked || !s.master) {
            return Err(EIO);
        }
        s.slaves += 1;
        s.used = true;
    }
    if flags & O_NOCTTY == 0 && t.s.lock().session == 0 && sched::try_current().is_some() {
        let _ = t.adopt(false);
    }
    t.master.wake();
    Ok(Arc::new(Slave(t)))
}
pub fn open_console(flags: u32) -> Res<Arc<dyn Ops>> {
    let t = CONSOLE.lock().get_or_insert_with(|| Tty::new(-1)).clone();
    slave(t, flags)
}
/// /dev/tty: the terminal of the caller's session.
pub fn open_own(flags: u32) -> Res<Arc<dyn Ops>> {
    let t = sched::current().proc.tty.lock().clone().ok_or(ENXIO)?;
    slave(t, flags | O_NOCTTY)
}
pub fn open_ptmx() -> Res<Arc<dyn Ops>> {
    let mut l = PTYS.lock();
    let here = cell::here();
    if here != 0 && (l.len() >= 3072 || l.values().filter(|t| t.cell == here).count() >= 256) {
        return Err(ENOSPC);
    }
    let n = (0..4096).find(|n| !l.contains_key(n)).ok_or(ENOSPC)?;
    let t = Tty::new(n);
    l.insert(n, t.clone());
    Ok(Arc::new(Master(t)))
}

impl Ops for Slave {
    fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        let t = &self.0;
        t.foreground(signal::SIGTTIN)?;
        if buf.left() == 0 {
            return Ok(0);
        }
        let (min, limit) = {
            let c = t.s.lock().t;
            if c.lflag & ICANON != 0 {
                (1, None)
            } else {
                (c.cc[VMIN] as usize, (c.cc[VTIME] > 0).then_some(c.cc[VTIME] as u64 * 100_000_000))
            }
        };
        let op = || {
            let mut g = t.s.lock();
            let s = &mut *g;
            if s.t.lflag & ICANON != 0 {
                if let Some(n) = s.marks.front().copied() {
                    let k = s.ready.drain_some(buf, n, false)?;
                    if k == n {
                        s.marks.pop_front();
                    } else {
                        s.marks[0] -= k;
                    }
                    return Ok(k);
                }
            } else if s.ready.len() >= min.clamp(1, buf.left()) || min > 1 && limit.is_some() && s.ready.len() > 0 {
                return s.ready.drain(buf, false);
            } else if min == 0 && limit.is_none() {
                return Ok(0);
            }
            if !s.master {
                return Ok(0);
            }
            Err(EAGAIN)
        };
        let deadline = limit.filter(|_| min == 0).map(time::deadline);
        match wait::retry_for(f.nonblock(), deadline, |a| a(&t.can_read), op) {
            Err(EAGAIN) if !f.nonblock() => Ok(0), // the time is over
            r => r,
        }
    }
    fn write(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        let t = &self.0;
        if t.s.lock().t.lflag & TOSTOP != 0 {
            t.foreground(signal::SIGTTOU)?;
        }
        let mut done = 0;
        let mut tmp = [0u8; 1024];
        while buf.left() > 0 {
            let r = wait::retry(f.nonblock(), |a| a(&t.can_write), || {
                let s = t.s.lock();
                if !s.master {
                    return Err(EIO);
                }
                if s.held || s.out.len() >= ROOM {
                    return Err(EAGAIN);
                }
                Ok(())
            });
            if let Err(e) = r {
                return if done > 0 { Ok(done) } else { Err(e) };
            }
            let n = buf.take(&mut tmp)?;
            t.emit(&mut t.s.lock(), &tmp[..n]);
            t.master.wake();
            done += n;
        }
        Ok(done)
    }
    fn poll(&self, _: &File) -> u32 {
        let s = self.0.s.lock();
        let mut e = 0;
        if if s.t.lflag & ICANON != 0 { !s.marks.is_empty() } else { s.ready.len() >= (s.t.cc[VMIN] as usize).max(1) } {
            e |= POLLIN | POLLRDNORM;
        }
        if s.out.len() < ROOM && !s.held {
            e |= POLLOUT | POLLWRNORM;
        }
        if !s.master {
            e |= POLLIN | POLLOUT | POLLHUP | POLLERR;
        }
        e
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.0.can_read);
        add(&self.0.can_write);
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        self.0.ioctl(cmd, arg, false)
    }
    fn close(&self, _: &File) {
        self.0.s.lock().slaves -= 1;
        self.0.master.wake();
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
impl Ops for Master {
    fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        let t = &self.0;
        let mut mark = 0; // in packet mode a zero goes first
        let n = wait::retry(f.nonblock(), |a| a(&t.master), || {
            let mut s = t.s.lock();
            if s.out.len() > 0 {
                if s.packet && mark == 0 {
                    mark = buf.put(&[0])?;
                }
                return Ok(mark + s.out.drain(buf, false)?);
            }
            if s.used && s.slaves == 0 {
                return Err(EIO);
            }
            Err(EAGAIN)
        })?;
        t.can_write.wake();
        Ok(n)
    }
    fn write(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        let t = &self.0;
        let mut done = 0;
        let mut tmp = [0u8; 1024];
        while buf.left() > 0 {
            let r = wait::retry(f.nonblock(), |a| a(&t.master), || {
                let s = t.s.lock();
                if s.ready.len() >= ROOM {
                    return Err(EAGAIN);
                }
                Ok(())
            });
            if let Err(e) = r {
                return if done > 0 { Ok(done) } else { Err(e) };
            }
            let n = buf.take(&mut tmp)?;
            t.input(&tmp[..n], cell::here());
            done += n;
        }
        Ok(done)
    }
    fn poll(&self, _: &File) -> u32 {
        let s = self.0.s.lock();
        let mut e = 0;
        if s.out.len() > 0 {
            e |= POLLIN | POLLRDNORM;
        }
        if s.ready.len() < ROOM {
            e |= POLLOUT | POLLWRNORM;
        }
        if s.used && s.slaves == 0 {
            e |= POLLHUP;
        }
        e
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.0.master);
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        self.0.ioctl(cmd, arg, true)
    }
    fn close(&self, _: &File) {
        PTYS.lock().remove(&self.0.number);
        self.0.hang_up();
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}

/// The folder /dev/pts. In a cell: only with what was opened there.
pub struct PtsFolder;
struct PtsNode(Arc<Tty>);
impl Inode for PtsFolder {
    fn stat(&self) -> Stat {
        Stat { dev: 24, ino: 1, mode: fs::S_IFDIR | 0o755, nlink: 2, ..Default::default() }
    }
    fn lookup(&self, name: &[u8]) -> Res<Arc<dyn Inode>> {
        let n: i32 = core::str::from_utf8(name).ok().and_then(|s| s.parse().ok()).ok_or(ENOENT)?;
        let t = PTYS.lock().get(&n).filter(|t| t.is_seen()).cloned().ok_or(ENOENT)?;
        Ok(Arc::new(PtsNode(t)))
    }
    fn list(&self) -> Res<Vec<Entry>> {
        Ok(PTYS.lock().iter().filter(|(_, t)| t.is_seen()).map(|(n, _)| Entry { name: format!("{}", n).into_bytes(), ino: 3 + *n as u64, mode: fs::S_IFCHR }).collect())
    }
    fn changing(&self) -> bool {
        true
    }
    fn fs_type(&self) -> u32 {
        0x1cd1
    }
}
impl Inode for PtsNode {
    fn stat(&self) -> Stat {
        *self.0.meta.lock()
    }
    fn set_attr(&self, a: fs::Attr) -> Res<()> {
        let mut m = self.0.meta.lock();
        if let Some(x) = a.mode {
            m.mode = fs::S_IFCHR | x & 0o7777;
        }
        m.uid = a.uid.unwrap_or(m.uid);
        m.gid = a.gid.unwrap_or(m.gid);
        Ok(())
    }
    fn open(&self, flags: u32) -> Res<Option<Arc<dyn Ops>>> {
        slave(self.0.clone(), flags).map(Some)
    }
    fn fs_type(&self) -> u32 {
        0x1cd1
    }
}
