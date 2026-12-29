//! The virtual network card.
use super::pci::{r8, Device, Interrupt};
use super::virtio::{Queue, Virtio};
use crate::mm::frame::Frame;
use crate::net::wire::{self, Card};
use crate::sync::Mutex;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

const F_MAC: u64 = 1 << 5;
const F_STATUS: u64 = 1 << 16;
/// Before each packet, in both directions. We ask the card for nothing, so in
/// ours everything is zero.
const HEAD: usize = 12;
/// Packets that wait for a place in the ring. More would only wait longer.
const MOST_WAITING: usize = 2048;

struct Net {
    v: Virtio,
    rx: Queue,
    tx: Queue,
    mac: [u8; 6],
    head: Frame,
    full: Mutex<Vec<Option<Frame>>>,    // given to the card, to be filled
    sending: Mutex<Vec<Option<Frame>>>, // on their way out
    waiting: Mutex<VecDeque<(Frame, usize)>>,
    me: Weak<Net>,
}
impl Net {
    /// Gives the card a page to fill.
    fn offer(&self, f: Frame) {
        if let Some(i) = self.rx.send(&[(f.pa(), wire::PAGE_ROOM, true)]) {
            self.full.lock()[i as usize] = Some(f);
        }
    }
    fn push(&self) {
        let mut any = false;
        while self.tx.next_place().is_some() {
            let Some((f, len)) = self.waiting.lock().pop_front() else { break };
            let Some(i) = self.tx.send(&[(self.head.pa(), HEAD, false), (f.pa(), len, false)]) else {
                self.waiting.lock().push_front((f, len));
                break;
            };
            self.sending.lock()[i as usize] = Some(f);
            any = true;
        }
        if any {
            self.tx.ring();
        }
    }
    fn sent(&self) {
        while let Some((i, _)) = self.tx.done() {
            let f = self.sending.lock()[i as usize].take();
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
        if self.tx.next_place().is_none() {
            self.sent();
        }
        self.push();
        true
    }
}
impl Interrupt for Net {
    fn interrupt(&self) {
        self.v.reason();
        self.sent();
        self.push();
        let Some(me) = self.me.upgrade() else { return };
        // One round of the ring at most: then others get their turn, and the
        // card tells us again.
        let mut any = false;
        for _ in 0..self.rx.size() {
            let Some((i, len)) = self.rx.done() else { break };
            let f = self.full.lock()[i as usize].take();
            let Some(f) = f else { continue };
            if (HEAD + 14..=wire::PAGE_ROOM).contains(&len) {
                let b = unsafe { core::slice::from_raw_parts(f.ptr().add(HEAD), len - HEAD) };
                wire::input(&(me.clone() as Arc<dyn Card>), b);
            }
            self.offer(f);
            any = true;
        }
        if any {
            self.rx.ring();
        }
    }
}
pub fn start_virtual(d: &Device) {
    let Some(v) = Virtio::new(d, F_MAC | F_STATUS) else { return println!("a virtual network card does not start") };
    let mut mac = [0; 6];
    if v.has(F_MAC) {
        mac.iter_mut().enumerate().for_each(|(i, b)| *b = r8(v.own() + i));
    } else {
        crate::random::fill(&mut mac);
        mac[0] = mac[0] & 0xfe | 2; // "made up locally"
    }
    let (Some(rx), Some(tx), Some(head)) = (v.queue(0, 256), v.queue(1, 256), Frame::zeroed()) else { return };
    let none = |n| Mutex::new((0..n).map(|_| None).collect::<Vec<_>>());
    let (full, sending) = (none(rx.size()), none(tx.size()));
    let net = Arc::new_cyclic(|me| Net { v, rx, tx, mac, head, full, sending, waiting: Mutex::new(VecDeque::new()), me: me.clone() });
    d.start(net.clone());
    for _ in 0..net.rx.size() {
        let Some(f) = Frame::zeroed() else { break };
        net.offer(f);
    }
    net.v.ready();
    net.rx.ring();
    wire::add(net);
}
