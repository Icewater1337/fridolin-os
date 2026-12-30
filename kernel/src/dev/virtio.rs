//! Virtual devices as the OASIS standard "Virtual I/O Device (VIRTIO)
//! version 1.2" describes them, over PCI. Requests travel through rings in
//! memory that both sides can see.
use super::pci::{self, r16, r32, r8, w16, w32, w8, Device, Interrupt};
use crate::arch;
use crate::mm::frame::Frame;
use crate::sync::Var;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering::SeqCst};

const COMMON: usize = 1;
const NOTIFY: usize = 2;
const ISR: usize = 3;
const OWN: usize = 4;
pub const VERSION_1: u64 = 1 << 32;
const INDIRECT: u64 = 1 << 28;

/// Where a virtual device is.
pub struct Place {
    /// 1 network, 2 disk, 3 a line to somebody, 4 chance.
    pub kind: u16,
    parts: [usize; 5],
    step: usize, // between the places where rings are announced
    bus: Bus,
}
enum Bus {
    Pci(Device),
    Bucket(usize),
}
pub fn in_buckets() -> Vec<Place> {
    (0..16).filter(|_| arch::inside()).filter_map(in_bucket).collect()
}
/// Gives a device back that is none of these.
pub fn on_pci(d: Device) -> Result<Place, Box<Device>> {
    let kind = match d.kind {
        (0x1af4, p @ 0x1040..=0x107f) => p - 0x1040,
        (0x1af4, 0x1000..=0x103f) => d.sub,
        _ => return Err(Box::new(d)),
    };
    let (mut parts, mut step) = ([0; 5], 0);
    for c in d.caps(9) {
        let (kind, bar, off) = (r8(c + 3) as usize, r8(c + 4) as usize, r32(c + 8) as usize);
        if kind < 5 && bar < 6 && d.bars[bar].0 != 0 && parts[kind] == 0 {
            parts[kind] = d.bars[bar].0 + off;
            if kind == NOTIFY {
                step = r32(c + 16) as usize;
            }
        }
    }
    Ok(Place { kind, parts, step, bus: Bus::Pci(d) })
}
/// The bus of a bucket: every 4 KB a device, its parts in fixed places, the last
/// two registers our own: its kind, and which interrupt it is to use.
fn in_bucket(n: usize) -> Option<Place> {
    let at = (n + 1) << 12;
    let kind = r32(at + 0x400) as u16;
    (kind != 0).then_some(Place { kind, parts: [0, at, at + 0x100, at + 0x200, at + 0x300], step: 0, bus: Bus::Bucket(at) })
}
impl Place {
    /// Lets the device interrupt us.
    pub fn start(&self, who: Arc<dyn Interrupt>) {
        match &self.bus {
            Bus::Pci(d) => d.start(who),
            Bus::Bucket(at) => {
                let line = arch::message_line().expect("lines for the few devices of a bucket");
                w32(at + 0x404, arch::message(line).1);
                pci::listen(line, who);
            }
        }
    }
}
pub struct Virtio {
    parts: [usize; 5],
    step: usize, // between the places where rings are announced
    pub features: u64,
}
impl Virtio {
    /// Wakes the device up and agrees on `want`, as far as it can do that.
    pub fn new(d: &Place, want: u64) -> Option<Virtio> {
        let mut v = Virtio { parts: d.parts, step: d.step, features: 0 };
        let c = v.parts[COMMON];
        if c == 0 || v.parts[NOTIFY] == 0 || v.parts[ISR] == 0 {
            return None;
        }
        w8(c + 0x14, 0);
        while r8(c + 0x14) != 0 {
            core::hint::spin_loop();
        }
        w8(c + 0x14, 1);
        w8(c + 0x14, 3);
        let mut can = 0u64;
        for i in 0..2 {
            w32(c, i);
            can |= (r32(c + 4) as u64) << (32 * i);
        }
        v.features = can & (want | VERSION_1 | INDIRECT);
        for i in 0..2 {
            w32(c + 8, i);
            w32(c + 12, (v.features >> (32 * i)) as u32);
        }
        w8(c + 0x14, 11);
        if v.features & VERSION_1 == 0 || r8(c + 0x14) & 8 == 0 {
            w8(c + 0x14, 0x80);
            return None;
        }
        Some(v)
    }
    pub fn has(&self, f: u64) -> bool {
        self.features & f != 0
    }
    /// The part with the numbers of this kind of device.
    pub fn own(&self) -> usize {
        self.parts[OWN]
    }
    /// Reads and clears the reason of an interrupt on a shared line.
    pub fn reason(&self) -> u8 {
        if arch::inside() { 1 } else { r8(self.parts[ISR]) } // nobody shares there
    }
    /// Ring number `i`, for up to `most` requests at a time.
    pub fn queue(&self, i: u16, most: u16) -> Option<Queue> {
        let c = self.parts[COMMON];
        w16(c + 0x16, i);
        let size = r16(c + 0x18).min(256).min(most);
        if size == 0 {
            return None;
        }
        w16(c + 0x18, size);
        w16(c + 0x1a, 0); // all interrupts are the same one
        let page = || Frame::zeroed().expect("memory for a device");
        let q = Queue {
            size,
            table: page(),
            avail: page(),
            used: page(),
            lists: (0..if self.has(INDIRECT) { size } else { 0 }).map(|_| page()).collect(),
            free: Var::new(0),
            next: (0..size).map(|i| Var::new(i + 1)).collect(),
            left: Var::new(size),
            seen: Var::new(0),
            index: i,
            bell: self.parts[NOTIFY] + r16(c + 0x1e) as usize * self.step,
        };
        for (at, p) in [(0x20, &q.table), (0x28, &q.avail), (0x30, &q.used)] {
            w32(c + at, p.pa() as u32);
            w32(c + at + 4, (p.pa() >> 32) as u32);
        }
        w16(c + 0x1c, 1);
        Some(q)
    }
    /// All set up: the device may begin.
    pub fn ready(&self) {
        w8(self.parts[COMMON] + 0x14, 15);
    }
}

