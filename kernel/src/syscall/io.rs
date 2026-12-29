//! Calls that wait for files, and that move data between them.
use super::*;
use crate::fs::{epoll, pipe};
use crate::signal;
use crate::wait::{self, WaitQueue};
use alloc::vec::Vec;

pub fn offset(o: usize) -> Res<u64> {
    if (o as i64) < 0 {
        Err(EINVAL)
    } else {
        Ok(o as u64)
    }
}
pub fn preadv2(a: [usize; 6], write: bool) -> Res {
    let f = file(a[0])?;
    let mut b = user::Buf::iov(a[1], a[2])?;
    let at = if a[3] as i64 == -1 { None } else { Some(offset(a[3])?) };
    if a[5] & !0x1f != 0 {
        return Err(EOPNOTSUPP);
    }
    if write {
        f.write(&mut b, at)
    } else {
        f.read(&mut b, at)
    }
}
/// Runs a waiting call with another signal mask.
pub fn with_mask(mask: usize, size: usize, f: impl FnOnce() -> Res) -> Res {
    if mask != 0 {
        if size != 8 {
            return Err(EINVAL);
        }
        signal::swap_mask(sched::current(), user::get(mask)?);
    }
    let r = f();
    match r {
        Err(ERESTART) => Err(ERESTARTNOHAND),
        r => r,
    }
}
fn wait_files(files: &[(Option<Arc<File>>, u32)], deadline: Option<u64>, ready: impl FnMut() -> Option<usize>) -> Res {
    let r = wait::until(
        |add| {
            for (f, _) in files {
                if let Some(f) = f {
                    f.ops.queues(f, &mut |q: &WaitQueue| add(q));
                }
            }
        },
        deadline,
        ready,
    );
    match r {
        Err(ETIMEDOUT) => Ok(0),
        Err(ERESTART) => Err(ERESTARTNOHAND),
        r => r,
    }
}
pub fn poll(at: usize, n: usize, deadline: Option<u64>) -> Res {
    if n as u64 > crate::proc::limit(crate::proc::RLIMIT_NOFILE) {
        return Err(EINVAL);
    }
    let mut files = Vec::with_capacity(n);
    let mut out = vec![0u16; n];
    let t = sched::current().files();
    for i in 0..n {
        let [fd, ev] = user::get::<[i32; 2]>(at.wrapping_add(i * 8))?;
        let f = if fd < 0 { None } else { t.lock().get(fd).ok().cloned() };
        if fd >= 0 && f.is_none() {
            out[i] = POLLNVAL as u16;
        }
        files.push((f, ev as u32 & 0xffff));
    }
    let r = wait_files(&files, deadline, || {
        let mut c = 0;
        for (i, (f, want)) in files.iter().enumerate() {
            if let Some(f) = f {
                out[i] = (f.poll() & (want | POLLERR | POLLHUP)) as u16;
            }
            c += (out[i] != 0) as usize;
        }
        (c > 0).then_some(c)
    })?;
    for (i, o) in out.iter().enumerate() {
        user::put(at.wrapping_add(i * 8 + 6), *o)?;
    }
    Ok(r)
}
pub fn timeval_deadline(at: usize) -> Res<Option<u64>> {
    if at == 0 {
        return Ok(None);
    }
    let [s, us] = user::get::<[i64; 2]>(at)?;
    if s < 0 || us < 0 {
        return Err(EINVAL);
    }
    Ok(Some(time::deadline(time::from_micros(s as u64, us as u64))))
}
pub fn select(a: [usize; 6], deadline: Option<u64>) -> Res {
    let n = a[0];
    if n > 1 << 20 {
        return Err(EINVAL);
    }
    let words = n.div_ceil(64);
    let mut sets = [vec![0u64; words], vec![0u64; words], vec![0u64; words]];
    for (k, s) in sets.iter_mut().enumerate() {
        if a[1 + k] != 0 {
            for (i, w) in s.iter_mut().enumerate() {
                *w = user::get(a[1 + k].wrapping_add(i * 8))?;
            }
        }
    }
    const WANT: [u32; 3] = [POLLIN | POLLRDNORM | POLLHUP | POLLERR, POLLOUT | POLLWRNORM | POLLERR, POLLPRI];
    let mut files = Vec::new();
    let mut nums = Vec::new();
    let t = sched::current().files();
    for fd in 0..n {
        let mut want = 0;
        for k in 0..3 {
            if sets[k][fd / 64] >> (fd % 64) & 1 != 0 {
                want |= 1 << k;
            }
        }
        if want != 0 {
            files.push((Some(t.lock().get(fd as i32)?.clone()), want));
            nums.push(fd);
        }
    }
    let mut out = [vec![0u64; words], vec![0u64; words], vec![0u64; words]];
    let r = wait_files(&files, deadline, || {
        let mut c = 0;
        for (i, (f, want)) in files.iter().enumerate() {
            let e = f.as_ref().unwrap().poll();
            for k in 0..3 {
                if want >> k & 1 != 0 && e & WANT[k] != 0 {
                    out[k][nums[i] / 64] |= 1 << (nums[i] % 64);
                    c += 1;
                }
            }
        }
        (c > 0).then_some(c)
    })?;
    for k in 0..3 {
        if a[1 + k] != 0 {
            for (i, w) in out[k].iter().enumerate() {
                user::put(a[1 + k].wrapping_add(i * 8), *w)?;
            }
        }
    }
    Ok(r)
}
pub fn epoll_ctl(ep: usize, op: i32, fd: usize, ev: usize) -> Res {
    let e = if op == 2 {
        None
    } else {
        let mut b = [0u8; arch::EPOLL_EVENT_SIZE];
        user::read(ev, &mut b)?;
        Some(arch::epoll_event_from(&b))
    };
    let (ep, f) = (file(ep)?, file(fd)?);
    epoll::control(&ep, op, fd as i32, &f, e)
}
pub fn epoll_wait(ep: usize, out: usize, max: i32, deadline: Option<u64>) -> Res {
    if max <= 0 {
        return Err(EINVAL);
    }
    let f = file(ep)?;
    let v = epoll::wait(&f, max as usize, deadline)?;
    for (i, (e, d)) in v.iter().enumerate() {
        user::write(out.wrapping_add(i * arch::EPOLL_EVENT_SIZE), &arch::epoll_event(*e, *d))?;
    }
    Ok(v.len())
}
pub fn timerfd_settime(a: [usize; 6]) -> Res {
    let [es, en, fs, fn_] = user::get::<[i64; 4]>(a[2])?;
    let (every, first) = (time::from_spec([es, en])?, time::from_spec([fs, fn_])?);
    let (l, e) = crate::fs::events::timerfd_set(&*file(a[0])?, Some((first, every, a[1] & 1 != 0)))?;
    if a[3] != 0 {
        signals::put_itimer(a[3], l, e)?;
    }
    Ok(0)
}

