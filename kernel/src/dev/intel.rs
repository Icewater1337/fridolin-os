//! Wired network cards of Intel's family for 1 and 2.5 Gbit/s, from the public datasheets
//! of the 82576, the I210 and the I225/I226. For what is used here, one ring in each
//! direction, their registers are the same.
use super::pci::{r32, w32, Device, Interrupt};
use crate::mm::frame::Frame;
use crate::mm::PAGE;
use crate::net::wire::{self, Card};
use crate::sync::{Mutex, Var};
use crate::time;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering::SeqCst};

const CTRL: usize = 0;
const STATUS: usize = 8;
const ICR: usize = 0x1500;
const IMS: usize = 0x1508;
const IMC: usize = 0x150c;
const GPIE: usize = 0x1514;
const EIMS: usize = 0x1524;
const EIMC: usize = 0x1528;
const EIAC: usize = 0x152c;
const EITR: usize = 0x1680;
const IVAR: usize = 0x1700;
const IVAR_OTHER: usize = 0x1740;
const RCTL: usize = 0x100;
const TCTL: usize = 0x400;
const ADDRESS: usize = 0x5400;
const EEER: usize = 0xe30;
/// The two rings have the same registers from here on.
const IN: usize = 0xc000;
const OUT: usize = 0xe000;
const LOW: usize = 0;
const HIGH: usize = 4;
const LENGTH: usize = 8;
const KIND: usize = 0xc;
const TAIL: usize = 0x18;
const SWITCH: usize = 0x28;
const PLACES: usize = PAGE / 16;
/// The link has changed.
const LINK: u32 = 1 << 2;
const MOST_WAITING: usize = 2048; // more would only wait longer