/// A piece of memory in a request; `true` if the device writes to it.
pub type Piece = (usize, usize, bool);

/// One ring of requests.
pub struct Queue {
    size: u16,
    table: Frame,
    avail: Frame,
    used: Frame,
    lists: Vec<Frame>, // with these, a request takes one place however long it is
    free: Var<u16>,
    next: Vec<Var<u16>>,
    left: Var<u16>,
    seen: Var<u16>,
    index: u16,
    bell: usize,
}
unsafe fn put<T>(f: &Frame, at: usize, v: T) {
    (f.ptr().add(at) as *mut T).write_volatile(v)
}
unsafe fn get<T>(f: &Frame, at: usize) -> T {
    (f.ptr().add(at) as *const T).read_volatile()
}
impl Queue {
    /// The most pieces one request can have.
    pub fn longest(&self) -> usize {
        if self.lists.is_empty() {
            self.size as usize / 2
        } else {
            256
        }
    }
    pub fn size(&self) -> usize {
        self.size as usize
    }
    /// The number the next request will get, if there is room for one.
    pub fn next_place(&self) -> Option<usize> {
        (self.left.get() > 0).then(|| self.free.get() as usize)
    }
    fn take(&self) -> u16 {
        let i = self.free.get();
        self.free.set(self.next[i as usize].get());
        self.left.set(self.left.get() - 1);
        i
    }
    /// Puts a request into the ring and returns its number, or None if there is
    /// no room now.
    pub fn send(&self, pieces: &[Piece]) -> Option<u16> {
        let n = pieces.len();
        assert!(n > 0 && n <= self.longest(), "request with {} pieces", n);
        let write = |f: &Frame, at: usize, p: &Piece, next: Option<u16>| unsafe {
            put(f, at, p.0 as u64);
            put(f, at + 8, p.1 as u32);
            put(f, at + 12, next.is_some() as u16 | (p.2 as u16) << 1);
            put(f, at + 14, next.unwrap_or(0));
        };
        let first;
        if self.lists.is_empty() {
            if (self.left.get() as usize) < n {
                return None;
            }
            first = self.free.get();
            for (k, p) in pieces.iter().enumerate() {
                let i = self.take();
                write(&self.table, 16 * i as usize, p, (k + 1 < n).then(|| self.free.get()));
            }
        } else {
            if self.left.get() == 0 {
                return None;
            }
            first = self.take();
            let l = &self.lists[first as usize];
            for (k, p) in pieces.iter().enumerate() {
                write(l, 16 * k, p, (k + 1 < n).then_some(k as u16 + 1));
            }
            unsafe {
                put(&self.table, 16 * first as usize, l.pa() as u64);
                put(&self.table, 16 * first as usize + 8, 16 * n as u32);
                put(&self.table, 16 * first as usize + 12, 4u32); // "look there"
            }
        }
        unsafe {
            let at: u16 = get(&self.avail, 2);
            put(&self.avail, 4 + 2 * (at % self.size) as usize, first);
            fence(SeqCst);
            put(&self.avail, 2, at.wrapping_add(1));
        }
        Some(first)
    }
    /// Tells the device to look, unless it is looking already.
    pub fn ring(&self) {
        fence(SeqCst);
        if unsafe { get::<u16>(&self.used, 0) } & 1 == 0 {
            w16(self.bell, self.index);
        }
    }
    /// The next finished request: its number, and how much the device wrote.
    /// Its place in the ring is free again.
    pub fn done(&self) -> Option<(u16, usize)> {
        let seen = self.seen.get();
        let (first, len) = unsafe {
            let now = get::<u16>(&self.used, 2);
            if now == seen {
                return None;
            }
            // More answers than there are questions: the device is out of its mind,
            // and nothing it says counts.
            if now.wrapping_sub(seen) > self.size - self.left.get() {
                println!("ring {}: {} answers seen, but it says {}, with {} of {} places free", self.index, seen, now, self.left.get(), self.size);
                for k in 1..4 {
                    let end = arch::now() + 1_000_000 * k;
                    while arch::now() < end {}
                    println!("  a moment later: {}, asked {}, pages {:#x} {:#x} {:#x}: {:x?}", get::<u16>(&self.used, 2), get::<u16>(&self.avail, 2), self.table.pa(), self.avail.pa(), self.used.pa(), get::<[u32; 8]>(&self.used, 0));
                }
                return None;
            }
            fence(SeqCst);
            let e = 4 + 8 * (seen % self.size) as usize;
            (get::<u32>(&self.used, e) as u16, get::<u32>(&self.used, e + 4) as usize)
        };
        self.seen.set(seen.wrapping_add(1));
        // A device that makes numbers up must not lead us out of the table.
        if first >= self.size {
            return self.done();
        }
        let mut i = first;
        loop {
            let more = self.lists.is_empty() && unsafe { get::<u16>(&self.table, 16 * i as usize + 12) } & 1 != 0;
            let next = unsafe { get::<u16>(&self.table, 16 * i as usize + 14) };
            self.next[i as usize].set(self.free.get());
            self.free.set(i);
            self.left.set(self.left.get() + 1);
            if !more || next >= self.size || self.left.get() >= self.size {
                break;
            }
            i = next;
        }
        Some((first, len))
    }
    /// Do without interrupts for this ring, or with them again.
    #[allow(dead_code)]
    pub fn quiet(&self, on: bool) {
        unsafe { put(&self.avail, 0, on as u16) };
        fence(SeqCst);
    }
}

/// A virtual source of chance: fills the memory once.
pub fn ask_for_chance(d: &Place) {
    let Some(v) = Virtio::new(d, 0) else { return };
    let (Some(q), Some(f)) = (v.queue(0, 8), Frame::zeroed()) else { return };
    v.ready();
    q.send(&[(f.pa(), 256, true)]);
    q.ring();
    let end = arch::now() + 100_000_000;
    let mut got = None;
    while got.is_none() && arch::now() < end {
        got = q.done();
    }
    match got {
        Some((_, n)) => {
            let n = n.min(256);
            crate::random::add(unsafe { core::slice::from_raw_parts(f.ptr(), n) }, 8 * n);
        }
        // It may still write there one day.
        None => core::mem::forget(f),
    }
    w8(v.parts[COMMON] + 0x14, 0); // and stop
    if got.is_none() {
        core::mem::forget(q);
    }
}