/// Copies from a file through a buffer in the kernel. The offsets are None for
/// "at the file's own position". Of what cannot go back, like a pipe, nothing may
/// be read here: it would be lost where the other end does not take it.
fn transfer(from: &File, to: &File, mut foff: Option<u64>, mut toff: Option<u64>, len: usize) -> Res {
    let mut done = 0;
    let mut b = vec![0u8; len.min(65536)];
    while done < len {
        let want = (len - done).min(b.len());
        let n = match from.read(&mut user::Buf::kernel(b.as_mut_ptr(), want), foff) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        };
        let mut put = 0;
        while put < n {
            match to.write(&mut user::Buf::kernel(b[put..].as_mut_ptr(), n - put), toff) {
                Ok(k) => {
                    put += k;
                    if let Some(o) = &mut toff {
                        *o += k as u64;
                    }
                }
                Err(e) => {
                    // What was read but not written goes back.
                    if foff.is_none() {
                        from.pos.set(from.pos.get().saturating_sub((n - put) as u64));
                    }
                    return if done + put > 0 { Ok(done + put) } else { Err(e) };
                }
            }
        }
        if let Some(o) = &mut foff {
            *o += n as u64;
        }
        done += n;
        if n < want {
            break;
        }
    }
    Ok(done)
}
pub fn sendfile(out: usize, inp: usize, off: usize, len: usize) -> Res {
    let (o, i) = (file(out)?, file(inp)?);
    if !i.ops.seekable() {
        return Err(EINVAL);
    }
    let len = len.min(0x7fff_f000);
    let at = if off != 0 { Some(offset(user::get::<usize>(off)?)?) } else { None };
    let n = transfer(&i, &o, at, None, len)?;
    if let Some(a) = at {
        user::put(off, a + n as u64)?;
    }
    Ok(n)
}
pub fn copy_range(a: [usize; 6]) -> Res {
    let (i, o) = (file(a[0])?, file(a[2])?);
    let get = |p: usize| -> Res<Option<u64>> { Ok(if p != 0 { Some(user::get(p)?) } else { None }) };
    let (x, y) = (get(a[1])?, get(a[3])?);
    if !i.ops.seekable() || !o.ops.seekable() {
        return Err(EINVAL);
    }
    let n = transfer(&i, &o, x, y, a[4].min(0x7fff_f000))?;
    if let Some(x) = x {
        user::put(a[1], x + n as u64)?;
    }
    if let Some(y) = y {
        user::put(a[3], y + n as u64)?;
    }
    Ok(n)
}
/// Moves bytes into a pipe or out of one, one round at a time. None get lost:
/// into a pipe go no more than there is room for, and what the other end does not
/// take from one goes back to its front.
pub fn splice(a: [usize; 6]) -> Res {
    let (i, o) = (file(a[0])?, file(a[2])?);
    let get = |p: usize| -> Res<Option<u64>> { Ok(if p != 0 { Some(user::get(p)?) } else { None }) };
    let (x, y) = (get(a[1])?, get(a[3])?);
    let (from, to) = (pipe::of(&i), pipe::of(&o));
    if from.is_some() && x.is_some() || to.is_some() && y.is_some() {
        return Err(ESPIPE);
    }
    if from.is_some_and(|f| to.is_some_and(|t| f.same(t))) {
        return Err(EINVAL);
    }
    i.can_read()?;
    o.can_write()?;
    let nonblock = a[5] & 2 != 0; // about the pipes only
    let mut b = vec![0u8; a[4].min(65536)];
    if b.is_empty() {
        return Ok(0);
    }
    let read = |b: &mut [u8]| {
        let mut buf = user::Buf::kernel(b.as_mut_ptr(), b.len());
        match from {
            Some(p) => p.take(nonblock || i.nonblock(), &mut buf),
            None => i.read(&mut buf, x),
        }
    };
    let n = if let Some(to) = to {
        let room = to.room(nonblock || o.nonblock())?.min(b.len());
        let n = read(&mut b[..room])?;
        to.put(&b[..n]);
        n
    } else {
        let from = from.ok_or(EINVAL)?;
        let n = read(&mut b)?;
        if n == 0 {
            return Ok(0);
        }
        let r = o.write(&mut user::Buf::kernel(b.as_mut_ptr(), n), y);
        from.unread(&b[r.unwrap_or(0)..n]);
        r?
    };
    if let Some(x) = x {
        user::put(a[1], x + n as u64)?;
    }
    if let Some(y) = y {
        user::put(a[3], y + n as u64)?;
    }
    Ok(n)
}
