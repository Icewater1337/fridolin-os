//! Disks: a common face for all kinds, and the virtual one.
//!
//! A disk is a row of blocks of 4 KB. Requests are answered in any order, and
//! what was written is safe only after a flush that was asked for after the
//! write was answered.
use super::parts;
use super::sealed::Sealed;
use super::pci::{r32, Interrupt};
use super::virtio::{Piece, Place, Queue, Virtio};
use crate::errno::*;
use crate::fs::file::{File, Ops};
use crate::mm::frame::Frame;
use crate::mm::user::{self, Buf};
use crate::mm::PAGE;
use crate::sync::{Mutex, Var};
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op {
    Read,
    Write,
    Flush,
    /// So many blocks are free now: the disk need not keep them.
    Forget(u64),
}
pub struct Request {
    pub op: Op,
    pub block: u64,
    pub pages: Vec<Frame>,
    pub done: Arc<dyn Done>,
}
/// Whoever waits for a request. Called from the interrupt.
pub trait Done: Send + Sync {
    fn done(&self, r: &Request, ok: bool);
}
pub trait Disk: Send + Sync {
    fn blocks(&self) -> u64;
    /// The most pages one request can have.
    fn longest(&self) -> usize;
    fn send(&self, r: Request);
    /// The unit in which partitions are counted.
    fn sector(&self) -> usize {
        512
    }
    /// Looks for answers without an interrupt, while the kernel starts or breaks.
    fn poll(&self);
}

/// Waits for a number of requests together.
pub struct Group {
    left: Var<usize>,
    bad: Var<bool>,
    queue: WaitQueue,
}
impl Group {
    pub fn new() -> Arc<Group> {
        Arc::new(Group { left: Var::new(0), bad: Var::new(false), queue: WaitQueue::new() })
    }
    pub fn send(self: &Arc<Self>, d: &dyn Disk, op: Op, block: u64, pages: Vec<Frame>) {
        self.left.set(self.left.get() + pages.len().max(1));
        d.send(Request { op, block, pages, done: self.clone() });
    }
    /// Until no more than `n` pages are under way.
    pub fn wait(&self, n: usize) -> Res<()> {
        wait::surely(&self.queue, || self.left.get() <= n);
        if self.bad.get() {
            Err(EIO)
        } else {
            Ok(())
        }
    }
}
impl Done for Group {
    fn done(&self, r: &Request, ok: bool) {
        self.left.set(self.left.get() - r.pages.len().max(1));
        if !ok {
            self.bad.set(true);
        }
        self.queue.wake();
    }
}