struct Ring {
    list: Frame,
    pages: Mutex<Vec<Option<Frame>>>,
    head: Var<usize>, // the oldest that is not finished
    tail: Var<usize>, // the next free one
}
impl Ring {
    fn new() -> Option<Ring> {
        Some(Ring { list: Frame::zeroed()?, pages: Mutex::new((0..PLACES).map(|_| None).collect()), head: Var::new(0), tail: Var::new(0) })
    }
    fn word(&self, i: usize, w: usize) -> *mut u32 {
        unsafe { (self.list.ptr() as *mut u32).add(4 * i + w) }
    }
    fn put(&self, f: Frame, how: u32, len: u32) {
        let i = self.tail.get();
        unsafe {
            self.word(i, 0).write_volatile(f.pa() as u32);
            self.word(i, 1).write_volatile((f.pa() >> 32) as u32);
            self.word(i, 2).write_volatile(how);
            self.word(i, 3).write_volatile(len);
        }
        self.pages.lock()[i] = Some(f);
        self.tail.set((i + 1) % PLACES);
    }
    /// One place stays empty: full and empty would look the same.
    fn room(&self) -> bool {
        (self.tail.get() + 1) % PLACES != self.head.get()
    }
    /// The oldest one if the card is done with it, given by the words that it wrote.
    fn done(&self, sign: usize) -> Option<(Frame, u32, u32)> {
        let i = self.head.get();
        if i == self.tail.get() || unsafe { self.word(i, sign).read_volatile() } & 1 == 0 {
            return None;
        }
        fence(SeqCst); // the rest was written before
        let (a, b) = unsafe { (self.word(i, 2).read_volatile(), self.word(i, 3).read_volatile()) };
        self.head.set((i + 1) % PLACES);
        let f = self.pages.lock()[i].take()?;
        Some((f, a, b))
    }
}
struct Net {
    regs: usize,
    mac: [u8; 6],
    rx: Ring,
    tx: Ring,
    waiting: Mutex<VecDeque<(Frame, usize)>>,
    me: Weak<Net>,
}
/// Can this one be driven from here?
pub fn known(d: &Device) -> bool {
    const KINDS: [u16; 16] = [0x10c9, 0x1521, 0x1533, 0x1536, 0x1537, 0x1538, 0x1539, 0x157b, 0x157c, 0x15f2, 0x15f3, 0x0d9f, 0x125b, 0x125c, 0x125d, 0x3100];
    d.kind.0 == 0x8086 && KINDS.contains(&d.kind.1)
}
fn soon(ms: u64, mut yes: impl FnMut() -> bool) -> bool {
    let end = time::now() + ms * 1_000_000;
    while !yes() {
        if time::now() > end {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}
/// One word of the part that talks over the cable. Its number on the inner bus is 1 in
/// some of these cards; the others do not care, or want 0.
fn cable(regs: usize, at: u32, write: Option<u32>) -> Option<u32> {
    const MDIC: usize = 0x20;
    [1, 0].into_iter().find_map(|number| {
        w32(regs + MDIC, write.map_or(2 << 26, |v| 1 << 26 | v) | at << 16 | number << 21);
        soon(20, || r32(regs + MDIC) >> 28 & 1 != 0);
        let r = r32(regs + MDIC);
        (r >> 28 & 5 == 1).then_some(r & 0xffff)
    })
}
pub fn start(d: &Device) -> Result<(), &'static str> {
    let regs = d.bars[0].0;
    // Its interrupts are messages, which are only used on a PC here.
    if regs == 0 || d.caps(17).is_empty() || !cfg!(target_arch = "x86_64") {
        return Err("it has no address or no interrupts");
    }
    let set = |at: usize, bits: u32| w32(regs + at, r32(regs + at) | bits);
    let quiet = || {
        w32(regs + IMC, u32::MAX);
        w32(regs + EIMC, u32::MAX);
        r32(regs + ICR);
    };
    // The firmware may have used it: it finishes what it does with our memory, and
    // starts from the beginning. It takes its address from its own memory then.
    quiet();
    set(CTRL, 1 << 2);
    soon(200, || r32(regs + STATUS) & 1 << 19 == 0);
    set(CTRL, 1 << 26);
    let end = time::now() + 5_000_000;
    soon(10, || time::now() > end);
    if !soon(500, || r32(regs + CTRL) & 1 << 26 == 0) {
        return Err("it does not start anew");
    }
    let end = time::now() + 15_000_000;
    soon(20, || time::now() > end); // it reads its own memory
    quiet();
    let (low, high) = (r32(regs + ADDRESS), r32(regs + ADDRESS + 4));
    let mac = [low as u8, (low >> 8) as u8, (low >> 16) as u8, (low >> 24) as u8, high as u8, (high >> 8) as u8];
    if mac == [0; 6] || mac[0] & 1 != 0 {
        return Err("it does not know its address");
    }
    w32(regs + ADDRESS + 4, high | 1 << 31);
    // Speed and all that as both ends agree on; the link goes up.
    w32(regs + CTRL, r32(regs + CTRL) & !(1 << 2 | 1 << 11 | 1 << 12) | 1 << 6);
    if d.kind.1 >= 0x1500 {
        w32(regs + EEER, r32(regs + EEER) & !(3 << 16)); // no naps between packets
    }
    let memory = "no memory";
    let (rx, tx) = (Ring::new().ok_or(memory)?, Ring::new().ok_or(memory)?);
    for (at, r) in [(IN, &rx), (OUT, &tx)] {
        w32(regs + at + SWITCH, 0);
        w32(regs + at + LOW, r.list.pa() as u32);
        w32(regs + at + HIGH, (r.list.pa() >> 32) as u32);
        w32(regs + at + LENGTH, PAGE as u32);
    }
    let net = Arc::new_cyclic(|me| Net { regs, mac, rx, tx, waiting: Mutex::new(VecDeque::new()), me: me.clone() });
    // Arriving: into pages of which 2 KB are used, without the checksum at the end; for
    // us, for all, and for every group.
    w32(regs + IN + KIND, 2 | 1 << 25 | 1 << 31);
    w32(regs + IN + SWITCH, 8 | 8 << 8 | 1 << 16 | 1 << 25);
    w32(regs + OUT + SWITCH, 8 | 1 << 8 | 1 << 25);
    if !soon(100, || r32(regs + IN + SWITCH) & r32(regs + OUT + SWITCH) & 1 << 25 != 0) {
        return Err("its rings do not start");
    }
    w32(regs + RCTL, 1 << 1 | 1 << 4 | 1 << 15 | 1 << 26);
    set(TCTL, 1 << 1 | 1 << 3);
    while net.rx.room() {
        net.rx.put(Frame::zeroed().ok_or(memory)?, 0, 0);
    }
    // One interrupt for everything, at most every 20 microseconds.
    d.start(net.clone());
    w32(regs + GPIE, 1 << 4 | 1 << 30 | 1 << 31 | 1);
    w32(regs + IVAR, 0x8080);
    w32(regs + IVAR_OTHER, 0x8000);
    w32(regs + EITR, 20 << 2);
    w32(regs + EIAC, 1);
    w32(regs + EIMS, 1);
    w32(regs + IMS, LINK);
    fence(SeqCst);
    // Both ends agree on the speed once more. This part may also have been asleep.
    if let Some(v) = cable(regs, 0, None) {
        cable(regs, 0, Some(v & !(1 << 11) | 1 << 12 | 1 << 9));
    }
    w32(regs + IN + TAIL, net.rx.tail.get() as u32);
    wire::add(net);
    Ok(())
}
impl Net {
    fn push(&self) {
        let mut any = false;
        while self.tx.room() {
            let Some((f, len)) = self.waiting.lock().pop_front() else { break };
            // One piece, the last of its packet; the card adds the checksum at the end,
            // and says when it is out.
            self.tx.put(f, len as u32 | 3 << 20 | (1 | 2 | 8 | 32) << 24, (len as u32) << 14);
            any = true;
        }
        if any {
            fence(SeqCst);
            w32(self.regs + OUT + TAIL, self.tx.tail.get() as u32);
        }
    }
    fn sent(&self) {
        while let Some((f, ..)) = self.tx.done(3) {
            drop(f);
        }
    }
}
impl Card for Net {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }
    fn send(&self, f: Frame, len: usize) -> bool {
        if self.waiting.lock().len() >= MOST_WAITING {
            return false;
        }
        self.waiting.lock().push_back((f, len));
        if !self.tx.room() {
            self.sent();
        }
        self.push();
        true
    }
}
impl Interrupt for Net {
    fn interrupt(&self) {
        if r32(self.regs + ICR) & LINK != 0 {
            let s = r32(self.regs + STATUS);
            let speed = if s >> 22 & 1 != 0 { 2500 } else { [10, 100, 1000, 1000][s as usize >> 6 & 3] };
            let m = self.mac;
            print!("network {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}: ", m[0], m[1], m[2], m[3], m[4], m[5]);
            if s & 2 != 0 { println!("{} Mbit/s", speed) } else { println!("no cable, or nobody at its other end") }
        }
        self.sent();
        self.push();
        let Some(me) = self.me.upgrade() else { return };
        let mut any = false;
        // One round at most: then others get their turn, and the card tells us again.
        for _ in 0..PLACES {
            let Some((f, status, more)) = self.rx.done(2) else { break };
            let len = more as usize & 0xffff;
            // Whole, and without an error.
            if status & 2 != 0 && status >> 31 == 0 && (14..=2048).contains(&len) {
                let b = unsafe { core::slice::from_raw_parts(f.ptr(), len) };
                wire::input(&(me.clone() as Arc<dyn Card>), b);
            }
            self.rx.put(f, 0, 0);
            any = true;
        }
        if any {
            fence(SeqCst);
            w32(self.regs + IN + TAIL, self.rx.tail.get() as u32);
        }
    }
}
