//! A connection inside the machine: two channels of bytes, one each way.
//! Unix stream sockets and TCP over loopback both use it.
use super::*;
use crate::fs::pipe::{broken_pipe, Ring};
use crate::sync::Var;
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;

const ROOM: usize = 212_992;
struct Side {
    ring: Ring,
    passed: u64, // bytes read so far
    files: VecDeque<(u64, Vec<Arc<File>>)>, // files travel with the byte at this position
    ended: bool, // the sender is done
    deaf: bool,  // the receiver is gone
    reset: bool,
}
pub struct Channel {
    s: Mutex<Side>,
    pub can_read: WaitQueue,
    pub can_write: WaitQueue,
}
impl Channel {
    fn new() -> Arc<Channel> {
        Arc::new(Channel {
            s: Mutex::new(Side { ring: Ring::new(), passed: 0, files: VecDeque::new(), ended: false, deaf: false, reset: false }),
            can_read: WaitQueue::new(),
            can_write: WaitQueue::new(),
        })
    }
    fn wake(&self) {
        self.can_read.wake();
        self.can_write.wake();
    }
}
/// One end of a connection.
#[derive(Clone)]
pub struct Conn {
    rx: Arc<Channel>,
    tx: Arc<Channel>,
    pub peer: Peer,
    tcp: bool,
    lost: Arc<Var<bool>>, // wrote to a TCP peer that was gone
}
pub fn pair(tcp: bool, a: Peer, b: Peer) -> (Conn, Conn) {
    let (x, y) = (Channel::new(), Channel::new());
    (
        Conn { rx: x.clone(), tx: y.clone(), peer: b, tcp, lost: Arc::new(Var::new(false)) },
        Conn { rx: y, tx: x, peer: a, tcp, lost: Arc::new(Var::new(false)) },
    )
}
impl Conn {
    pub fn send(&self, f: &File, buf: &mut Buf, m: &mut Message, timeout: Option<u64>) -> Res {
        let total = buf.left();
        let nonblock = f.nonblock() || m.flags & MSG_DONTWAIT != 0;
        let deadline = timeout.filter(|_| !nonblock).map(crate::time::deadline);
        let t = &self.tx;
        let mut done = 0;
        loop {
            let mut op = || -> Res {
                let mut s = t.s.lock();
                if s.ended {
                    return Err(EPIPE);
                }
                if s.deaf {
                    if self.tcp && !self.lost.replace(true) {
                        buf.skip(total - done); // gone, as with a real network
                        return Ok(total - done);
                    }
                    return Err(EPIPE);
                }
                if total == 0 {
                    return Ok(0);
                }
                if s.ring.len() >= ROOM {
                    return Err(EAGAIN);
                }
                let at = s.passed + s.ring.len() as u64;
                let n = s.ring.fill(buf, ROOM)?;
                if n > 0 && !m.files.is_empty() {
                    s.files.push_back((at, core::mem::take(&mut m.files)));
                }
                Ok(n)
            };
            let r = if nonblock {
                op()
            } else {
                wait::until(|a| a(&t.can_write), deadline, || match op() {
                    Err(EAGAIN) => None,
                    r => Some(r),
                })
                .unwrap_or_else(|e| Err(if e == ETIMEDOUT { EAGAIN } else { e }))
            };
            match r {
                Ok(n) => {
                    done += n;
                    t.can_read.wake();
                    if done >= total {
                        return Ok(done);
                    }
                }
                Err(_) if done > 0 => return Ok(done),
                Err(EPIPE) if m.flags & MSG_NOSIGNAL == 0 => return Err(broken_pipe()),
                Err(e) => return Err(e),
            }
        }
    }
    pub fn recv(&self, f: &File, buf: &mut Buf, flags: u32, timeout: Option<u64>) -> Res<Received> {
        let nonblock = f.nonblock() || flags & MSG_DONTWAIT != 0;
        let deadline = timeout.filter(|_| !nonblock).map(crate::time::deadline);
        let r = &self.rx;
        let mut out = Received { peer: Some(self.peer), ..Default::default() };
        let want = buf.left();
        loop {
            let mut op = || -> Res<bool> {
                let mut s = r.s.lock();
                if s.ring.len() == 0 {
                    if core::mem::take(&mut s.reset) {
                        return Err(ECONNRESET);
                    }
                    if s.ended || s.deaf {
                        return Ok(true);
                    }
                    return if want == 0 { Ok(true) } else { Err(EAGAIN) };
                }
                // Files go to the read that takes the byte they came with,
                // and a read does not run into the next ones.
                let passed = s.passed;
                let mut limit = usize::MAX;
                if let Some((at, _)) = s.files.front() {
                    if *at == passed && flags & MSG_PEEK == 0 {
                        out.files = s.files.pop_front().unwrap().1;
                    }
                    if let Some((next, _)) = s.files.iter().find(|x| x.0 > passed) {
                        limit = (*next - passed) as usize;
                    }
                }
                let n = if limit < s.ring.len() && limit < buf.left() {
                    let mut tmp = vec![0u8; limit];
                    let k = s.ring.drain(&mut Buf::kernel(tmp.as_mut_ptr(), limit), flags & MSG_PEEK != 0)?;
                    buf.put(&tmp[..k])?
                } else {
                    s.ring.drain(buf, flags & MSG_PEEK != 0)?
                };
                if flags & MSG_PEEK == 0 {
                    s.passed += n as u64;
                }
                out.n += n;
                Ok(flags & MSG_WAITALL == 0 || flags & MSG_PEEK != 0 || out.n >= want || limit != usize::MAX)
            };
            let res = if nonblock {
                op()
            } else {
                wait::until(|a| a(&r.can_read), deadline, || match op() {
                    Err(EAGAIN) => None,
                    r => Some(r),
                })
                .unwrap_or_else(|e| Err(if e == ETIMEDOUT { EAGAIN } else { e }))
            };
            if flags & MSG_PEEK == 0 {
                r.can_write.wake();
            }
            match res {
                Ok(true) => break,
                Ok(false) => continue,
                Err(_) if out.n > 0 => break,
                Err(e) => return Err(e),
            }
        }
        out.full = out.n;
        Ok(out)
    }
    pub fn shutdown(&self, how: u32) {
        if how == 0 || how == 2 {
            self.rx.s.lock().deaf = true;
        }
        if how == 1 || how == 2 {
            self.tx.s.lock().ended = true;
        }
        self.rx.wake();
        self.tx.wake();
    }
    pub fn close(&self) {
        let (left, files) = {
            let mut r = self.rx.s.lock();
            r.deaf = true;
            let l = r.ring.len();
            r.ring.clear();
            (l, core::mem::take(&mut r.files))
        };
        {
            let mut t = self.tx.s.lock();
            t.ended = true;
            if left > 0 {
                t.reset = true;
            }
        }
        self.rx.wake();
        self.tx.wake();
        drop(files);
    }
    pub fn poll(&self) -> u32 {
        let r = self.rx.s.lock();
        let t = self.tx.s.lock();
        let mut e = 0;
        if r.ring.len() > 0 || r.ended || r.deaf || r.reset {
            e |= POLLIN | POLLRDNORM;
        }
        if r.ended || r.deaf {
            e |= POLLRDHUP;
        }
        if t.ring.len() < ROOM / 2 || t.deaf || t.ended {
            e |= POLLOUT | POLLWRNORM;
        }
        if (r.ended && (t.ended || t.deaf) && !self.tcp) || (self.tcp && r.ended && t.ended) {
            e |= POLLHUP;
        }
        if r.reset || (self.tcp && self.lost.get()) {
            e |= POLLERR | POLLHUP;
        }
        e
    }
    pub fn queues(&self, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.rx.can_read);
        add(&self.tx.can_write);
    }
    pub fn waiting(&self) -> usize {
        self.rx.s.lock().ring.len()
    }
    pub fn unsent(&self) -> usize {
        self.tx.s.lock().ring.len()
    }
}
