//! Calls about files and their names.
use super::*;
use crate::arch::{O_DIRECTORY, O_NOFOLLOW};
use crate::cell;
use crate::fs::locks::{self, Lock, Owner};
use crate::fs::{self, notify, pipe as pipes, ram::Ram, Attr, Found, New, Rename, Spot, Stat, S_IFDIR, S_IFMT, S_IFREG};
use crate::mm::{space, PAGE};
use crate::proc;
use alloc::vec::Vec;

const AT_NOFOLLOW: u32 = 0x100;
const AT_FOLLOW: u32 = 0x400;
const AT_EMPTY: u32 = 0x1000;

fn start(dir: i32, path: &[u8]) -> Res<(fs::Place, Spot)> {
    let p = sched::current().place();
    let s = if dir == AT_FDCWD || path.first() == Some(&b'/') { p.cwd.clone() } else { file(dir as usize)?.spot.clone() };
    if !path.is_empty() && s.is_foreign() {
        return Err(EACCES);
    }
    Ok((p, s))
}
fn find(dir: i32, path: &[u8], follow: bool) -> Res<Found> {
    let (p, s) = start(dir, path)?;
    fs::follow(&p, s, path, follow)
}
fn get(dir: i32, addr: usize, flags: u32) -> Res<Spot> {
    let path = if addr == 0 && flags & AT_EMPTY != 0 { Vec::new() } else { user::path(addr)? };
    if path.is_empty() && flags & AT_EMPTY != 0 {
        return Ok(start(dir, b"")?.1);
    }
    find(dir, &path, flags & AT_NOFOLLOW == 0)?.get()
}
pub fn path_only(addr: usize) -> Res<Spot> {
    get(AT_FDCWD, addr, 0)
}
fn cut(d: &Spot, len: u64) -> Res<()> {
    let old = d.inode.stat().size;
    fs::file::may_grow(&d.inode, len)?;
    d.inode.truncate(len)?;
    if len < old {
        space::file_cut(&d.inode, len.div_ceil(PAGE as u64));
    }
    notify::dentry_event(d, notify::MODIFY);
    Ok(())
}
pub fn open(dir: i32, path: usize, flags: u32, mode: u32) -> Res {
    let path = user::path(path)?;
    let cred = proc::cred();
    let place = sched::current().place();
    if flags & O_TMPFILE != 0 && flags & O_DIRECTORY != 0 {
        let d = find(dir, &path, true)?.get()?;
        if !d.is_dir() {
            return Err(ENOTDIR);
        }
        d.writable()?;
        let (uid, gid) = cred.new_owner(&d.inode.stat());
        let i = d.inode.nameless(mode & 0o7777 & !place.umask, uid, gid)?;
        let l = fs::label(i, format!("/tmp/#{} (deleted)", fs::new_ino()));
        return new_fd(File::open(&l, flags & !(O_TMPFILE | O_DIRECTORY))?, flags);
    }
    let excl = flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL;
    let f = find(dir, &path, flags & O_NOFOLLOW == 0 && !excl)?;
    let (d, made) = match &f.spot {
        Some(d) => {
            if excl {
                return Err(EEXIST);
            }
            (d.clone(), false)
        }
        None => {
            if flags & O_CREAT == 0 || flags & O_PATH != 0 {
                return Err(ENOENT);
            }
            if f.slash {
                return Err(EISDIR);
            }
            match fs::create(&f, New::File, mode & 0o7777 & !place.umask) {
                Ok(d) => (d, true),
                // Another program was faster.
                Err(EEXIST) if !excl => (find(dir, &path, flags & O_NOFOLLOW == 0)?.get()?, false),
                Err(e) => return Err(e),
            }
        }
    };
    let st = d.inode.stat();
    let kind = st.mode & S_IFMT;
    if kind == fs::S_IFLNK && flags & O_PATH == 0 {
        return Err(ELOOP);
    }
    if flags & O_DIRECTORY != 0 && kind != S_IFDIR {
        return Err(ENOTDIR);
    }
    if flags & O_PATH != 0 {
        return new_fd(File::open(&d, flags)?, flags);
    }
    let acc = flags & O_ACCMODE;
    if kind == S_IFDIR && (acc != 0 || flags & O_CREAT != 0) {
        return Err(EISDIR);
    }
    if !made {
        cred.check(&st, if acc == O_WRONLY { 2 } else if acc == O_RDWR { 6 } else { 4 })?;
    }
    if kind == S_IFREG && !made && (acc != 0 || flags & O_TRUNC != 0) {
        d.writable()?;
    }
    if flags & O_TRUNC != 0 && kind == S_IFREG && !made {
        cut(&d, 0)?;
    }
    new_fd(File::open(&d, flags)?, flags)
}
pub fn openat2(dir: i32, path: usize, how: usize, size: usize) -> Res {
    if size < 24 {
        return Err(EINVAL);
    }
    let [flags, mode, resolve] = user::get::<[u64; 3]>(how)?;
    if resolve != 0 {
        return Err(ENOSYS); // callers fall back to openat
    }
    open(dir, path, flags as u32, mode as u32)
}
pub fn close(fd: i32) -> Res {
    let t = sched::current();
    let f = t.files().lock().take(fd)?;
    locks::closed(&f, t.proc.pid);
    crate::net::flight::closed(&f);
    Ok(0)
}
pub fn close_range(first: usize, last: usize, flags: u32) -> Res {
    if first > last {
        return Err(EINVAL);
    }
    let t = sched::current();
    if flags & 2 != 0 {
        let own = t.files().lock().clone();
        let old = t.files.lock().replace(Arc::new(Mutex::new(own)));
        drop(old);
    }
    let nums = t.files().lock().numbers();
    for n in nums {
        if (n as usize) < first || n as usize > last {
            continue;
        }
        if n % 64 == 0 {
            crate::smp::rest();
        }
        if flags & 4 != 0 {
            *t.files().lock().cloexec(n)? = true;
        } else {
            close(n)?;
        }
    }
    Ok(0)
}
pub fn lseek(f: &File, off: i64, whence: u32) -> Res {
    if !f.ops.seekable() {
        return Err(ESPIPE);
    }
    let size = f.ops.size().unwrap_or_else(|| f.spot.inode.stat().size) as i64;
    let base = match whence {
        0 => 0,
        1 => f.pos.get() as i64,
        2 => size,
        3 | 4 => {
            if off < 0 || off >= size {
                return Err(ENXIO);
            }
            let to = if whence == 3 { off } else { size };
            f.pos.set(to as u64);
            return Ok(to as usize);
        }
        _ => return Err(EINVAL),
    };
    let to = base.checked_add(off).ok_or(EOVERFLOW)?;
    if to < 0 {
        return Err(EINVAL);
    }
    f.pos.set(to as u64);
    if to == 0 {
        *f.listing.lock() = None;
    }
    Ok(to as usize)
}
/// `to` set: that number. flags bit 31: dup2, where both may be the same.
pub fn dup(from: usize, to: Option<i32>, flags: u32) -> Res {
    let f = file(from)?;
    let t = sched::current().files();
    match to {
        None => {
            let r = t.lock().add(f, 0, false);
            r.map(|n| n as usize)
        }
        Some(n) => {
            if n as usize == from {
                return if flags >> 31 != 0 { Ok(from) } else { Err(EINVAL) };
            }
            let old = t.lock().set(n, f, flags & O_CLOEXEC != 0)?;
            if let Some(o) = old {
                locks::closed(&o, sched::current().proc.pid);
            }
            Ok(n as usize)
        }
    }
}
pub fn fcntl(fd: usize, cmd: i32, arg: usize) -> Res {
    let f = file(fd)?;
    let t = sched::current().files();
    match cmd {
        0 | 1030 => {
            let r = t.lock().add(f, arg, cmd == 1030);
            r.map(|n| n as usize)
        }
        1 => {
            let c = *t.lock().cloexec(fd as i32)?;
            Ok(c as usize)
        }
        2 => {
            *t.lock().cloexec(fd as i32)? = arg & 1 != 0;
            Ok(0)
        }
        3 => Ok((f.flags.get() | if f.flags.get() & O_PATH == 0 && cfg!(target_arch = "x86_64") { crate::arch::O_LARGEFILE } else { 0 }) as usize),
        4 => {
            let keep = O_APPEND | O_NONBLOCK | crate::arch::O_DIRECT | 0o20000;
            f.flags.set(f.flags.get() & !keep | arg as u32 & keep);
            Ok(0)
        }
        5..=7 | 36..=38 => range_lock(&f, cmd, arg),
        8 | 10 | 15 => {
            f.owner.set(arg as i32);
            Ok(0)
        }
        9 => Ok(f.owner.get() as usize),
        11 | 16 => Ok(0),
        1031 => pipes::size(&f, Some(arg)),
        1032 => pipes::size(&f, None),
        1033 | 1034 => Ok(0), // seals of a memfd: none
        1024..=1026 => Ok(if cmd == 1025 { 2 } else { 0 }),
        _ => Err(EINVAL),
    }
}
fn range_lock(f: &Arc<File>, cmd: i32, arg: usize) -> Res {
    let own = cmd >= 36; // locks of the open file, not of the process
    let head = user::get::<[i16; 2]>(arg)?;
    let [start, len] = user::get::<[i64; 2]>(arg.wrapping_add(8))?;
    let base = match head[1] {
        0 => 0,
        1 => f.pos.get() as i64,
        2 => f.spot.inode.stat().size as i64,
        _ => return Err(EINVAL),
    };
    let at = base as i128 + start as i128;
    let (s, e) = match len {
        0 => (at, i64::MAX as i128),
        l if l > 0 => (at, at + l as i128 - 1),
        l => (at + l as i128, at - 1),
    };
    if s > i64::MAX as i128 || e > i64::MAX as i128 {
        return Err(EOVERFLOW);
    }
    if s < 0 {
        return Err(EINVAL);
    }
    let pid = sched::current().proc.pid;
    let owner = if own { Owner::File(f.id) } else { Owner::Process(pid) };
    let l = Lock { owner, write: head[0] == 1, start: s as u64, end: e as u64, pid: if own { -1 } else { pid } };
    match cmd {
        5 | 36 => {
            match locks::conflict(f, &l) {
                Some(c) => {
                    user::put(arg, [if c.write { 1i16 } else { 0 }, 0])?;
                    let len = if c.end >= i64::MAX as u64 { 0 } else { (c.end - c.start + 1) as i64 };
                    user::put(arg.wrapping_add(8), [c.start as i64, len])?;
                    user::put(arg.wrapping_add(24), if c.pid < 0 || proc::process(c.pid).is_some() { cell::seen(c.pid) } else { 0 })?;
                }
                None => user::put(arg, 2i16)?,
            }
            Ok(0)
        }
        _ => match head[0] {
            0 => f.can_read().and_then(|_| locks::lock(f, l, cmd == 7 || cmd == 38)),
            1 => f.can_write().and_then(|_| locks::lock(f, l, cmd == 7 || cmd == 38)),
            2 => {
                locks::unlock(f, owner, s as u64, e as u64);
                Ok(0)
            }
            _ => Err(EINVAL),
        },
    }
}
pub fn flock(fd: usize, op: i32) -> Res {
    let f = file(fd)?;
    let owner = Owner::Flock(f.id);
    match op & !4 {
        8 => {
            locks::unlock(&f, owner, 0, u64::MAX);
            Ok(0)
        }
        k @ (1 | 2) => locks::lock(&f, Lock { owner, write: k == 2, start: 0, end: u64::MAX, pid: 0 }, op & 4 == 0),
        _ => Err(EINVAL),
    }
}
pub fn ioctl(fd: usize, cmd: u32, arg: usize) -> Res {
    let f = file(fd)?;
    match cmd {
        0x5421 => {
            let on: i32 = user::get(arg)?;
            f.flags.set(f.flags.get() & !O_NONBLOCK | if on != 0 { O_NONBLOCK } else { 0 });
            Ok(0)
        }
        // "Tell me by a signal": noted, as with fcntl. Nobody is told (docs/PLAN.md).
        0x5452 if matches!(f.spot.inode.stat().mode & fs::S_IFMT, fs::S_IFIFO | fs::S_IFSOCK | fs::S_IFCHR) => {
            let on: i32 = user::get(arg)?;
            f.flags.set(f.flags.get() & !0o20000 | if on != 0 { 0o20000 } else { 0 });
            Ok(0)
        }
        // Ours, for the disk of a bucket (init/system.go): this file gets the contents of a
        // file of the system without a copy; and whose contents it has.
        0xf701 if f.spot.inode.stored().is_some() => {
            proc::right_here(cap::SYS_ADMIN)?;
            let from = file(arg)?;
            let i = &from.spot.inode;
            let (first, len) = i.stored().map_or_else(|| i.ram().and_then(|r| r.borrowed()), |s| s.all_lent()).ok_or(EINVAL)?;
            f.spot.writable()?;
            f.spot.inode.stored().ok_or(EINVAL)?.lend(first, len).map(|()| 0)
        }
        0xf702 => {
            let i = &f.spot.inode;
            let of_image = || i.ram().and_then(|r| r.borrowed()).map(|(first, _)| (fs::image::id(), first as u32));
            let (id, first) = i.stored().map_or_else(of_image, |s| s.lender()).unwrap_or((0, 0));
            user::put(arg, [id, first])?;
            Ok(0)
        }
        0x5450 | 0x5451 => {
            *sched::current().files().lock().cloexec(fd as i32)? = cmd == 0x5451;
            Ok(0)
        }
        _ => f.ops.ioctl(&f, cmd, arg),
    }
}
pub fn pipe(at: usize, flags: u32) -> Res {
    let (r, w) = pipes::pair(flags & (O_NONBLOCK | crate::arch::O_DIRECT));
    let a = new_fd(r, flags)?;
    let b = match new_fd(w, flags) {
        Ok(b) => b,
        Err(e) => {
            let _ = close(a as i32);
            return Err(e);
        }
    };
    user::put(at, [a as i32, b as i32])?;
    Ok(0)
}
pub fn stat(dir: i32, path: usize, out: usize, flags: u32) -> Res {
    let s = cell::stat(get(dir, path, flags)?.inode.stat());
    user::put(out, arch::stat_bytes(&s))?;
    Ok(0)
}
pub fn fstat(fd: usize, out: usize) -> Res {
    let s = cell::stat(file(fd)?.spot.inode.stat());
    user::put(out, arch::stat_bytes(&s))?;
    Ok(0)
}
pub fn statx(dir: i32, path: usize, flags: u32, _mask: u32, out: usize) -> Res {
    let s: Stat = cell::stat(get(dir, path, flags)?.inode.stat());
    let mut b = [0u8; 256];
    let mut put = |o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
    put(0, &0xfffu32.to_le_bytes());
    put(4, &4096u32.to_le_bytes());
    put(16, &s.nlink.to_le_bytes());
    put(20, &s.uid.to_le_bytes());
    put(24, &s.gid.to_le_bytes());
    put(28, &(s.mode as u16).to_le_bytes());
    put(32, &s.ino.to_le_bytes());
    put(40, &s.size.to_le_bytes());
    put(48, &s.blocks.to_le_bytes());
    for (o, t) in [(64, s.atime), (80, s.btime), (96, s.ctime), (112, s.mtime)] {
        put(o, &t.div_euclid(1_000_000_000).to_le_bytes());
        put(o + 8, &(t.rem_euclid(1_000_000_000) as u32).to_le_bytes());
    }
    let major = |d: u64| (d >> 8) as u32;
    let minor = |d: u64| (d & 0xff) as u32;
    put(128, &major(s.rdev).to_le_bytes());
    put(132, &minor(s.rdev).to_le_bytes());
    put(136, &major(s.dev).to_le_bytes());
    put(140, &minor(s.dev).to_le_bytes());
    user::write(out, &b)?;
    Ok(0)
}
pub fn statfs(path: Option<usize>, fd: usize, out: usize) -> Res {
    let d = match path {
        Some(p) => path_only(p)?,
        None => file(fd)?.spot.clone(),
    };
    let (total, free) = d.inode.blocks().unwrap_or_else(|| {
        let (t, f) = crate::mm::frame::for_files();
        (t as u64, f as u64)
    });
    let v: [u64; 15] = [d.inode.fs_type() as u64, 4096, total, free, free, 1 << 20, 1 << 19, 0, 255, 4096, 0x20, 0, 0, 0, 0];
    user::put(out, v)?;
    Ok(0)
}
pub fn access(dir: i32, path: usize, mode: u32, flags: u32) -> Res {
    if mode & !7 != 0 {
        return Err(EINVAL);
    }
    let mut c = (*proc::cred()).clone();
    let d = get(dir, path, flags & !0x200)?;
    if flags & 0x200 == 0 {
        // The question is about the real user, not the effective one.
        (c.fsuid, c.fsgid) = (c.uid, c.gid);
    }
    if mode != 0 {
        let s = d.inode.stat();
        c.check(&s, mode)?;
        if mode & 2 != 0 && matches!(s.mode & S_IFMT, S_IFREG | S_IFDIR | fs::S_IFLNK) {
            d.writable()?;
        }
    }
    Ok(0)
}
pub fn getdents(fd: usize, out: usize, size: usize, new: bool) -> Res {
    let f = file(fd)?;
    if !f.spot.is_dir() {
        return Err(ENOTDIR);
    }
    let _turn = f.turn.take();
    let known = f.listing.lock().take();
    let list = if let Some(l) = known {
        l
    } else {
        let me = f.spot.inode.stat().ino;
        let up = f.spot.up().unwrap_or(f.spot.clone()).inode.stat().ino;
        let mut v = vec![
            fs::Entry { name: b".".to_vec(), ino: me, mode: S_IFDIR },
            fs::Entry { name: b"..".to_vec(), ino: up, mode: S_IFDIR },
        ];
        v.extend(f.spot.list()?);
        v
    };
    let mut b: Vec<u8> = Vec::new();
    let mut at = f.pos.get() as usize;
    while let Some(e) = list.get(at) {
        let head = if new { 19 } else { 18 };
        let len = (head + e.name.len() + 1 + if new { 0 } else { 1 }).next_multiple_of(8);
        if b.len() + len > size {
            break;
        }
        let from = b.len();
        let kind = (e.mode >> 12) as u8;
        b.extend_from_slice(&e.ino.to_le_bytes());
        b.extend_from_slice(&(at as u64 + 1).to_le_bytes());
        b.extend_from_slice(&(len as u16).to_le_bytes());
        if new {
            b.push(kind);
        }
        b.extend_from_slice(&e.name);
        b.resize(from + len, 0);
        if !new {
            b[from + len - 1] = kind;
        }
        at += 1;
    }
    let more = at < list.len();
    *f.listing.lock() = Some(list);
    if b.is_empty() && more {
        return Err(EINVAL);
    }
    user::write(out, &b)?;
    f.pos.set(at as u64);
    Ok(b.len())
}
pub fn getcwd(out: usize, size: usize) -> Res {
    let p = sched::current().place();
    if p.cwd.deleted() {
        return Err(ENOENT);
    }
    let mut s = p.cwd.full(&p.root)?;
    s.push(0);
    if s.len() > size {
        return Err(ERANGE);
    }
    user::write(out, &s)?;
    Ok(s.len())
}
fn enter(d: Spot) -> Res {
    if !d.is_dir() {
        return Err(ENOTDIR);
    }
    if d.is_foreign() {
        return Err(EACCES);
    }
    proc::cred().check(&d.inode.stat(), 1)?;
    let p = sched::current().place.lock().clone();
    let old = core::mem::replace(&mut p.lock().cwd, d);
    drop(old);
    Ok(0)
}
pub fn chdir(path: usize) -> Res {
    enter(path_only(path)?)
}
pub fn fchdir(fd: usize) -> Res {
    enter(file(fd)?.spot.clone())
}
pub fn chroot(path: usize) -> Res {
    proc::right_here(cap::SYS_CHROOT)?; // it leads down only
    let d = path_only(path)?;
    if !d.is_dir() {
        return Err(ENOTDIR);
    }
    let p = sched::current().place.lock().clone();
    p.lock().root = d;
    Ok(0)
}
pub fn umask(m: u32) -> Res {
    let p = sched::current().place.lock().clone();
    let old = core::mem::replace(&mut p.lock().umask, m & 0o777);
    Ok(old as usize)
}
fn masked(mode: u32) -> u32 {
    mode & 0o7777 & !sched::current().place().umask
}
pub fn mkdir(dir: i32, path: usize, mode: u32) -> Res {
    let f = find(dir, &user::path(path)?, false)?;
    fs::create(&f, New::Dir, masked(mode) & 0o1777)?;
    Ok(0)
}
pub fn mknod(dir: i32, path: usize, mode: u32, dev: u64) -> Res {
    let f = find(dir, &user::path(path)?, false)?;
    match mode & S_IFMT {
        0 | S_IFREG => fs::create(&f, New::File, masked(mode))?,
        fs::S_IFIFO | fs::S_IFSOCK => fs::create(&f, New::Node(mode & S_IFMT, 0), masked(mode))?,
        fs::S_IFCHR | fs::S_IFBLK if proc::cred().has(cap::MKNOD) => fs::create(&f, New::Node(mode & S_IFMT, dev), masked(mode))?,
        fs::S_IFCHR | fs::S_IFBLK => return Err(EPERM),
        _ => return Err(EINVAL),
    };
    Ok(0)
}
pub fn unlink(dir: i32, path: usize, flags: u32) -> Res {
    let path = user::path(path)?;
    let f = find(dir, &path, false)?;
    fs::unlink(&f, flags & 0x200 != 0)?;
    Ok(0)
}
pub fn rename(d1: i32, p1: usize, d2: i32, p2: usize, flags: u32) -> Res {
    let how = match flags {
        0 => Rename::Replace,
        1 => Rename::Keep,
        2 => Rename::Exchange,
        _ => return Err(EINVAL),
    };
    let a = find(d1, &user::path(p1)?, false)?;
    let b = find(d2, &user::path(p2)?, false)?;
    fs::rename(&a, &b, how)?;
    Ok(0)
}
pub fn link(d1: i32, p1: usize, d2: i32, p2: usize, flags: u32) -> Res {
    let path = user::path(p1)?;
    let old = if path.is_empty() && flags & AT_EMPTY != 0 { file(d1 as usize)?.spot.clone() } else { find(d1, &path, flags & AT_FOLLOW != 0)?.get()? };
    let new = find(d2, &user::path(p2)?, false)?;
    fs::link(&old, &new)?;
    Ok(0)
}
pub fn symlink(to: usize, dir: i32, path: usize) -> Res {
    let to = user::path(to)?;
    if to.is_empty() {
        return Err(ENOENT);
    }
    let f = find(dir, &user::path(path)?, false)?;
    fs::create(&f, New::Link(&to), 0o777)?;
    Ok(0)
}
pub fn readlink(dir: i32, path: usize, out: usize, size: usize) -> Res {
    if size == 0 || size > isize::MAX as usize {
        return Err(EINVAL);
    }
    let d = get(dir, path, AT_NOFOLLOW | AT_EMPTY)?;
    let t = d.inode.readlink()?;
    let n = t.len().min(size);
    user::write(out, &t[..n])?;
    Ok(n)
}
fn set_attr(d: &Spot, a: Attr) -> Res {
    d.writable()?;
    d.inode.set_attr(a)?;
    notify::dentry_event(d, notify::ATTRIB);
    Ok(0)
}
fn set_mode(d: &Spot, mode: u32) -> Res {
    let (c, s) = (proc::cred(), d.inode.stat());
    c.owns(&s)?;
    // Nobody makes programs that run as a group they are not in.
    let foreign = s.gid != c.fsgid && !c.groups.contains(&s.gid) && !c.has_over(cap::FSETID, s.uid, s.gid);
    let mode = if foreign && s.mode & S_IFMT == S_IFREG { mode & !0o2000 } else { mode };
    set_attr(d, Attr { mode: Some(mode), ..Default::default() })
}
pub fn chmod(dir: i32, path: usize, mode: u32, flags: u32) -> Res {
    set_mode(&get(dir, path, flags)?, mode)
}
pub fn fchmod(fd: usize, mode: u32) -> Res {
    set_mode(&file(fd)?.spot, mode)
}
fn set_owner(d: &Spot, uid: u32, gid: u32) -> Res {
    let (uid, gid) = (cell::real_uid(uid)?, cell::real_gid(gid)?);
    let c = proc::cred();
    let s = d.inode.stat();
    // A friend's files stay the friend's. To whoever asks they look like their own anyway.
    if c.likes(s.uid) {
        return Ok(0);
    }
    if !c.may_give(&s, uid, gid) {
        return Err(EPERM);
    }
    let some = |v: u32| (v != u32::MAX).then_some(v);
    let mode = (s.mode & S_IFMT == S_IFREG && s.mode & 0o6000 != 0 && s.mode & 0o111 != 0).then_some(s.mode & 0o1777);
    set_attr(d, Attr { uid: some(uid), gid: some(gid), mode, ..Default::default() })
}
pub fn chown(dir: i32, path: usize, uid: u32, gid: u32, flags: u32) -> Res {
    set_owner(&get(dir, path, flags)?, uid, gid)
}
pub fn fchown(fd: usize, uid: u32, gid: u32) -> Res {
    set_owner(&file(fd)?.spot, uid, gid)
}
/// `scale`: 1 for nanoseconds, 1000 for microseconds.
pub fn utimens(dir: i32, path: usize, times: usize, flags: u32, scale: i64) -> Res {
    let d = if path == 0 { file(dir as usize)?.spot.clone() } else { get(dir, path, flags)? };
    let now = time::real();
    let (mut at, mut mt) = (Some(now), Some(now));
    if times != 0 {
        let t = user::get::<[i64; 4]>(times)?;
        let one = |s: i64, n: i64| match n {
            0x3fff_ffff if scale == 1 => Ok(Some(now)),
            0x3fff_fffe if scale == 1 => Ok(None),
            n if (0..1_000_000_000 / scale).contains(&n) => Ok(Some(s.saturating_mul(1_000_000_000).saturating_add(n * scale))),
            _ => Err(EINVAL),
        };
        at = one(t[0], t[1])?;
        mt = one(t[2], t[3])?;
    }
    may_date(&d, times != 0)?;
    set_attr(&d, Attr { atime: at, mtime: mt, ..Default::default() })
}
pub fn utime(path: usize, times: usize) -> Res {
    let d = path_only(path)?;
    let now = time::real();
    let [a, m] = if times != 0 { user::get::<[i64; 2]>(times)?.map(|s| s.saturating_mul(1_000_000_000)) } else { [now; 2] };
    may_date(&d, times != 0)?;
    set_attr(&d, Attr { atime: Some(a), mtime: Some(m), ..Default::default() })
}
/// May the caller set the times of a file: to any it likes, or just to now?
fn may_date(d: &Spot, any: bool) -> Res<()> {
    let s = d.inode.stat();
    if proc::cred().owns(&s).is_ok() {
        Ok(())
    } else if any {
        Err(EPERM)
    } else {
        proc::cred().check(&s, 2)
    }
}
pub fn truncate(path: usize, len: i64) -> Res {
    let d = path_only(path)?;
    if len < 0 {
        return Err(EINVAL);
    }
    if d.is_dir() {
        return Err(EISDIR);
    }
    proc::cred().check(&d.inode.stat(), 2)?;
    d.writable()?;
    cut(&d, len as u64)?;
    Ok(0)
}
pub fn ftruncate(fd: usize, len: i64) -> Res {
    let f = file(fd)?;
    if len < 0 || f.can_write().is_err() || !f.ops.seekable() {
        return Err(EINVAL);
    }
    cut(&f.spot, len as u64)?;
    Ok(0)
}
pub fn fallocate(fd: usize, mode: u32, off: i64, len: i64) -> Res {
    let f = file(fd)?;
    f.can_write()?;
    if off < 0 || len <= 0 {
        return Err(EINVAL);
    }
    let end = off.checked_add(len).ok_or(EFBIG)? as u64;
    if !f.ops.seekable() {
        return Err(ESPIPE);
    }
    if matches!(mode, 0 | 16) {
        fs::file::may_grow(&f.spot.inode, end)?;
    }
    match mode {
        0 | 1 => {
            if mode == 0 && f.spot.inode.stat().size < end {
                f.spot.inode.truncate(end)?;
            }
        }
        3 | 16 | 17 => {
            f.spot.inode.punch(off as u64, len as u64)?;
            if mode == 16 && f.spot.inode.stat().size < end {
                f.spot.inode.truncate(end)?;
            }
        }
        _ => return Err(EOPNOTSUPP),
    }
    Ok(0)
}
pub fn getxattr(path: usize, _name: usize, follow: bool) -> Res {
    get(AT_FDCWD, path, if follow { 0 } else { AT_NOFOLLOW })?;
    Err(ENODATA)
}
pub fn watch(fd: usize, path: usize, mask: u32) -> Res {
    let f = file(fd)?;
    let d = get(AT_FDCWD, path, if mask & notify::DONT_FOLLOW != 0 { AT_NOFOLLOW } else { 0 })?;
    notify::add(&f, &d, mask)
}
pub fn memfd(name: usize, flags: u32) -> Res {
    let n = user::string(name, 250)?;
    let d = fs::label(Ram::nameless(0), format!("/memfd:{} (deleted)", String::from_utf8_lossy(&n)));
    new_fd(File::open(&d, O_RDWR)?, if flags & 1 != 0 { O_CLOEXEC } else { 0 })
}