/// Reads while nobody can sleep yet, or no more.
pub fn read_now(d: &dyn Disk, block: u64, pages: Vec<Frame>) -> bool {
    now(d, Op::Read, block, pages)
}
fn now(d: &dyn Disk, op: Op, block: u64, pages: Vec<Frame>) -> bool {
    struct Answer(Var<Option<bool>>);
    impl Done for Answer {
        fn done(&self, _: &Request, ok: bool) {
            self.0.set(Some(ok));
        }
    }
    let a = Arc::new(Answer(Var::new(None)));
    d.send(Request { op, block, pages, done: a.clone() });
    let end = crate::time::now() + 10_000_000_000;
    while a.0.get().is_none() && crate::time::now() < end {
        d.poll();
        core::hint::spin_loop();
    }
    a.0.get() == Some(true)
}
/// The kernel broke: its last words go to the disk, where the next start finds them.
/// The layout: "FOSCRASH", the length of the text, its checksum, the text.
pub fn keep_words() -> bool {
    const AT: u64 = 16;
    const PAGES: usize = 8;
    let Some(d) = ours("state") else { return false };
    let text = crate::print::kept(PAGES * PAGE - 16);
    let mut b = Vec::with_capacity(PAGES * PAGE);
    b.extend_from_slice(b"FOSCRASH");
    b.extend_from_slice(&(text.len() as u32).to_le_bytes());
    b.extend_from_slice(&crate::arch::crc32c(0, &text).to_le_bytes());
    b.extend_from_slice(&text);
    b.resize(PAGES * PAGE, 0);
    // One by one: they need not lie in a row, and no list has to be made.
    b.chunks_exact(PAGE).enumerate().all(|(i, c)| {
        let f = Frame::spare();
        unsafe { core::ptr::copy_nonoverlapping(c.as_ptr(), f.ptr(), PAGE) };
        now(&*d, Op::Write, AT + i as u64, vec![f])
    }) && now(&*d, Op::Flush, 0, Vec::new())
}
/// A few bytes from anywhere on a disk.
pub fn bytes_now(d: &Arc<dyn Disk>, at: u64, len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    let mut at = at;
    while out.len() < len {
        let f = Frame::zeroed()?;
        let ok = if crate::sched::may_sleep() {
            let g = Group::new();
            g.send(&**d, Op::Read, at / PAGE as u64, vec![f.clone()]);
            g.wait(0).is_ok()
        } else {
            read_now(&**d, at / PAGE as u64, vec![f.clone()])
        };
        if !ok {
            return None;
        }
        let skip = (at % PAGE as u64) as usize;
        let n = (PAGE - skip).min(len - out.len());
        out.extend_from_slice(unsafe { core::slice::from_raw_parts(f.ptr().add(skip), n) });
        at += n as u64;
    }
    Some(out)
}

