//! Calls about signals and the timers that send them.
use super::*;
use crate::proc;
use crate::signal::{self, Action, Alt, Info};

pub fn action(a: [usize; 6]) -> Res {
    let s = a[0] as i32;
    if a[3] != 8 || !(1..=64).contains(&s) || a[1] != 0 && (s == signal::SIGKILL || s == signal::SIGSTOP) {
        return Err(EINVAL);
    }
    let t = sched::current();
    let h = t.hand.lock().clone();
    let old = h.lock().get(s);
    if a[1] != 0 {
        let [handler, flags, x, y] = user::get::<[usize; 4]>(a[1])?;
        h.lock().set(s, Action { handler, flags: flags as u64, restorer: x, mask: y as u64 });
        if handler == 1 {
            // An ignored signal does not stay pending either.
            while signal::take(t, signal::bit(s)).is_some() {}
        }
    }
    if a[2] != 0 {
        user::put(a[2], [old.handler, old.flags as usize, old.restorer, old.mask as usize])?;
    }
    Ok(0)
}
pub fn procmask(a: [usize; 6]) -> Res {
    if a[3] != 8 {
        return Err(EINVAL);
    }
    let t = sched::current();
    let old = t.sig.lock().mask;
    if a[1] != 0 {
        let m: u64 = user::get(a[1])?;
        signal::set_mask(
            t,
            match a[0] {
                0 => old | m,
                1 => old & !m,
                2 => m,
                _ => return Err(EINVAL),
            },
        );
    }
    if a[2] != 0 {
        user::put(a[2], old)?;
    }
    Ok(0)
}
pub fn pending(out: usize) -> Res {
    let t = sched::current();
    let set = signal::pending_set(t) & t.sig.lock().mask;
    user::put(out, set)?;
    Ok(0)
}
pub fn suspend(mask: usize) -> Res {
    signal::swap_mask(sched::current(), user::get(mask)?);
    suspend_now()
}
pub fn suspend_now() -> Res {
    match crate::wait::until(|_| {}, None, || None::<()>) {
        Err(ERESTART) => Err(ERESTARTNOHAND),
        _ => Err(EINTR),
    }
}
pub fn timedwait(a: [usize; 6]) -> Res {
    let set: u64 = user::get(a[0])?;
    let deadline = time::opt_deadline(a[2])?;
    let t = sched::current();
    t.sig.lock().wanted = set;
    let r = crate::wait::until(|_| {}, deadline, || signal::take(t, set));
    t.sig.lock().wanted = 0;
    let i = match r {
        Ok(i) => i,
        Err(ETIMEDOUT) => return Err(EAGAIN),
        Err(_) => return Err(EINTR),
    };
    if a[1] != 0 {
        user::write(a[1], &i.bytes())?;
    }
    Ok(i.signo as usize)
}
fn valid(s: i32) -> Res<()> {
    if (0..=64).contains(&s) {
        Ok(())
    } else {
        Err(EINVAL)
    }
}
fn may(p: &proc::Process) -> bool {
    let c = proc::cred();
    // Nobody finds a process outside of its cell.
    if c.has_here(proc::cap::KILL) {
        return true;
    }
    let Some(l) = p.leader() else { return false };
    let o = l.cred.lock().clone();
    c.leads(o.uid) || [c.uid, c.euid].iter().any(|u| *u == o.uid || *u == o.suid)
}
pub fn kill(pid: i32, s: i32) -> Res {
    valid(s)?;
    if pid == i32::MIN {
        return Err(ESRCH);
    }
    let me = &sched::current().proc;
    let i = Info::kill(s, me.pid, 0);
    if pid > 0 {
        let p = proc::process(pid).ok_or(ESRCH)?;
        if !may(&p) {
            return Err(EPERM);
        }
        signal::to_process(&p, i);
        return Ok(0);
    }
    let group = if pid == 0 { me.pgid.get() } else { -pid };
    let mut n = 0;
    let mut denied = false;
    for p in proc::all() {
        let hit = if pid == -1 { p.pid != 1 && p.pid != crate::cell::meant(1) && p.pid != me.pid } else { p.pgid.get() == group };
        if hit && p.status.get().is_none() {
            if may(&p) {
                proc::signal_member(&p, i);
                n += 1;
            } else {
                denied = true;
            }
        }
    }
    if n > 0 {
        Ok(0)
    } else {
        Err(if denied { EPERM } else { ESRCH })
    }
}
/// Without `pid` it is the old call that takes any thread.
pub fn tgkill(pid: Option<i32>, tid: i32, s: i32) -> Res {
    valid(s)?;
    if tid <= 0 || pid.is_some_and(|p| p <= 0) {
        return Err(EINVAL);
    }
    let t = proc::thread(tid).filter(|t| pid.is_none_or(|p| t.proc.pid == crate::cell::meant(p))).ok_or(ESRCH)?;
    if !may(&t.proc) {
        return Err(EPERM);
    }
    signal::to_thread(&t, Info::kill(s, sched::current().proc.pid, -6));
    Ok(0)
}
pub fn queue(pid: i32, tid: Option<i32>, s: i32, at: usize) -> Res {
    valid(s)?;
    if pid <= 0 || tid.is_some_and(|t| t <= 0) {
        return Err(EINVAL);
    }
    let w = user::get::<[u32; 8]>(at)?;
    let mut i = Info::kill(s, crate::cell::meant(w[4] as i32), w[2] as i32);
    i.uid = crate::cell::real_uid(w[5]).unwrap_or(u32::MAX);
    i.value = w[6] as u64 | (w[7] as u64) << 32;
    let p = proc::process(pid).ok_or(ESRCH)?;
    // Only the kernel and `kill` may say that a signal is theirs.
    let code = w[2] as i32;
    if !may(&p) || (code >= 0 || code == -6) && p.pid != sched::current().proc.pid {
        return Err(EPERM);
    }
    match tid {
        Some(t) => signal::to_thread(&proc::thread(t).filter(|t| Arc::ptr_eq(&t.proc, &p)).ok_or(ESRCH)?, i),
        None => signal::to_process(&p, i),
    }
    Ok(0)
}
pub fn pidfd_send(fd: usize, s: i32) -> Res {
    valid(s)?;
    let p = crate::fs::events::pidfd_process(&*file(fd)?)?;
    if p.status.get().is_some() || !crate::cell::sees(&p) {
        return Err(ESRCH);
    }
    if !may(&p) {
        return Err(EPERM);
    }
    signal::to_process(&p, Info::kill(s, sched::current().proc.pid, 0));
    Ok(0)
}
pub fn signalfd(fd: i32, mask: usize, flags: u32) -> Res {
    let m: u64 = user::get(mask)?;
    let m = m & !(signal::bit(signal::SIGKILL) | signal::bit(signal::SIGSTOP));
    if fd >= 0 {
        let f = file(fd as usize)?;
        f.ops.any().downcast_ref::<crate::fs::events::SignalFd>().ok_or(EINVAL)?.mask.set(m);
        return Ok(fd as usize);
    }
    new_fd(crate::fs::events::signalfd(m, flags & O_NONBLOCK), flags)
}
pub fn altstack(sp: usize, new: usize, old: usize) -> Res {
    let t = sched::current();
    let cur = t.sig.lock().alt;
    let on = sp > cur.sp && sp - cur.sp <= cur.size;
    let set = if new != 0 { Some(user::get::<[usize; 3]>(new)?) } else { None };
    if old != 0 {
        let fl = if cur.size == 0 { 2 } else { on as i32 };
        user::put(old, [cur.sp, fl as usize, cur.size])?;
    }
    if let Some([sp, flags, size]) = set {
        if on {
            return Err(EPERM);
        }
        let a = if flags as u32 & 3 == 2 {
            Alt { sp: 0, flags: 2, size: 0 }
        } else {
            if size < 2048 {
                return Err(ENOMEM);
            }
            Alt { sp, flags: 0, size }
        };
        t.sig.lock().alt = a;
    }
    Ok(0)
}
pub fn put_itimer(at: usize, left: u64, every: u64) -> Res {
    let (l, e) = (time::to_spec(left), time::to_spec(every));
    user::put(at, [e[0], e[1], l[0], l[1]])?;
    Ok(0)
}
pub fn alarm(secs: usize) -> Res {
    let t = signal::alarm(&sched::current().proc);
    let (left, _) = t.set((secs > 0).then(|| time::now().saturating_add(time::from_micros(secs as u32 as u64, 0))), 0);
    Ok(left.div_ceil(1_000_000_000) as usize)
}
fn put_timeval(at: usize, left: u64, every: u64) -> Res {
    let f = |n: u64| [(n / 1_000_000_000) as i64, (n % 1_000_000_000).div_ceil(1000) as i64];
    let (e, l) = (f(every), f(left));
    user::put(at, [e[0], e[1], l[0], l[1]])?;
    Ok(0)
}
pub fn getitimer(which: usize, out: usize) -> Res {
    let p = &sched::current().proc;
    let (l, e) = match which {
        0 => signal::alarm(p).left(),
        1 | 2 => p.cpu_clocks[which - 1].get(),
        _ => return Err(EINVAL),
    };
    put_timeval(out, l, e)
}
pub fn setitimer(which: usize, new: usize, old: usize) -> Res {
    let [es, eu, fs, fu] = if new != 0 { user::get::<[i64; 4]>(new)? } else { [0; 4] };
    if [es, eu, fs, fu].iter().any(|v| *v < 0) || eu >= 1_000_000 || fu >= 1_000_000 {
        return Err(EINVAL);
    }
    let (every, first) = (time::from_micros(es as u64, eu as u64), time::from_micros(fs as u64, fu as u64));
    let (l, e) = match which {
        0 => signal::alarm(&sched::current().proc).set((first > 0).then(|| time::now().saturating_add(first)), every),
        1 | 2 => sched::current().proc.cpu_clocks[which - 1].replace((first, every)),
        _ => return Err(EINVAL),
    };
    if old != 0 {
        put_timeval(old, l, e)?;
    }
    Ok(0)
}
pub fn timer_create(clock: i32, ev: usize, out: usize) -> Res {
    let p = sched::current().proc.clone();
    if !matches!(clock, 0..=9 | 11) && clock >= 0 {
        return Err(EINVAL);
    }
    let (signo, value, tid) = if ev == 0 {
        (signal::SIGALRM, None, 0)
    } else {
        let v: u64 = user::get(ev)?;
        let [s, how, tid] = user::get::<[i32; 3]>(ev.wrapping_add(8))?;
        match how {
            0 => (s, Some(v), 0),
            1 => (0, Some(v), 0),
            4 if proc::thread(tid).is_none_or(|t| t.proc.pid != p.pid) => return Err(EINVAL),
            4 => (s, Some(v), tid),
            _ => return Err(EINVAL),
        }
    };
    valid(signo)?;
    let id = signal::new_timer(&p, clock, signo, value, tid);
    user::put(out, id)?;
    Ok(0)
}
fn timer(id: i32) -> Res<Arc<signal::Timer>> {
    sched::current().proc.timers.lock().list.get(&id).cloned().ok_or(EINVAL)
}
pub fn timer_settime(id: i32, flags: u32, new: usize, old: usize) -> Res {
    let t = timer(id)?;
    let [es, en, fs, fn_] = user::get::<[i64; 4]>(new)?;
    let (every, first) = (time::from_spec([es, en])?, time::from_spec([fs, fn_])?);
    let at = (first > 0).then(|| if flags & 1 != 0 { time::to_mono(t.clock, first) } else { time::now().saturating_add(first) });
    let (l, e) = t.set(at, every);
    if old != 0 {
        put_itimer(old, l, e)?;
    }
    Ok(0)
}
pub fn timer_gettime(id: i32, out: usize) -> Res {
    let (l, e) = timer(id)?.left();
    put_itimer(out, l, e)
}
pub fn timer_overrun(id: i32) -> Res {
    let n = timer(id)?.state.lock().overruns;
    Ok(n as usize)
}
pub fn timer_delete(id: i32) -> Res {
    let t = timer(id)?;
    t.set(None, 0);
    sched::current().proc.timers.lock().list.remove(&id);
    Ok(0)
}
