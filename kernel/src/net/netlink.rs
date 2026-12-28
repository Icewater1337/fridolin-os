//! The route family of netlink, as far as programs ask it for the list of
//! network cards and addresses. There is one card: lo.
use super::*;
use crate::socket_ops;
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;

pub struct Netlink {
    kind: i32,
    inbox: Mutex<VecDeque<Vec<u8>>>,
    q: WaitQueue,
    options: Options,
    pid: u32,
}
impl Netlink {
    pub fn new(kind: i32) -> Arc<Netlink> {
        let pid = crate::sched::current().proc.pid as u32;
        Arc::new(Netlink { kind, inbox: Mutex::new(VecDeque::new()), q: WaitQueue::new(), options: Options::new(), pid })
    }
    fn message(&self, kind: u16, seq: u32, body: &[u8]) -> Vec<u8> {
        let mut v = (16 + body.len() as u32).to_le_bytes().to_vec();
        v.extend_from_slice(&kind.to_le_bytes());
        v.extend_from_slice(&2u16.to_le_bytes()); // one of several
        v.extend_from_slice(&seq.to_le_bytes());
        v.extend_from_slice(&self.pid.to_le_bytes());
        v.extend_from_slice(body);
        v.resize(v.len().next_multiple_of(4), 0);
        v
    }
    fn answer(&self, kind: u16, flags: u16, seq: u32, body: &[u8]) {
        let attr = |v: &mut Vec<u8>, k: u16, d: &[u8]| {
            v.extend_from_slice(&(4 + d.len() as u16).to_le_bytes());
            v.extend_from_slice(&k.to_le_bytes());
            v.extend_from_slice(d);
            v.resize(v.len().next_multiple_of(4), 0);
        };
        let mut out = Vec::new();
        let family = body.first().copied().unwrap_or(0);
        match kind {
            18 => {
                // RTM_GETLINK
                let mut b = vec![0, 0];
                b.extend_from_slice(&772u16.to_le_bytes());
                b.extend_from_slice(&1i32.to_le_bytes());
                b.extend_from_slice(&0x10049u32.to_le_bytes());
                b.extend_from_slice(&0u32.to_le_bytes());
                attr(&mut b, 3, b"lo\0");
                attr(&mut b, 4, &65536u32.to_le_bytes());
                attr(&mut b, 1, &[0; 6]);
                attr(&mut b, 2, &[0; 6]);
                out.push(self.message(16, seq, &b));
            }
            22 => {
                // RTM_GETADDR
                if family == 0 || family == 2 {
                    let mut b = vec![2, 8, 0x80, 254];
                    b.extend_from_slice(&1u32.to_le_bytes());
                    attr(&mut b, 1, &[127, 0, 0, 1]);
                    attr(&mut b, 2, &[127, 0, 0, 1]);
                    attr(&mut b, 3, b"lo\0");
                    out.push(self.message(20, seq, &b));
                }
                if family == 0 || family == 10 {
                    let mut one = [0u8; 16];
                    one[15] = 1;
                    let mut b = vec![10, 128, 0x80, 254];
                    b.extend_from_slice(&1u32.to_le_bytes());
                    attr(&mut b, 1, &one);
                    out.push(self.message(20, seq, &b));
                }
            }
            26 => {} // routes: none
            _ => {
                let mut b = (-EOPNOTSUPP.0).to_le_bytes().to_vec();
                b.extend_from_slice(&[0; 16]);
                self.inbox.lock().push_back(self.message(2, seq, &b));
                self.q.wake();
                return;
            }
        }
        let mut all: Vec<u8> = out.concat();
        if flags & 0x300 != 0 {
            all.extend(self.message(3, seq, &0i32.to_le_bytes()));
        }
        self.inbox.lock().push_back(all);
        self.q.wake();
    }
}
impl Socket for Netlink {
    fn kind(&self) -> (u16, i32, i32) {
        (AF_NETLINK, self.kind, 0)
    }
    fn bind(&self, _f: &File, _addr: &[u8]) -> Res {
        Ok(0)
    }
    fn connect(&self, _f: &File, _addr: &[u8]) -> Res {
        Ok(0)
    }
    fn name(&self) -> Vec<u8> {
        let mut v = vec![AF_NETLINK as u8, 0, 0, 0];
        v.extend_from_slice(&self.pid.to_le_bytes());
        v.extend_from_slice(&[0; 4]);
        v
    }
    fn send(&self, _f: &File, buf: &mut Buf, _m: Message) -> Res {
        let d = buf.take_all()?;
        let mut at = 0;
        while at + 16 <= d.len() {
            let len = u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as usize;
            if len < 16 || at + len > d.len() {
                break;
            }
            let u16at = |o: usize| u16::from_le_bytes([d[at + o], d[at + o + 1]]);
            let seq = u32::from_le_bytes(d[at + 8..at + 12].try_into().unwrap());
            self.answer(u16at(4), u16at(6), seq, &d[at + 16..at + len]);
            at += len.next_multiple_of(4);
        }
        Ok(d.len())
    }
    fn recv(&self, f: &File, buf: &mut Buf, flags: u32) -> Res<Received> {
        wait::retry(f.nonblock() || flags & MSG_DONTWAIT != 0, |a| a(&self.q), || {
            let mut q = self.inbox.lock();
            let d = q.front().ok_or(EAGAIN)?;
            let n = buf.put(d)?;
            let mut from = vec![AF_NETLINK as u8, 0];
            from.resize(12, 0);
            let r = Received { n, full: d.len(), from, flags: if n < d.len() { MSG_TRUNC } else { 0 }, ..Default::default() };
            if flags & MSG_PEEK == 0 {
                q.pop_front();
            }
            Ok(r)
        })
    }
    fn options(&self) -> &Options {
        &self.options
    }
}
impl Ops for Netlink {
    socket_ops!();
    fn poll(&self, _: &File) -> u32 {
        POLLOUT | if self.inbox.lock().is_empty() { 0 } else { POLLIN | POLLRDNORM }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.q);
    }
}
