//! Fast disks (NVMe), from the public "NVM Express Base Specification". One
//! queue for orders and one for requests, each with a ring of answers.
use super::disk::{self, Disk, Op, Request};
use super::pci::{r32, w32, Device, Interrupt};
use crate::mm::frame::Frame;
use crate::mm::PAGE;
use crate::sync::{Mutex, Var};
use crate::time;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering::SeqCst};

const SIZE: usize = 64; // places in a ring; the requests fill one page
const LONGEST: usize = 128; // pages in a request, with a quarter page of addresses

/// A ring of requests and the one of their answers.
struct Queue {
    asks: Frame,
    answers: Frame,
    bells: (usize, usize),
    tail: Var<usize>,
    head: Var<usize>,
    phase: Var<u32>,
}
impl Queue {
    fn new(n: usize, bell: usize, step: usize) -> Option<Queue> {
        Some(Queue {
            asks: Frame::zeroed()?,
            answers: Frame::zeroed()?,
            bells: (bell + 2 * n * step, bell + (2 * n + 1) * step),
            tail: Var::new(0),
            head: Var::new(0),
            phase: Var::new(1),
        })
    }
    fn put(&self, command: &[u32; 16]) {
        let t = self.tail.get();
        unsafe { (self.asks.ptr() as *mut [u32; 16]).add(t).write_volatile(*command) };
        self.tail.set((t + 1) % SIZE);
    }
    fn ring(&self) {
        fence(SeqCst);
        w32(self.bells.0, self.tail.get() as u32);
    }
    /// The next answer: the number of the request, its status (0 is good), and
    /// one more word.
    fn take(&self) -> Option<(usize, u32, u32)> {
        let h = self.head.get();
        let a = unsafe { (self.answers.ptr() as *const [u32; 4]).add(h) };
        let last = unsafe { (&raw const (*a)[3]).read_volatile() };
        if last >> 16 & 1 != self.phase.get() {
            return None;
        }
        fence(SeqCst); // the rest was written before
        let first = unsafe { (&raw const (*a)[0]).read_volatile() };
        self.head.set((h + 1) % SIZE);
        if h + 1 == SIZE {
            self.phase.set(self.phase.get() ^ 1);
        }
        Some((last as usize & 0xffff, last >> 17, first))
    }
    fn taken(&self) {
        w32(self.bells.1, self.head.get() as u32);
    }
}
struct Nvme {
    regs: usize,
    q: Queue,
    space: u32, // the number of the disk behind the controller: usually 1
    blocks: u64,
    sector: usize,
    longest: usize,
    keeps: bool, // it has a memory of its own that has to be flushed
    trims: bool,
    lists: Vec<Frame>, // addresses, a quarter page for each place
    running: Mutex<Vec<Option<Request>>>,
    waiting: Mutex<VecDeque<Request>>,
}
fn wide(regs: usize, at: usize, v: usize) {
    w32(regs + at, v as u32);
    w32(regs + at + 4, (v >> 32) as u32);
}
/// Switches the controller on or off, and waits until it is.
fn switch(regs: usize, on: bool, patience: u64) -> bool {
    w32(regs + 0x14, if on { 6 << 16 | 4 << 20 | 1 } else { 0 });
    let end = time::now() + patience;
    while r32(regs + 0x1c) & 1 != on as u32 {
        if time::now() > end || on && r32(regs + 0x1c) & 2 != 0 {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}
/// One order, and its answer.
fn order(q: &Queue, c: [u32; 16]) -> Result<u32, u32> {
    q.put(&c);
    q.ring();
    let end = time::now() + 10_000_000_000;
    while time::now() < end {
        if let Some((_, status, word)) = q.take() {
            q.taken();
            return if status & 0x7ff == 0 { Ok(word) } else { Err(status) };
        }
        core::hint::spin_loop();
    }
    Err(u32::MAX)
}
fn command(kind: u32, space: u32, page: usize, words: &[u32]) -> [u32; 16] {
    let mut c = [0; 16];
    (c[0], c[1], c[6], c[7]) = (kind, space, page as u32, (page >> 32) as u32);
    c[10..10 + words.len()].copy_from_slice(words);
    c
}
/// Finds the disk behind this controller and starts to use it.
pub fn start(d: &Device) -> Result<(), &'static str> {
    // One that gave up half way must not write to memory that is free again.
    begin(d).inspect_err(|_| _ = d.bars[0].0 != 0 && switch(d.bars[0].0, false, 1_000_000_000))
}
fn begin(d: &Device) -> Result<(), &'static str> {
    let regs = d.bars[0].0;
    if regs == 0 {
        return Err("it has no address");
    }
    let (low, high) = (r32(regs), r32(regs + 4));
    if high >> 16 & 15 != 0 || (low & 0xffff) < SIZE as u32 - 1 {
        return Err("it wants larger pages");
    }
    let patience = (low >> 24).max(20) as u64 * 500_000_000;
    let step = 4 << (high & 15);
    let bell = regs + 0x1000;
    if !switch(regs, false, patience) {
        return Err("it does not stop");
    }
    let memory = "no memory";
    let admin = Queue::new(0, bell, step).ok_or(memory)?;
    w32(regs + 0x24, (SIZE as u32 - 1) << 16 | (SIZE as u32 - 1));
    wide(regs, 0x28, admin.asks.pa());
    wide(regs, 0x30, admin.answers.pa());
    if !switch(regs, true, patience) {
        return Err("it does not start");
    }
    // What it is, and what is behind it.
    let page = Frame::zeroed().ok_or(memory)?;
    let byte = |i: usize| unsafe { page.ptr().add(i).read_volatile() };
    let num = |i: usize, n: usize| (0..n).rev().fold(0u64, |v, k| v << 8 | byte(i + k) as u64);
    let no = |_| "it does not answer";
    order(&admin, command(6, 0, page.pa(), &[1])).map_err(no)?;
    let model: Vec<u8> = (24..64).map(byte).collect();
    let longest = if byte(77) == 0 { LONGEST } else { LONGEST.min(1 << byte(77).min(20)) };
    let (keeps, trims) = (byte(525) & 1 != 0, num(520, 2) & 4 != 0);
    order(&admin, command(6, 0, page.pa(), &[2])).map_err(no)?;
    let space = num(0, 4) as u32;
    if space == 0 {
        return Err("there is no disk behind it");
    }
    order(&admin, command(6, space, page.pa(), &[0])).map_err(no)?;
    let (size, form) = (num(0, 8), num(128 + 4 * (byte(26) & 15) as usize, 4) as u32);
    let sector = 1usize << (form >> 16 & 0xff).min(31);
    if !(512..=PAGE).contains(&sector) || form & 0xffff != 0 {
        return Err("its sectors have a size that we do not know");
    }
    let q = Queue::new(1, bell, step).ok_or(memory)?;
    let (asks, answers) = (q.asks.pa(), q.answers.pa());
    let lists = (0..SIZE / 4).map(|_| Frame::zeroed()).collect::<Option<Vec<_>>>().ok_or(memory)?;
    let disk = Arc::new(Nvme {
        regs,
        q,
        space,
        blocks: size / (PAGE / sector) as u64,
        sector,
        longest,
        keeps,
        trims,
        lists,
        running: Mutex::new((0..SIZE).map(|_| None).collect()),
        waiting: Mutex::new(VecDeque::new()),
    });
    // Interrupts first: which one a ring gets is settled when it is made. QEMU 8.2
    // never sends any otherwise.
    d.start(disk.clone());
    let one = 1 | (SIZE as u32 - 1) << 16;
    order(&admin, command(5, 0, answers, &[one, 3])).map_err(|_| "it takes no ring for answers")?;
    order(&admin, command(1, 0, asks, &[one, 1 | 1 << 16])).map_err(|_| "it takes no ring for requests")?;
    disk::add("nvme", disk, alloc::string::String::from_utf8_lossy(&model).trim());
    core::mem::forget(admin); // the controller still knows it
    Ok(())
}
impl Nvme {
    fn push(&self) {
        let mut any = false;
        loop {
            let mut running = self.running.lock();
            // One place always stays empty: full and empty would look the same.
            if running.iter().filter(|r| r.is_some()).count() >= SIZE - 1 {
                break;
            }
            let Some(r) = self.waiting.lock().pop_front() else { break };
            let i = running.iter().position(|r| r.is_none()).expect("a free place");
            let n = PAGE as u64 / self.sector as u64;
            let first = r.block * n;
            let kind = match r.op {
                Op::Flush => 0,
                Op::Write => 1,
                Op::Read => 2,
                Op::Forget(_) => 9,
            };
            let list = self.lists[i / 4].pa() + i % 4 * 1024;
            let entry = |k: usize| (crate::arch::phys_to_virt(list) as *mut u64).wrapping_add(k);
            let mut c = command(kind | (i as u32) << 16, self.space, r.pages.first().map_or(0, |f| f.pa()), &[]);
            match r.op {
                Op::Flush => {}
                Op::Forget(count) => {
                    // One range: length and first sector.
                    unsafe {
                        entry(0).write_volatile((count * n) << 32);
                        entry(1).write_volatile(first);
                    }
                    (c[6], c[7], c[10], c[11]) = (list as u32, (list >> 32) as u32, 0, 4);
                }
                _ => {
                    (c[10], c[11], c[12]) = (first as u32, (first >> 32) as u32, (r.pages.len() as u64 * n - 1) as u32);
                    let second = match r.pages.len() {
                        0 | 1 => 0,
                        2 => r.pages[1].pa(),
                        _ => {
                            r.pages[1..].iter().enumerate().for_each(|(k, f)| unsafe { entry(k).write_volatile(f.pa() as u64) });
                            list
                        }
                    };
                    (c[8], c[9]) = (second as u32, (second >> 32) as u32);
                }
            }
            self.q.put(&c);
            running[i] = Some(r);
            any = true;
        }
        if any {
            self.q.ring();
        }
    }
}
impl Disk for Nvme {
    fn blocks(&self) -> u64 {
        self.blocks
    }
    fn longest(&self) -> usize {
        self.longest
    }
    fn sector(&self) -> usize {
        self.sector
    }
    fn poll(&self) {
        self.interrupt();
    }
    fn send(&self, r: Request) {
        let len = if let Op::Forget(n) = r.op { n } else { r.pages.len() as u64 };
        if r.block.checked_add(len).is_none_or(|e| e > self.blocks) {
            return r.done.done(&r, false);
        }
        if r.op == Op::Flush && !self.keeps || len == 0 && r.op != Op::Flush || matches!(r.op, Op::Forget(n) if !self.trims || n > 1 << 20) {
            return r.done.done(&r, true);
        }
        self.waiting.lock().push_back(r);
        self.push();
    }
}
impl Interrupt for Nvme {
    fn interrupt(&self) {
        let mut any = false;
        while let Some((i, status, _)) = self.q.take() {
            any = true;
            let Some(r) = self.running.lock().get_mut(i).and_then(|r| r.take()) else { continue };
            let ok = status & 0x7ff == 0;
            if !ok {
                println!("disk: {:?} of {} pages at block {}: status {:#x}, controller {:#x}", r.op, r.pages.len(), r.block, status, r32(self.regs + 0x1c));
            }
            r.done.done(&r, ok);
        }
        if any {
            self.q.taken();
            self.push();
        }
    }
}
