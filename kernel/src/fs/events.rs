//! Files that stand for events: eventfd, timerfd, signalfd, pidfd.
use super::file::*;
use super::*;
use crate::proc::Process;
use crate::sched;
use crate::signal;
use crate::time::{self, Alarm, TimerId, What};
use crate::wait::{self, WaitQueue};

struct Counter {
    n: Var<u64>,
    single: bool,
    q: WaitQueue,
}
pub fn eventfd(n: u64, single: bool, flags: u32) -> Arc<File> {
    anon_file(Arc::new(Counter { n: Var::new(n), single, q: WaitQueue::new() }), "eventfd", flags | O_RDWR)
}
impl Ops for Counter {
    fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        if buf.left() < 8 {
            return Err(EINVAL);
        }
        let v = wait::retry(f.nonblock(), |a| a(&self.q), || {
            let n = self.n.get();
            if n == 0 {
                return Err(EAGAIN);
            }
            let v = if self.single { 1 } else { n };
            self.n.set(n - v);
            Ok(v)
        })?;
        self.q.wake();
        buf.put(&v.to_le_bytes())
    }
    fn write(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        let mut b = [0u8; 8];
        if buf.take(&mut b)? < 8 {
            return Err(EINVAL);
        }
        let v = u64::from_le_bytes(b);
        if v == u64::MAX {
            return Err(EINVAL);
        }
        wait::retry(f.nonblock(), |a| a(&self.q), || {
            let n = self.n.get();
            if u64::MAX - 1 - n < v {
                return Err(EAGAIN);
            }
            self.n.set(n + v);
            Ok(())
        })?;
        self.q.wake();
        Ok(8)
    }
    fn poll(&self, _: &File) -> u32 {
        (if self.n.get() > 0 { POLLIN } else { 0 }) | (if self.n.get() < u64::MAX - 1 { POLLOUT } else { 0 })
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.q);
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}

#[derive(Default)]
struct TimerState {
    next: Option<TimerId>,
    every: u64,
    ticks: u64,
}
struct TimerFd {
    clock: i32,
    s: Mutex<TimerState>,
    q: WaitQueue,
}
struct TimerFront(Arc<TimerFd>);
impl Alarm for TimerFd {
    fn ring(self: Arc<Self>) {
        let (at, every) = {
            let mut s = self.s.lock();
            (s.next.take().map_or(0, |n| n.0), s.every)
        };
        let mut n = 1;
        if every > 0 {
            n += time::now().saturating_sub(at) / every;
            let id = time::add(at.saturating_add(n.saturating_mul(every)), What::Ring(self.clone()));
            self.s.lock().next = Some(id);
        }
        self.s.lock().ticks += n;
        self.q.wake();
    }
}
pub fn timerfd(clock: i32, flags: u32) -> Res<Arc<File>> {
    if !matches!(clock, 0 | 1 | 7 | 8 | 9) {
        return Err(EINVAL);
    }
    let t = Arc::new(TimerFd { clock, s: Default::default(), q: WaitQueue::new() });
    Ok(anon_file(Arc::new(TimerFront(t)), "timerfd", flags | O_RDWR))
}
/// Returns the old setting as (time left, interval).
pub fn timerfd_set(f: &File, new: Option<(u64, u64, bool)>) -> Res<(u64, u64)> {
    let t = &f.ops.any().downcast_ref::<TimerFront>().ok_or(EINVAL)?.0;
    let old = {
        let s = t.s.lock();
        (s.next.map_or(0, |n| n.0.saturating_sub(time::now()).max(1)), s.every)
    };
    if let Some((first, every, absolute)) = new {
        let prev = t.s.lock().next.take();
        if let Some(p) = prev {
            time::remove(p);
        }
        let next = (first != 0).then(|| {
            let at = if absolute { time::to_mono(t.clock, first) } else { time::now().saturating_add(first) };
            time::add(at, What::Ring(t.clone()))
        });
        *t.s.lock() = TimerState { next, every, ticks: 0 };
    }
    Ok(old)
}
impl Ops for TimerFront {
    fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        if buf.left() < 8 {
            return Err(EINVAL);
        }
        let v = wait::retry(f.nonblock(), |a| a(&self.0.q), || {
            let mut s = self.0.s.lock();
            if s.ticks == 0 {
                return Err(EAGAIN);
            }
            Ok(core::mem::take(&mut s.ticks))
        })?;
        buf.put(&v.to_le_bytes())
    }
    fn poll(&self, _: &File) -> u32 {
        if self.0.s.lock().ticks > 0 {
            POLLIN
        } else {
            0
        }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.0.q);
    }
    fn close(&self, _: &File) {
        let n = self.0.s.lock().next.take();
        if let Some(n) = n {
            time::remove(n);
        }
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}

pub struct SignalFd {
    pub mask: Var<u64>,
    proc: Arc<Process>,
}
pub fn signalfd(mask: u64, flags: u32) -> Arc<File> {
    anon_file(Arc::new(SignalFd { mask: Var::new(mask), proc: sched::current().proc.clone() }), "signalfd", flags | O_RDWR)
}
impl Ops for SignalFd {
    fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
        if buf.left() < 128 {
            return Err(EINVAL);
        }
        let t = sched::current();
        let mut done = 0;
        while buf.left() >= 128 {
            let r = wait::retry(f.nonblock() || done > 0, |a| a(&t.proc.sig_event), || signal::take(t, self.mask.get()).ok_or(EAGAIN));
            let i = match r {
                Ok(i) => i,
                Err(_) if done > 0 => break,
                Err(e) => return Err(e),
            };
            let mut b = [0u8; 128];
            b[0..4].copy_from_slice(&i.signo.to_le_bytes());
            b[8..12].copy_from_slice(&i.code.to_le_bytes());
            b[12..16].copy_from_slice(&i.pid.to_le_bytes());
            b[16..20].copy_from_slice(&i.uid.to_le_bytes());
            if i.signo == signal::SIGCHLD {
                b[40..44].copy_from_slice(&(i.value as u32).to_le_bytes());
            } else {
                b[44..48].copy_from_slice(&(i.value as u32).to_le_bytes());
                b[48..56].copy_from_slice(&i.value.to_le_bytes());
            }
            b[72..80].copy_from_slice(&(i.addr as u64).to_le_bytes());
            done += buf.put(&b)?;
        }
        Ok(done)
    }
    fn poll(&self, _: &File) -> u32 {
        if signal::pending_set(sched::current()) & self.mask.get() != 0 {
            POLLIN
        } else {
            0
        }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.proc.sig_event);
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}

pub struct PidFd(pub Arc<Process>);
pub fn pidfd(p: Arc<Process>, flags: u32) -> Arc<File> {
    anon_file(Arc::new(PidFd(p)), "[pidfd]", flags | O_RDWR)
}
pub fn pidfd_process(f: &File) -> Res<Arc<Process>> {
    if let Some(p) = f.ops.any().downcast_ref::<PidFd>() {
        return Ok(p.0.clone());
    }
    // A process's folder in /proc stands for it too.
    if f.dentry.inode.stat().dev == super::procfs::DEVICE {
        if let Some(p) = core::str::from_utf8(&f.dentry.name()).ok().and_then(|n| n.parse().ok()).and_then(crate::proc::process) {
            return Ok(p);
        }
    }
    Err(EBADF)
}
impl Ops for PidFd {
    fn poll(&self, _: &File) -> u32 {
        if self.0.status.get().is_some() {
            POLLIN | POLLRDNORM
        } else {
            0
        }
    }
    fn queues(&self, _: &File, add: &mut dyn FnMut(&WaitQueue)) {
        add(&self.0.ended);
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
