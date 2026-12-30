//! USB, as far as keyboards need it: controllers of the kind xHCI, hubs, keyboards. From
//! the public specifications "eXtensible Host Controller Interface", "Universal Serial
//! Bus 2.0" and "Device Class Definition for HID". A keyboard is always on one of the
//! lines of USB 2, in newer sockets and hubs too, so nothing else is looked at.
use super::keys::Keyboard;
use super::pci::{r32, r8, w32, Device, Interrupt};
use crate::mm::frame::Frame;
use crate::mm::PAGE;
use crate::sync::{Global, Mutex, Var};
use crate::time;
use crate::wait::{self, WaitQueue};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering::SeqCst};

const MS: u64 = 1_000_000;
const PLACES: usize = PAGE / 16; // in a ring

/// A ring of orders for the controller. The last place leads back to the first.
struct Ring {
    page: Frame,
    at: Var<usize>,
    cycle: Var<u32>, // says which orders are new
}
impl Ring {
    fn new() -> Option<Ring> {
        let page = Frame::zeroed()?;
        let r = Ring { page, at: Var::new(0), cycle: Var::new(1) };
        r.write(PLACES - 1, [r.page.pa() as u32, (r.page.pa() >> 32) as u32, 0, 6 << 10 | 2]);
        Some(r)
    }
    fn write(&self, i: usize, w: [u32; 4]) {
        let p = self.page.ptr() as *mut u32;
        unsafe {
            (0..3).for_each(|k| p.add(4 * i + k).write_volatile(w[k]));
            fence(SeqCst);
            p.add(4 * i + 3).write_volatile(w[3]);
        }
    }
    /// Returns the address by which the answer names it.
    fn put(&self, mut w: [u32; 4]) -> usize {
        let i = self.at.get();
        w[3] |= self.cycle.get();
        self.write(i, w);
        self.at.set(i + 1);
        if i + 2 == PLACES {
            let p = unsafe { (self.page.ptr() as *mut u32).add(4 * (i + 1) + 3) };
            unsafe { p.write_volatile(6 << 10 | 2 | self.cycle.get()) };
            self.at.set(0);
            self.cycle.set(self.cycle.get() ^ 1);
        }
        self.page.pa() + 16 * i
    }
    /// Where the next one will be, as the controller wants to have it.
    fn next(&self) -> usize {
        self.page.pa() + 16 * self.at.get() | self.cycle.get() as usize
    }
}
/// Something that is plugged in.
struct Plugged {
    root: usize,         // the socket of the computer
    route: u32,          // and the ones of the hubs behind it, four bits each
    depth: u32,
    speed: u32,          // 1 full, 2 low, 3 high
    hub: Option<(u8, usize)>, // the hub it is in, and its socket there
    slow: (u8, usize),   // the fast hub that translates for a slow one, and its socket
    slot: u8,            // the controller's number for it, 0 if it is of no use
    control: Ring,
    page: Frame,         // what is sent and received
    _state: Frame,       // the controller's own
    what: Var<What>,
    line: Ring, // of the endpoint that tells news by itself
    number: Var<u32>, // of that endpoint
    size: Var<usize>,
    news: Var<bool>, // of a hub
    broken: Var<bool>,
}
#[derive(Clone, Copy, PartialEq)]
enum What {
    Other,
    Hub(usize), // with so many sockets
    Keys(u16),  // by this interface
}
struct Controller {
    orders: usize, // three groups of registers
    running: usize,
    bells: usize,
    wide: usize, // bytes of each piece of a device's description
    sockets: Vec<usize>,
    slots: Frame,
    ring: Ring,
    events: Frame,
    at: Var<usize>,
    cycle: Var<u32>,
    wanted: Var<(usize, u8)>, // the order or the device whose answer somebody waits for
    answer: Var<Option<(u32, u8)>>,
    queue: WaitQueue,
    news: Var<bool>,
    plugged: Mutex<Vec<Arc<Plugged>>>,
    keyboard: Keyboard,
}
fn wide(at: usize, v: usize) {
    w32(at, v as u32);
    w32(at + 4, (v >> 32) as u32);
}
/// For what takes some microseconds, or up to a second while the computer starts.
fn soon(ms: u64, mut yes: impl FnMut() -> bool) -> bool {
    let end = time::now() + ms * MS;
    while !yes() {
        if time::now() > end {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}
pub fn start(d: &Device) -> Result<(), &'static str> {
    let regs = d.bars[0].0;
    if regs == 0 {
        return Err("it has no address");
    }
    let (one, two, what) = (r32(regs + 4), r32(regs + 8), r32(regs + 0x10));
    let orders = regs + r8(regs) as usize;
    // Its further descriptions: who has it, and which sockets are of USB 2.
    let (mut sockets, mut at) = (Vec::new(), (what >> 16) as usize * 4);
    for _ in 0..64 {
        if at == 0 {
            break;
        }
        let c = r32(regs + at);
        match c & 0xff {
            1 => {
                // The firmware has used it so far, and lets go when it is asked.
                w32(regs + at, c | 1 << 24);
                soon(1000, || r32(regs + at) & 1 << 16 == 0);
                // It is not to be called for any event any more.
                w32(regs + at + 4, r32(regs + at + 4) & !0xe011 | 0xe000_0000);
            }
            2 if c >> 24 == 2 => {
                let p = r32(regs + at + 8);
                sockets.extend((0..(p >> 8 & 0xff) as usize).map(|i| (p & 0xff) as usize + i));
            }
            _ => {}
        }
        at = if c >> 8 & 0xff == 0 { 0 } else { at + (c >> 8 & 0xff) as usize * 4 };
    }
    let count = (one >> 24) as usize;
    sockets.retain(|s| (1..=count).contains(s));
    w32(orders, r32(orders) & !1);
    if !soon(100, || r32(orders + 4) & 1 != 0) {
        return Err("it does not stop");
    }
    w32(orders, 2);
    if !soon(1000, || r32(orders) & 2 == 0 && r32(orders + 4) & 1 << 11 == 0) {
        return Err("it does not start anew");
    }
    let memory = "no memory";
    let slots = Frame::zeroed().ok_or(memory)?;
    // Memory for itself, as much as it says.
    let spare = ((two >> 21 & 31) << 5 | two >> 27) as usize;
    if spare > PAGE / 8 {
        return Err("it wants too much memory");
    }
    if spare > 0 {
        let list = Frame::zeroed().ok_or(memory)?;
        for i in 0..spare {
            let f = Frame::zeroed().ok_or(memory)?;
            unsafe { (list.ptr() as *mut u64).add(i).write_volatile(f.into_raw() as u64) };
        }
        unsafe { (slots.ptr() as *mut u64).write_volatile(list.into_raw() as u64) };
    }
    let c = Arc::new(Controller {
        orders,
        running: regs + (r32(regs + 0x18) & !31) as usize,
        bells: regs + (r32(regs + 0x14) & !3) as usize,
        wide: if what & 4 != 0 { 64 } else { 32 },
        sockets,
        slots,
        ring: Ring::new().ok_or(memory)?,
        events: Frame::zeroed().ok_or(memory)?,
        at: Var::new(0),
        cycle: Var::new(1),
        wanted: Var::new((0, 0)),
        answer: Var::new(None),
        queue: WaitQueue::new(),
        news: Var::new(true),
        plugged: Mutex::new(Vec::new()),
        keyboard: Keyboard::new(),
    });
    w32(orders + 0x38, one & 0xff);
    wide(orders + 0x30, c.slots.pa());
    wide(orders + 0x18, c.ring.next());
    // One ring of events, described at the end of the page with the devices.
    let table = c.slots.pa() + PAGE - 64;
    unsafe {
        let t = c.slots.ptr().add(PAGE - 64) as *mut u32;
        t.write_volatile(c.events.pa() as u32);
        t.add(1).write_volatile((c.events.pa() >> 32) as u32);
        t.add(2).write_volatile(PLACES as u32);
    }
    let r = c.running + 0x20;
    w32(r + 8, 1);
    wide(r + 0x18, c.events.pa());
    wide(r + 0x10, table);
    w32(r + 4, 4000); // not more often than every millisecond
    w32(r, 3);
    d.start(c.clone());
    w32(orders, 1 | 4);
    FOUND.get().push(c);
    Ok(())
}
static FOUND: Global<Vec<Arc<Controller>>> = Global::new(Vec::new());
/// As soon as there can be threads.
pub fn watch() {
    for c in core::mem::take(FOUND.get()) {
        crate::proc::kernel_thread("usb", move || c.watch());
    }
}
impl Interrupt for Controller {
    fn interrupt(&self) {
        let status = r32(self.orders + 4);
        if status & 0x18 != 0 {
            w32(self.orders + 4, status & 0x18);
        }
        w32(self.running + 0x20, 3);
        let mut any = false;
        loop {
            let i = self.at.get();
            let p = unsafe { (self.events.ptr() as *const u32).add(4 * i) };
            let last = unsafe { p.add(3).read_volatile() };
            if last & 1 != self.cycle.get() {
                break;
            }
            fence(SeqCst);
            let (low, high, word) = unsafe { (p.read_volatile(), p.add(1).read_volatile(), p.add(2).read_volatile()) };
            self.at.set((i + 1) % PLACES);
            if i + 1 == PLACES {
                self.cycle.set(self.cycle.get() ^ 1);
            }
            any = true;
            let (code, slot, number) = (word >> 24, (last >> 24) as u8, last >> 16 & 31);
            let of = low as usize | (high as usize) << 32;
            match last >> 10 & 63 {
                32 if number == 1 => {
                    // The last piece of an exchange, or the one that went wrong.
                    if self.wanted.get() == (of, slot) || self.wanted.get().1 == slot && slot != 0 && code != 1 && code != 13 {
                        self.answer.set(Some((code, slot)));
                    }
                }
                32 => self.told(slot, code, word & 0xff_ffff),
                33 if self.wanted.get().0 == of => self.answer.set(Some((code, slot))),
                34 => self.news.set(true),
                _ => {}
            }
        }
        // Also if there was nothing: until it hears this, it never calls again.
        wide(self.running + 0x38, self.events.pa() + 16 * self.at.get() | 8);
        if any {
            self.queue.wake();
        }
    }
}
impl Controller {
    fn sleep(&self, ms: u64) {
        let _ = wait::until(|_| {}, Some(time::now() + ms * MS), || None::<()>);
    }
    fn wait(&self) -> Result<u8, u32> {
        let r = wait::until(|add| add(&self.queue), Some(time::now() + 2000 * MS), || self.answer.get());
        self.wanted.set((0, 0));
        match r {
            Ok((1 | 13, slot)) => Ok(slot),
            Ok((code, _)) => Err(code),
            _ => Err(0),
        }
    }
    /// An order for the controller itself.
    fn order(&self, w: [u32; 4]) -> Result<u8, u32> {
        self.answer.set(None);
        self.wanted.set((self.ring.put(w), 0));
        fence(SeqCst);
        w32(self.bells, 0);
        self.wait()
    }
    /// An exchange with a device: kind and number of the request, two values, and up
    /// to how many bytes it sends back. What is sent to it lies in its page already.
    fn ask(&self, p: &Plugged, kind: u8, request: u8, value: u16, index: usize, len: usize) -> Result<(), u32> {
        let inward = kind & 0x80 != 0;
        self.answer.set(None);
        p.control.put([kind as u32 | (request as u32) << 8 | (value as u32) << 16, index as u32 | (len as u32) << 16, 8, 2 << 10 | 1 << 6 | if len == 0 { 0 } else { 2 + inward as u32 } << 16]);
        if len > 0 {
            p.control.put([p.page.pa() as u32, (p.page.pa() >> 32) as u32, len as u32, 3 << 10 | (inward as u32) << 16]);
        }
        self.wanted.set((p.control.put([0, 0, 0, 4 << 10 | 1 << 5 | ((len == 0 || !inward) as u32) << 16]), p.slot));
        fence(SeqCst);
        w32(self.bells + 4 * p.slot as usize, 1);
        self.wait().map(drop).inspect_err(|_| {
            // It does not know that. The line is stopped then: on again, after it.
            let slot = (p.slot as u32) << 24 | 1 << 16;
            let _ = self.order([0, 0, 0, 14 << 10 | slot]);
            let next = p.control.next();
            let _ = self.order([next as u32, (next >> 32) as u32, 0, 16 << 10 | slot]);
        })
    }
    /// A keyboard or a hub has told something by itself.
    fn told(&self, slot: u8, code: u32, missing: u32) {
        let Some(p) = self.plugged.lock().iter().find(|p| p.slot == slot).cloned() else { return };
        if code != 1 && code != 13 {
            p.broken.set(true);
            self.news.set(true);
            return;
        }
        match p.what.get() {
            What::Keys(_) => {
                let mut b = [0; 8];
                let n = p.size.get().saturating_sub(missing as usize).min(8);
                (0..n).for_each(|i| b[i] = unsafe { p.page.ptr().add(2048 + i).read_volatile() });
                self.keyboard.report(&b);
                if self.keyboard.lights_changed() {
                    self.news.set(true);
                }
                self.listen(&p);
            }
            _ => {
                p.news.set(true);
                self.news.set(true);
            }
        }
    }
    fn listen(&self, p: &Plugged) {
        let to = p.page.pa() + 2048;
        p.line.put([to as u32, (to >> 32) as u32, p.size.get() as u32, 1 << 10 | 1 << 5 | 1 << 2]);
        fence(SeqCst);
        w32(self.bells + 4 * p.slot as usize, p.number.get());
    }

    /// The life of the thread that looks after all this.
    fn watch(&self) {
        let port = |n: usize| self.orders + 0x400 + 16 * (n - 1);
        // These bits are the ones to keep when writing; others do something then.
        const KEEP: u32 = 1 << 9 | 3 << 14 | 7 << 25;
        for n in &self.sockets {
            w32(port(*n), r32(port(*n)) & KEEP | 1 << 9);
        }
        loop {
            let _ = wait::until(|add| add(&self.queue), None, || self.news.get().then_some(()));
            self.news.set(false);
            for n in &self.sockets {
                let s = r32(port(*n));
                let known = |p: &Arc<Plugged>| p.root == *n && p.depth == 0;
                let changed = s & 1 << 17 != 0;
                w32(port(*n), s & (KEEP | 0x7f << 17));
                let old = self.plugged.lock().iter().find(|p| known(p)).cloned();
                if let Some(p) = old.as_ref().filter(|p| changed || p.broken.get()) {
                    self.gone(p);
                    self.news.set(true);
                } else if old.is_none() && s & 1 != 0 {
                    self.sleep(100); // until it sits well
                    w32(port(*n), r32(port(*n)) & KEEP | 1 << 4);
                    let done = (0..50).any(|_| {
                        self.sleep(10);
                        r32(port(*n)) & 1 << 21 != 0
                    });
                    let s = r32(port(*n));
                    w32(port(*n), s & (KEEP | 0x7e << 17));
                    self.sleep(20);
                    if done && s & 2 != 0 {
                        self.come(*n, None, 0, s >> 10 & 15);
                    }
                }
            }
            let hubs: Vec<Arc<Plugged>> = self.plugged.lock().iter().filter(|p| p.news.get()).cloned().collect();
            for h in hubs {
                h.news.set(false);
                if let What::Hub(n) = h.what.get() {
                    (1..=n).for_each(|i| self.hub_socket(&h, i));
                    self.listen(&h);
                }
            }
            if self.keyboard.lights_changed() {
                let l: Vec<_> = self.plugged.lock().iter().filter(|p| matches!(p.what.get(), What::Keys(_))).cloned().collect();
                for p in l {
                    self.lights(&p);
                }
                self.keyboard.lights_done();
            }
            let broken = self.plugged.lock().iter().find(|p| p.broken.get() && p.depth > 0).cloned();
            if let Some(p) = broken {
                // Not gone, or its hub would have said so: once more from the start.
                self.sleep(300);
                self.gone(&p);
                let hub = p.hub.and_then(|(slot, _)| self.plugged.lock().iter().find(|h| h.slot == slot).cloned());
                if let Some(h) = hub {
                    self.hub_socket(&h, p.hub.unwrap().1);
                }
            }
        }
    }
    fn lights(&self, p: &Plugged) {
        if let What::Keys(face) = p.what.get() {
            unsafe { p.page.ptr().write_volatile(self.keyboard.lights()) };
            let _ = self.ask(p, 0x21, 9, 0x200, face as usize, 1);
        }
    }
    /// Is something new in a socket of a hub?
    fn hub_socket(&self, h: &Arc<Plugged>, n: usize) {
        let status = || {
            self.ask(h, 0xa3, 0, 0, n, 4).ok()?;
            Some(unsafe { (h.page.ptr() as *const u32).read_volatile() })
        };
        let Some(s) = status() else { return };
        for bit in (16..21).filter(|b| s >> b & 1 != 0) {
            let _ = self.ask(h, 0x23, 1, bit, n, 0); // seen
        }
        let old = self.plugged.lock().iter().find(|p| p.hub == Some((h.slot, n))).cloned();
        if let Some(p) = &old {
            if s & 1 << 16 == 0 {
                return;
            }
            self.gone(p);
        }
        if s & 1 == 0 || h.depth >= 5 {
            return;
        }
        self.sleep(100);
        if self.ask(h, 0x23, 3, 4, n, 0).is_err() {
            return;
        }
        for _ in 0..50 {
            self.sleep(10);
            let Some(s) = status() else { return };
            if s & 1 << 20 != 0 {
                let _ = self.ask(h, 0x23, 1, 20, n, 0);
                self.sleep(20);
                if s & 2 != 0 {
                    let speed = if s & 1 << 9 != 0 { 2 } else if s & 1 << 10 != 0 { 3 } else { 1 };
                    self.come(h.root, Some(h), n, speed);
                }
                return;
            }
        }
    }
    /// It is not there any more, and neither is what was plugged into it.
    fn gone(&self, p: &Arc<Plugged>) {
        let below: Vec<_> = self.plugged.lock().iter().filter(|x| p.slot != 0 && x.hub.is_some_and(|h| h.0 == p.slot)).cloned().collect();
        below.iter().for_each(|x| self.gone(x));
        self.plugged.lock().retain(|x| !Arc::ptr_eq(x, p));
        if matches!(p.what.get(), What::Keys(_)) {
            self.keyboard.report(&[0; 8]);
        }
        self.drop_slot(p);
    }
    fn drop_slot(&self, p: &Plugged) {
        if p.slot != 0 {
            let _ = self.order([0, 0, 0, 10 << 10 | (p.slot as u32) << 24]);
            unsafe { (self.slots.ptr() as *mut u64).add(p.slot as usize).write_volatile(0) };
        }
    }
    /// Writes a description of the device for the controller: `pieces` are numbers and
    /// the first five words of each endpoint.
    fn describe(&self, p: &Plugged, hub: Option<(usize, u32)>, pieces: &[(u32, [u32; 5])]) -> Option<Frame> {
        let f = Frame::zeroed()?;
        let put = |piece: usize, word: usize, v: u32| unsafe { (f.ptr().add(piece * self.wide) as *mut u32).add(word).write_volatile(v) };
        let last = pieces.iter().map(|x| x.0).max().unwrap_or(1);
        put(0, 1, pieces.iter().fold(1, |m, x| m | 1 << x.0));
        put(1, 0, p.route | p.speed << 20 | (hub.is_some() as u32) << 26 | last << 27);
        put(1, 1, (p.root as u32) << 16 | (hub.map_or(0, |h| h.0) as u32) << 24);
        put(1, 2, p.slow.0 as u32 | (p.slow.1 as u32) << 8 | hub.map_or(0, |h| h.1) << 16);
        for (n, words) in pieces {
            words.iter().enumerate().for_each(|(i, w)| put(*n as usize + 1, i, *w));
        }
        Some(f)
    }
    /// Something new is in a socket, and answers.
    fn come(&self, root: usize, hub: Option<&Arc<Plugged>>, socket: usize, speed: u32) {
        let make = |slot: u8| {
            Some(Plugged {
                root,
                route: hub.map_or(0, |h| h.route | (socket.min(15) as u32) << (4 * h.depth)),
                depth: hub.map_or(0, |h| h.depth + 1),
                speed,
                hub: hub.map(|h| (h.slot, socket)),
                slow: hub.map_or((0, 0), |h| if speed < 3 && h.speed == 3 { (h.slot, socket) } else { h.slow }),
                slot,
                control: Ring::new()?,
                page: Frame::zeroed()?,
                _state: Frame::zeroed()?,
                what: Var::new(What::Other),
                line: Ring::new()?,
                number: Var::new(0),
                size: Var::new(0),
                news: Var::new(false),
                broken: Var::new(false),
            })
        };
        // Tried a few times: some need a while.
        for try_ in 0..3 {
            let Ok(slot) = self.order([0, 0, 0, 9 << 10]) else { break };
            let Some(p) = make(slot) else { return };
            unsafe { (self.slots.ptr() as *mut u64).add(slot as usize).write_volatile(p._state.pa() as u64) };
            let p = Arc::new(p);
            let r = self.meet(&p);
            if matches!(r, Ok(What::Keys(_) | What::Hub(_))) {
                self.plugged.lock().push(p.clone());
                if let Ok(What::Hub(n)) = r {
                    (1..=n).for_each(|i| self.hub_socket(&p, i));
                }
                self.listen(&p);
                return;
            }
            self.drop_slot(&p);
            if r.is_ok() {
                break;
            }
            self.sleep(200 << try_);
        }
        // Remembered, so that it is left alone as long as it stays.
        if let Some(p) = make(0) {
            self.plugged.lock().push(Arc::new(p));
        }
    }
    /// Finds out what it is, and has it ready.
    fn meet(&self, p: &Arc<Plugged>) -> Result<What, u32> {
        let slot = (p.slot as u32) << 24;
        let byte = |i: usize| unsafe { p.page.ptr().add(i).read_volatile() };
        let give = |f: &Frame, kind: u32| self.order([f.pa() as u32, (f.pa() >> 32) as u32, 0, kind << 10 | slot]).map(drop);
        let line = |kind: u32, size: usize, ring: &Ring, pause: u32| [pause << 16, 3 << 1 | kind << 3 | (size as u32) << 16, ring.next() as u32, (ring.next() >> 32) as u32, 8 | if kind == 4 { 0 } else { (size as u32) << 16 }];
        let usual = if p.speed == 3 { 64 } else { 8 };
        let f = self.describe(p, None, &[(1, line(4, usual, &p.control, 0))]).ok_or(0u32)?;
        give(&f, 11)?;
        self.sleep(10);
        self.ask(p, 0x80, 6, 0x100, 0, 8)?;
        let size = byte(7) as usize;
        if size != usual && [8, 16, 32, 64].contains(&size) {
            let f = self.describe(p, None, &[(1, line(4, size, &p.control, 0))]).ok_or(0u32)?;
            give(&f, 13)?;
        }
        // Its first way of working, with all that belongs to it.
        self.ask(p, 0x80, 6, 0x200, 0, 9)?;
        let len = (byte(2) as usize | (byte(3) as usize) << 8).clamp(9, 1024);
        self.ask(p, 0x80, 6, 0x200, 0, len)?;
        let b: Vec<u8> = (0..len).map(byte).collect();
        let (mut at, mut what, mut found) = (0, What::Other, None);
        while at + 2 <= len && b[at] >= 2 && at + b[at] as usize <= len {
            let x = &b[at..at + b[at] as usize];
            match x[1] {
                4 if x.len() >= 9 && found.is_none() => {
                    what = match (x[5], x[6], x[7]) {
                        (3, 1, 1) if x[3] == 0 => What::Keys(x[2] as u16),
                        (9, ..) if x[3] == 0 => What::Hub(0),
                        _ => What::Other,
                    }
                }
                5 if x.len() >= 7 && what != What::Other && found.is_none() && x[2] & 0x80 != 0 && x[3] & 3 == 3 => {
                    found = Some((x[2] as u32 & 15, (x[4] as usize | (x[5] as usize) << 8) & 0x7ff, x[6] as u32));
                }
                _ => {}
            }
            at += b[at] as usize;
        }
        let Some((number, size, every)) = found else { return Ok(What::Other) };
        self.ask(p, 0, 9, b[5] as u16, 0, 0)?;
        let mut hub = None;
        if let What::Hub(_) = what {
            self.ask(p, 0xa0, 6, 0x2900, 0, 8)?;
            let (n, kind, pause) = (byte(2) as usize, byte(3) as u32, byte(5) as u64);
            hub = Some((n, if p.speed == 3 { kind >> 5 & 3 } else { 0 }));
            what = What::Hub(n.min(15));
            for i in 1..=n.min(15) {
                self.ask(p, 0x23, 3, 8, i, 0)?;
            }
            self.sleep(2 * pause + 20);
        }
        // How often it is asked: a power of two of 1/8 ms.
        let pause = if p.speed == 3 { every.clamp(1, 16) - 1 } else { (every.max(1) * 8).ilog2().clamp(3, 10) };
        p.number.set(2 * number + 1);
        p.size.set(size.clamp(1, 1024));
        p.what.set(what);
        let f = self.describe(p, hub, &[(2 * number + 1, line(7, size, &p.line, pause))]).ok_or(0u32)?;
        give(&f, 12)?;
        if let What::Keys(face) = what {
            // The simple kind of message, and only when something changes. Some know only
            // that and refuse to be told.
            let _ = self.ask(p, 0x21, 11, 0, face as usize, 0);
            let _ = self.ask(p, 0x21, 10, 0, face as usize, 0);
            self.lights(p);
            println!("a keyboard is there");
        }
        Ok(what)
    }
}
