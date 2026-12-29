//! Disks: a common face for all kinds, and the virtual one.
//!
//! A disk is a row of blocks of 4 KB. Requests are answered in any order, and
//! what was written is safe only after a flush that was asked for after the
//! write was answered.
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

static DISKS: Mutex<Vec<(String, Arc<dyn Disk>)>> = Mutex::new(Vec::new());
pub fn all() -> Vec<(String, Arc<dyn Disk>)> {
    DISKS.lock().clone()
}
pub fn get(n: usize) -> Option<Arc<dyn Disk>> {
    DISKS.lock().get(n).map(|d| d.1.clone())
}
/// Device number of the first disk: major 254, minor 0, 16 apart.
pub const MAJOR: u64 = 254;
fn add(d: Arc<dyn Disk>) {
    let mut l = DISKS.lock();
    let name = format!("vd{}", (b'a' + l.len() as u8) as char);
    println!("disk {}: {} MB", name, d.blocks() / 256);
    l.push((name, d));
}

// ---- the virtual disk ----
const F_RO: u64 = 1 << 5;
const F_FLUSH: u64 = 1 << 9;
struct Virtual {
    v: Virtio,
    q: Queue,
    blocks: u64,
    heads: Frame, // for each place in the ring: 16 bytes of request, 1 of answer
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
        if r.op != Op::Flush && r.block.checked_add(r.pages.len() as u64).is_none_or(|e| e > self.blocks) {
            return r.done.done(&r, false);
        }
        if r.op == Op::Flush && !self.v.has(F_FLUSH) {
            return r.done.done(&r, true); // it writes through
        }
        self.waiting.lock().push_back(r);
        self.push();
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
    let Some(v) = Virtio::new(d, F_FLUSH | F_RO) else { return println!("a virtual disk does not start") };
    let own = v.own();
    let sectors = r32(own) as u64 | (r32(own + 4) as u64) << 32;
    let Some(q) = v.queue(0, 128) else { return };
    let Some(heads) = Frame::zeroed() else { return };
    let running = Mutex::new((0..q.size()).map(|_| None).collect());
    let disk = Arc::new(Virtual { v, q, blocks: sectors / 8, heads, running, waiting: Mutex::new(VecDeque::new()) });
    d.start(disk.clone());
    disk.v.ready();
    add(disk);
}

// ---- a disk as a file, /dev/vda ----
/// Everything goes straight to the disk; nothing is kept in memory.
pub struct Raw(pub Arc<dyn Disk>);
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
        if crate::fs::store::control::uses(&self.0) {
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
            0x1268 => user::put(arg, 512u32)?,
            0x127b => user::put(arg, PAGE as u32)?,
            _ => return Err(ENOTTY),
        }
        Ok(0)
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