struct Whole {
    name: String,
    disk: Arc<dyn Disk>,
    parts: Vec<parts::Found>,
    home: bool, // we were started from it
    under: Option<Arc<dyn Disk>>, // it is what is behind the encryption of that one
    locks: u64,                   // the blocks there that are not encrypted
}
static DISKS: Mutex<Vec<Whole>> = Mutex::new(Vec::new());
/// A disk or a partition, with its name and number among the devices, and what it
/// is to us if it is on the disk that we were started from.
pub struct Known {
    pub name: String,
    pub disk: Arc<dyn Disk>,
    pub minor: u64,
    pub ours: &'static str,
}
pub fn all() -> Vec<Known> {
    let mut out = Vec::new();
    for (i, d) in DISKS.lock().iter().enumerate() {
        let first = 16 * i as u64;
        if d.name.is_empty() {
            continue;
        }
        out.push(Known { name: d.name.clone(), disk: d.disk.clone(), minor: first, ours: "" });
        out.extend(d.parts.iter().map(|p| Known { name: parts::name(&d.name, p.number), disk: p.part.clone(), minor: first + p.number as u64, ours: if d.home { p.name } else { "" } }));
    }
    out
}
pub fn get(minor: u64) -> Option<Known> {
    all().into_iter().find(|k| k.minor == minor)
}
/// A partition of the disk that we were started from.
pub fn ours(name: &str) -> Option<Arc<dyn Disk>> {
    all().into_iter().find(|k| k.ours == name).map(|k| k.disk)
}
fn bottom(d: &Arc<dyn Disk>) -> Arc<dyn Disk> {
    let u = DISKS.lock().iter().find(|w| Arc::ptr_eq(&w.disk, d)).and_then(|w| w.under.clone());
    u.unwrap_or_else(|| d.clone())
}
/// If a disk is encrypted and open: how many blocks before that can still be written.
pub fn locks(d: &Arc<dyn Disk>) -> Option<u64> {
    DISKS.lock().iter().find(|w| w.under.as_ref().is_some_and(|u| Arc::ptr_eq(u, d))).map(|w| w.locks)
}
/// Makes what is encrypted on a disk, from block `first` on, a disk of its own.
pub fn unlock(name: &str, d: Arc<dyn Disk>, first: u64, key: &[u8; 64]) -> Res<()> {
    if locks(&d).is_some() {
        return Err(EBUSY);
    }
    let clear = Sealed::new(d.clone(), first, key).ok_or(EOPNOTSUPP)?;
    let new = Whole { name: format!("{}-clear", name), disk: clear, parts: Vec::new(), home: false, under: Some(d), locks: first };
    let mut l = DISKS.lock();
    // The numbers of those after it must not change.
    match l.iter().position(|w| w.name == new.name || w.name.is_empty()) {
        Some(i) => l[i] = new,
        None => l.push(new),
    }
    Ok(())
}
/// The opposite: the disk is as before.
pub fn lock(d: &Arc<dyn Disk>) {
    if let Some(w) = DISKS.lock().iter_mut().find(|w| w.under.as_ref().is_some_and(|u| Arc::ptr_eq(u, d))) {
        (w.under, w.name) = (None, String::new());
    }
}
/// Are these the same, or is one a part of the other?
pub fn touch(a: &Arc<dyn Disk>, b: &Arc<dyn Disk>) -> bool {
    let (a, b) = (&bottom(a), &bottom(b));
    Arc::ptr_eq(a, b) || DISKS.lock().iter().any(|d| {
        let part = |x| d.parts.iter().any(|p| Arc::ptr_eq(&p.part, x));
        Arc::ptr_eq(&d.disk, a) && part(b) || Arc::ptr_eq(&d.disk, b) && part(a)
    })
}
/// Looks at the partitions again, when none is in use.
pub fn look_again(minor: u64) -> Res<()> {
    let i = minor as usize / 16;
    let d = DISKS.lock().get(i).map(|d| d.disk.clone()).ok_or(ENXIO)?;
    if crate::fs::store::control::uses(&d) || crate::fs::image::uses(&d) {
        return Err(EBUSY);
    }
    let (id, found) = parts::find(&d).unwrap_or_default();
    let mut l = DISKS.lock();
    l[i].home = parts::home().is_some_and(|h| h == id);
    l[i].parts = found;
    Ok(())
}
/// Device number of the first disk: major 254, minor 0, 16 apart. The partitions
/// have those between.
pub const MAJOR: u64 = 254;
/// A disk is found. `kind` begins its name.
pub fn add(kind: &str, disk: Arc<dyn Disk>, what: &str) {
    let n = DISKS.lock().iter().filter(|d| d.name.starts_with(kind)).count();
    let name = if kind == "vd" { format!("vd{}", (b'a' + n as u8) as char) } else { format!("{}{}", kind, n) };
    println!("disk {}: {} MB {}", name, disk.blocks() / 256, what);
    let i = {
        let mut l = DISKS.lock();
        l.push(Whole { name, disk, parts: Vec::new(), home: false, under: None, locks: 0 });
        l.len() - 1
    };
    let _ = look_again(16 * i as u64);
}

