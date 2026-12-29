//! The only way out of a bucket: a stream of bytes to the program that keeps it,
//! `/dev/wire`. By the standard it is a virtual console without its extras. What
//! travels on it is up to the programs at both ends (init/bucket.go).
use super::pci::Interrupt;
use super::virtio::{Piece, Place, Queue, Virtio};
use crate::errno::*;
use crate::fs::file::{File, Ops, O_NONBLOCK, POLLIN, POLLOUT, POLLRDNORM, POLLWRNORM};
use crate::mm::frame::Frame;
use crate::mm::user::Buf;
use crate::mm::PAGE;
use crate::sync::{Global, Mutex, Var};
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// So many pages travel together.
const TOGETHER: usize = 8;

/// What came: the pages, the first byte nobody has read, and the end.
struct Came {
    pages: Vec<Frame>,
    from: usize,
    end: usize,
}
struct Wire {
    v: Virtio,
    rx: Queue,
    tx: Queue,
    empty: Mutex<Vec<Option<Vec<Frame>>>>, // given away, to be filled
    came: Mutex<VecDeque<Came>>,
    sending: Mutex<Vec<Option<Vec<Frame>>>>,
    full: Var<bool>, // somebody waits for a place to send from
    queue: WaitQueue,
}
static WIRE: Global<Option<Arc<Wire>>> = Global::new(None);

fn pieces(l: &[Frame], len: usize, theirs: bool) -> Vec<Piece> {
    l.iter().enumerate().map(|(i, f)| (f.pa(), PAGE.min(len - i * PAGE), theirs)).collect()
}
impl Wire {
    fn offer(&self, l: Vec<Frame>) {
        if let Some(i) = self.rx.send(&pieces(&l, l.len() * PAGE, true)) {
            self.empty.lock()[i as usize] = Some(l);
        }
    }
    fn sent(&self) {
        while let Some((i, _)) = self.tx.done() {
            let l = self.sending.lock()[i as usize].take();
            drop(l);
        }
    }
    /// Is there a place to send from? If not, we are told once there is.
    fn room(&self) -> bool {
        if self.tx.next_place().is_none() {
            self.sent();
        }
        if self.tx.next_place().is_none() {
            self.full.set(true);
            self.tx.quiet(false);
            self.sent();
        }
        self.tx.next_place().is_some()
    }
    fn read(&self, buf: &mut Buf) -> Res {
        let mut done = 0;
        while buf.left() > 0 {
            // Copying may take a while, so nothing is held meanwhile.
            let Some(mut c) = self.came.lock().pop_front() else { break };
            let (page, at) = (c.from / PAGE, c.from % PAGE);
            let n = (PAGE - at).min(c.end - c.from).min(buf.left());
            let r = buf.put(unsafe { core::slice::from_raw_parts(c.pages[page].ptr().add(at), n) });
            c.from += r.unwrap_or(0);
            done += r.unwrap_or(0);
            if c.from < c.end {
                self.came.lock().push_front(c);
            } else {
                self.offer(c.pages);
                self.rx.ring();
            }
            match r {
                Ok(k) if k == n => {}
                _ if done > 0 => break,
                Ok(_) => return Err(EFAULT),
                Err(e) => return Err(e),
            }
        }
        if done == 0 { Err(EAGAIN) } else { Ok(done) }
    }
    fn write(&self, buf: &mut Buf) -> Res {
        if !self.room() {
            return Err(EAGAIN);
        }
        let len = buf.left().min(TOGETHER * PAGE);
        let l = (0..len.div_ceil(PAGE)).map(|_| Frame::zeroed().ok_or(ENOMEM)).collect::<Res<Vec<_>>>()?;
        for (i, f) in l.iter().enumerate() {
            let n = PAGE.min(len - i * PAGE);
            if buf.take(unsafe { core::slice::from_raw_parts_mut(f.ptr(), n) })? < n {
                return Err(EFAULT);
            }
        }
        // Another thread may have been faster.
        wait::surely(&self.queue, || self.room());
        if let Some(i) = self.tx.send(&pieces(&l, len, false)) {
            self.sending.lock()[i as usize] = Some(l);
        }
        self.tx.ring();
        Ok(len)
    }
}
impl Interrupt for Wire {
    fn interrupt(&self) {
        self.v.reason();
        while let Some((i, len)) = self.rx.done() {
            let l = self.empty.lock()[i as usize].take();
            let Some(pages) = l else { continue };
            let end = len.min(pages.len() * PAGE);
            if end == 0 {
                self.offer(pages);
            } else {
                self.came.lock().push_back(Came { pages, from: 0, end });
            }
        }
        if self.full.get() {
            self.sent();
            if self.tx.next_place().is_some() {
                self.full.set(false);
                self.tx.quiet(true);
            }
        }
        self.queue.wake();
    }
}
pub fn start(d: &Place) {
    let Some(v) = Virtio::new(d, 0) else { return println!("the line out of here does not start") };
    let (Some(rx), Some(tx)) = (v.queue(0, 32), v.queue(1, 64)) else { return };
    let none = |n| Mutex::new((0..n).map(|_| None).collect::<Vec<_>>());
    let (empty, sending) = (none(rx.size()), none(tx.size()));
    let w = Arc::new(Wire { v, rx, tx, empty, came: Mutex::new(VecDeque::new()), sending, full: Var::new(false), queue: WaitQueue::new() });
    d.start(w.clone());
    for _ in 0..w.rx.size() {
        w.offer((0..TOGETHER).map_while(|_| Frame::zeroed()).collect());
    }
    w.tx.quiet(true);
    w.v.ready();
    w.rx.ring();
    *WIRE.get() = Some(w);
}

// ---- /dev/wire ----
struct End(Arc<Wire>);
pub fn open() -> Res<Arc<dyn Ops>> {
    Ok(Arc::new(End(WIRE.get().clone().ok_or(ENXIO)?)))
}
impl End {
    fn again(&self, f: &File, op: impl FnMut() -> Res) -> Res {
        wait::retry(f.flags.get() & O_NONBLOCK != 0, |add| add(&self.0.queue), op)
    }
}
impl Ops for End {
    fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        if buf.left() == 0 { Ok(0) } else { self.again(f, || self.0.read(buf)) }
    }
    fn write(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        if buf.left() == 0 { Ok(0) } else { self.again(f, || self.0.write(buf)) }
    }
    fn poll(&self, _: &File) -> u32 {
        let (r, w) = (!self.0.came.lock().is_empty(), self.0.room());
        (if r { POLLIN | POLLRDNORM } else { 0 }) | if w { POLLOUT | POLLWRNORM } else { 0 }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.0.queue);
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
