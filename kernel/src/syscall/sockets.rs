//! Calls about sockets.
use super::*;
use crate::net::{self, flight, Message, Received, Socket, MSG_CMSG_CLOEXEC, MSG_CTRUNC, MSG_TRUNC};
use alloc::vec::Vec;

fn sock(f: &File) -> Res<&dyn Socket> {
    f.ops.socket().ok_or(ENOTSOCK)
}
fn address(at: usize, len: usize) -> Res<Vec<u8>> {
    if len > 128 {
        return Err(EINVAL);
    }
    let mut v = vec![0u8; len];
    user::read(at, &mut v)?;
    Ok(v)
}
/// Writes an address and its full length, cut to the room given.
fn put_address(at: usize, len_at: usize, a: &[u8]) -> Res<()> {
    if at == 0 || len_at == 0 {
        return Ok(());
    }
    let room: i32 = user::get(len_at)?;
    if room < 0 {
        return Err(EINVAL);
    }
    user::write(at, &a[..a.len().min(room as usize)])?;
    user::put(len_at, a.len() as i32)
}
pub fn socket(family: i32, kind: i32, proto: i32) -> Res {
    new_fd(net::socket(family, kind, proto)?, kind as u32)
}
pub fn socketpair(family: i32, kind: i32, _proto: i32, out: usize) -> Res {
    if family as u16 != net::AF_UNIX {
        return Err(EOPNOTSUPP);
    }
    let (a, b) = net::unix::pair(kind & 0xf, kind as u32 & O_NONBLOCK)?;
    let x = new_fd(a, kind as u32)?;
    let y = new_fd(b, kind as u32)?;
    user::put(out, [x as i32, y as i32])?;
    Ok(0)
}
pub fn bind(fd: usize, at: usize, len: usize) -> Res {
    let f = file(fd)?;
    sock(&f)?.bind(&f, &address(at, len)?)
}
pub fn listen(fd: usize, backlog: usize) -> Res {
    sock(&*file(fd)?)?.listen(if backlog as i32 <= 0 { 1 } else { backlog as i32 as usize })
}
pub fn connect(fd: usize, at: usize, len: usize) -> Res {
    let f = file(fd)?;
    let (s, to) = (sock(&f)?, address(at, len)?);
    crate::fs::epoll::moving(&f, || s.connect(&f, &to))
}
pub fn accept(fd: usize, at: usize, len: usize, flags: u32) -> Res {
    let f = file(fd)?;
    let n = sock(&f)?.accept(&f, flags)?;
    let peer = sock(&n)?.peer().unwrap_or_default();
    let r = new_fd(n, flags)?;
    if let Err(e) = put_address(at, len, &peer) {
        let _ = files::close(r as i32);
        return Err(e);
    }
    Ok(r)
}
pub fn name(fd: usize, at: usize, len: usize, peer: bool) -> Res {
    let f = file(fd)?;
    let s = sock(&f)?;
    put_address(at, len, &if peer { s.peer()? } else { s.name() })?;
    Ok(0)
}
pub fn sendto(a: [usize; 6]) -> Res {
    let f = file(a[0])?;
    let to = if a[4] != 0 { Some(address(a[4], a[5])?) } else { None };
    sock(&f)?.send(&f, &mut user::Buf::user(a[1], a[2])?, Message { to, files: Default::default(), flags: a[3] as u32 })
}
pub fn recvfrom(a: [usize; 6]) -> Res {
    let f = file(a[0])?;
    let r = sock(&f)?.recv(&f, &mut user::Buf::user(a[1], a[2])?, a[3] as u32)?;
    put_address(a[4], a[5], &r.from)?;
    Ok(if a[3] as u32 & MSG_TRUNC != 0 { r.full } else { r.n })
}
/// struct msghdr: name, namelen, iov, iovlen, control, controllen, flags.
pub fn sendmsg(f: &Arc<File>, at: usize, flags: u32) -> Res {
    let [name, namelen, iov, iovlen, control, clen, _] = user::get::<[usize; 7]>(at)?;
    let to = if name != 0 && namelen as u32 > 0 { Some(address(name, namelen as u32 as usize)?) } else { None };
    let mut files = Vec::new();
    let mut o = 0;
    if clen > 65536 {
        return Err(EINVAL);
    }
    while control != 0 && o + 16 <= clen {
        let len: usize = user::get(control.wrapping_add(o))?;
        let [level, kind] = user::get::<[i32; 2]>(control.wrapping_add(o + 8))?;
        if len < 16 || o + len > clen {
            return Err(EINVAL);
        }
        if level == 1 && kind == 1 {
            for i in 0..(len - 16) / 4 {
                let fd: i32 = user::get(control.wrapping_add(o + 16 + i * 4))?;
                files.push(file(fd as usize)?);
            }
            if files.len() > flight::AT_ONCE {
                return Err(EINVAL);
            }
        }
        o += len.next_multiple_of(8);
    }
    let m = Message { to, files: flight::Files::new(files)?, flags };
    sock(f)?.send(f, &mut user::Buf::iov(iov, iovlen)?, m)
}
pub fn recvmsg(f: &Arc<File>, at: usize, flags: u32) -> Res {
    let [name, _, iov, iovlen, control, clen, _] = user::get::<[usize; 7]>(at)?;
    let s = sock(f)?;
    let r: Received = s.recv(f, &mut user::Buf::iov(iov, iovlen)?, flags)?;
    let mut out_flags = r.flags & MSG_TRUNC;
    put_address(name, if name != 0 { at.wrapping_add(8) } else { 0 }, &r.from)?;
    let mut o = 0;
    let head = |o: usize, len: usize, level: i32, kind: i32| -> Res<()> {
        user::put(control.wrapping_add(o), len)?;
        user::put(control.wrapping_add(o + 8), [level, kind])
    };
    if let (Some(p), true) = (r.peer, s.options().flag(1, 16)) {
        if clen >= o + 28 {
            head(o, 28, 1, 2)?;
            user::put(control.wrapping_add(o + 16), p.seen())?;
            o += 32;
        } else {
            out_flags |= MSG_CTRUNC;
        }
    }
    if !r.files.is_empty() {
        let room = clen.saturating_sub(o + 16) / 4;
        let n = r.files.len().min(room);
        if n < r.files.len() {
            out_flags |= MSG_CTRUNC;
        }
        if n > 0 {
            for (i, x) in r.files.iter().take(n).enumerate() {
                let fd = new_fd(x.clone(), if flags & MSG_CMSG_CLOEXEC != 0 { O_CLOEXEC } else { 0 })?;
                user::put(control.wrapping_add(o + 16 + i * 4), fd as i32)?;
            }
            head(o, 16 + n * 4, 1, 1)?;
            o += (16 + n * 4).next_multiple_of(8);
        }
    }
    user::put(at.wrapping_add(40), o.min(clen))?;
    user::put(at.wrapping_add(48), out_flags)?;
    Ok(if flags & MSG_TRUNC != 0 { r.full } else { r.n })
}
pub fn sendmmsg(a: [usize; 6]) -> Res {
    let f = file(a[0])?;
    let mut done = 0;
    while done < a[2].min(1024) {
        let at = a[1].wrapping_add(done * 64);
        match sendmsg(&f, at, a[3] as u32) {
            Ok(n) => user::put(at.wrapping_add(56), n as u32)?,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
        done += 1;
    }
    Ok(done)
}
pub fn recvmmsg(a: [usize; 6]) -> Res {
    let f = file(a[0])?;
    let mut done = 0;
    while done < a[2].min(1024) {
        let at = a[1].wrapping_add(done * 64);
        // After the first message only take what is already there.
        let fl = a[3] as u32 & !0x10000 | if done > 0 { net::MSG_DONTWAIT } else { 0 };
        match recvmsg(&f, at, fl) {
            Ok(n) => user::put(at.wrapping_add(56), n as u32)?,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
        done += 1;
    }
    Ok(done)
}
pub fn shutdown(fd: usize, how: u32) -> Res {
    if how > 2 {
        return Err(EINVAL);
    }
    sock(&*file(fd)?)?.shutdown(how)
}
/// The level of options that only we have.
const OURS: i32 = crate::cell::CALL as i32;
pub fn setsockopt(fd: usize, level: i32, name: i32, at: usize, len: usize) -> Res {
    let f = file(fd)?;
    let s = sock(&f)?;
    if len > 4096 {
        return Err(EINVAL);
    }
    let mut v = vec![0u8; len];
    user::read(at, &mut v)?;
    let (family, _, _) = s.kind();
    match (level, name) {
        (OURS, 1) => return s.lead(&v).map(|_| 0),
        (OURS, 2) => return s.offer(u32::from_le_bytes(v.try_into().map_err(|_| EINVAL)?)).map(|_| 0),
        (1, 3 | 4 | 28..=30 | 38..=39) => return Err(ENOPROTOOPT),
        (1, _) => {}
        (0 | 6 | 17 | 41, _) if family == net::AF_INET || family == net::AF_INET6 => {}
        (270, _) if family == net::AF_NETLINK => {}
        _ => return Err(if family == net::AF_UNIX { EOPNOTSUPP } else { ENOPROTOOPT }),
    }
    s.options().set(level, name, &v);
    s.option_set();
    Ok(0)
}
pub fn getsockopt(fd: usize, level: i32, name: i32, at: usize, len_at: usize) -> Res {
    let f = file(fd)?;
    let s = sock(&f)?;
    let (family, kind, proto) = s.kind();
    let word = |v: i32| v.to_le_bytes().to_vec();
    let kept = s.options().get(level, name);
    let v = match (level, name) {
        (1, 3) => word(kind),
        (1, 4) => word(s.error()),
        (1, 7 | 8) => word(kept.map_or(212_992, |v| v.first_chunk().map_or(0, |b| i32::from_le_bytes(*b).max(1152).saturating_mul(2)))),
        (1, 17) => {
            s.peer_cred().ok_or(ENOPROTOOPT)?.seen().map(u32::to_le_bytes).concat()
        }
        (1, 13) => kept.unwrap_or(vec![0; 8]),
        (1, 20 | 21) => kept.unwrap_or(vec![0; 16]),
        (1, 30) => word(s.listening() as i32),
        (1, 38) => word(proto),
        (1, 39) => word(family as i32),
        (6, 11) => {
            let mut i = vec![0u8; 104];
            i[0] = if s.peer().is_ok() { 1 } else { 7 };
            i
        }
        (6, 2) => word(65483),
        (6, 4) => kept.unwrap_or_else(|| word(7200)),
        (6, 5) => kept.unwrap_or_else(|| word(75)),
        (6, 6) => kept.unwrap_or_else(|| word(9)),
        (0, 2) => kept.unwrap_or_else(|| word(64)),
        (41, 16) => kept.unwrap_or_else(|| word(64)),
        (1, _) => kept.unwrap_or_else(|| word(0)),
        (0 | 6 | 17 | 41, _) if family != net::AF_UNIX => kept.unwrap_or_else(|| word(0)),
        _ => return Err(if family == net::AF_UNIX { EOPNOTSUPP } else { ENOPROTOOPT }),
    };
    let room: i32 = user::get(len_at)?;
    if room < 0 {
        return Err(EINVAL);
    }
    let n = v.len().min(room as usize);
    user::write(at, &v[..n])?;
    user::put(len_at, n as i32)?;
    Ok(0)
}