// ---- the virtual disk ----
const F_RO: u64 = 1 << 5;
const F_SECTOR: u64 = 1 << 6;
const F_FLUSH: u64 = 1 << 9;
const F_FORGET: u64 = 1 << 13;
struct Virtual {
    v: Virtio,
    q: Queue,
    blocks: u64,
    sector: usize,
    heads: Frame, // for each place in the ring: 16 bytes of request, 1 of answer
    ranges: Frame, // and 16 bytes to say what is to be forgotten
    running: Mutex<Vec<Option<Request>>>,
    waiting: Mutex<VecDeque<Request>>,
}
impl Virtual {
    /// Hands as many requests to the device as fit.
    fn push(&self) {
        let mut any = false;
        loop {
            let Some(r) = self.waiting.lock().pop_front() else { break };
            let mut pieces: Vec<Piece> = Vec::with_capacity(r.pages.len() + 2);
            // The place is known only after sending, so the head goes where the
            // next free place is.
            let Some(i) = self.q.next_place() else {
                self.waiting.lock().push_front(r);
                break;
            };
            let head = 32 * i;
            let kind = match r.op {
                Op::Read => 0u32,
                Op::Write => 1,
                Op::Flush => 4,
                Op::Forget(_) => 11,
            };
            unsafe {
                let p = self.heads.ptr().add(head);
                (p as *mut u32).write_volatile(kind);
                (p.add(4) as *mut u32).write_volatile(0);
                (p.add(8) as *mut u64).write_volatile(r.block * (PAGE as u64 / 512));
                p.add(16).write_volatile(0xff);
            }
            pieces.push((self.heads.pa() + head, 16, false));
            for f in &r.pages {
                // Neighbours in memory travel as one piece.
                match pieces.last_mut() {
                    Some(l) if pieces_join(l, f.pa(), r.op) => l.1 += PAGE,
                    _ => pieces.push((f.pa(), PAGE, r.op == Op::Read)),
                }
            }
            if let Op::Forget(n) = r.op {
                unsafe {
                    let p = self.ranges.ptr().add(16 * i);
                    (p as *mut u64).write_volatile(r.block * (PAGE as u64 / 512));
                    (p.add(8) as *mut u64).write_volatile(n * (PAGE as u64 / 512));
                }
                pieces.push((self.ranges.pa() + 16 * i, 16, false));
            }
            pieces.push((self.heads.pa() + head + 16, 1, true));
            match self.q.send(&pieces) {
                Some(k) => {
                    debug_assert!(k as usize == i);
                    self.running.lock()[i] = Some(r);
                    any = true;
                }
                None => {
                    self.waiting.lock().push_front(r);
                    break;
                }
            }
        }
        if any {
            self.q.ring();
        }
    }
}
fn pieces_join(l: &Piece, pa: usize, op: Op) -> bool {
    l.1 >= PAGE && l.0 + l.1 == pa && l.2 == (op == Op::Read) && l.1 < 1 << 20
}
impl Disk for Virtual {
    fn blocks(&self) -> u64 {
        self.blocks
    }
    fn longest(&self) -> usize {
        128.min(self.q.longest() - 2)
    }
    fn send(&self, r: Request) {
        let len = if let Op::Forget(n) = r.op { n } else { r.pages.len() as u64 };
        if r.op != Op::Flush && r.block.checked_add(len).is_none_or(|e| e > self.blocks) {
            return r.done.done(&r, false);
        }
        if matches!(r.op, Op::Forget(n) if !self.v.has(F_FORGET) || n == 0 || n > 1 << 20) {
            return r.done.done(&r, true);
        }
        if r.op == Op::Flush && !self.v.has(F_FLUSH) {
            return r.done.done(&r, true); // it writes through
        }
        self.waiting.lock().push_back(r);
        self.push();
    }
    fn sector(&self) -> usize {
        self.sector
    }
    fn poll(&self) {
        self.interrupt();
    }
}
impl Interrupt for Virtual {
    fn interrupt(&self) {
        self.v.reason();
        while let Some((i, _)) = self.q.done() {
            let r = self.running.lock()[i as usize].take();
            let answer = unsafe { self.heads.ptr().add(32 * i as usize + 16).read_volatile() };
            let ok = answer == 0;
            if let Some(r) = r {
                if !ok {
                    println!("disk: {:?} of {} pages at block {}: answer {:#x}", r.op, r.pages.len(), r.block, answer);
                }
                r.done.done(&r, ok);
            }
        }
        self.push();
    }
}
pub fn start_virtual(d: &Place) {
    let Some(v) = Virtio::new(d, F_FLUSH | F_RO | F_SECTOR | F_FORGET) else { return println!("a virtual disk does not start") };
    let own = v.own();
    let sectors = r32(own) as u64 | (r32(own + 4) as u64) << 32;
    let Some(q) = v.queue(0, 128) else { return };
    let (Some(heads), Some(ranges)) = (Frame::zeroed(), Frame::zeroed()) else { return };
    let sector = if v.has(F_SECTOR) { r32(own + 20) as usize } else { 512 };
    let sector = if [1024, 2048, 4096].contains(&sector) { sector } else { 512 };
    let running = Mutex::new((0..q.size()).map(|_| None).collect());
    let disk = Arc::new(Virtual { v, q, blocks: sectors / 8, sector, heads, ranges, running, waiting: Mutex::new(VecDeque::new()) });
    d.start(disk.clone());
    disk.v.ready();
    add("vd", disk, "");
}

// ---- a disk as a file, /dev/vda ----
/// Everything goes straight to the disk; nothing is kept in memory.
pub struct Raw(pub Arc<dyn Disk>, pub u64);
impl Raw {
    fn bytes(&self) -> u64 {
        self.0.blocks() * PAGE as u64
    }
    fn run(&self, op: Op, block: u64, pages: Vec<Frame>) -> Res<()> {
        let g = Group::new();
        g.send(&*self.0, op, block, pages);
        g.wait(0)
    }
    fn each(&self, off: u64, buf: &mut Buf, write: bool) -> Res {
        let mut at = off;
        while buf.left() > 0 && at < self.bytes() {
            let skip = (at % PAGE as u64) as usize;
            let len = buf.left().min((self.bytes() - at) as usize).min(self.0.longest() * PAGE - skip);
            let count = (skip + len).div_ceil(PAGE);
            let pages = (0..count).map(|_| Frame::zeroed().ok_or(ENOMEM)).collect::<Res<Vec<_>>>()?;
            let whole = skip == 0 && len % PAGE == 0;
            if !write || !whole {
                self.run(Op::Read, at / PAGE as u64, pages.clone())?;
            }
            let mut done = 0;
            for (i, p) in pages.iter().enumerate() {
                let from = if i == 0 { skip } else { 0 };
                let n = (PAGE - from).min(len - done);
                let k = unsafe {
                    if write {
                        buf.take(core::slice::from_raw_parts_mut(p.ptr().add(from), n))?
                    } else {
                        buf.put(core::slice::from_raw_parts(p.ptr().add(from), n))?
                    }
                };
                if k < n {
                    return Err(EFAULT);
                }
                done += n;
            }
            if write {
                self.run(Op::Write, at / PAGE as u64, pages)?;
            }
            at += len as u64;
        }
        if write && at == off && buf.left() > 0 {
            return Err(ENOSPC);
        }
        Ok((at - off) as usize)
    }
}
impl Ops for Raw {
    fn read(&self, _: &File, buf: &mut Buf, off: u64) -> Res {
        self.each(off, buf, false)
    }
    fn write(&self, _: &File, buf: &mut Buf, off: u64) -> Res {
        let head = locks(&self.0).is_some_and(|n| off.checked_add(buf.left() as u64).is_some_and(|e| e <= n * PAGE as u64));
        if !head && (locks(&self.0).is_some() || crate::fs::store::control::uses(&self.0) || crate::fs::image::uses(&self.0)) {
            return Err(EBUSY);
        }
        self.each(off, buf, true)
    }
    fn seekable(&self) -> bool {
        true
    }
    fn size(&self) -> Option<u64> {
        Some(self.bytes())
    }
    fn sync(&self, _: &File) -> Res<()> {
        self.run(Op::Flush, 0, Vec::new())
    }
    fn ioctl(&self, _: &File, cmd: u32, arg: usize) -> Res {
        match cmd {
            0x8008_1272 => user::put(arg, self.bytes())?,
            0x1260 => user::put(arg, self.bytes() / 512)?,
            0x1268 => user::put(arg, self.0.sector() as u32)?,
            0x127b => user::put(arg, PAGE as u32)?,
            // The table of partitions is new.
            0x125f => {
                crate::proc::right(crate::proc::cap::SYS_ADMIN)?;
                look_again(self.1)?;
                super::name_disks()?;
            }
            _ => return Err(ENOTTY),
        }
        Ok(0)
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
