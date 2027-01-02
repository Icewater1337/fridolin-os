//! Calls about processes, users and the system.
use super::*;
use crate::cell;
use crate::fs;
use crate::proc::{self, cap, Clone, Process, Who, ALL_CAPS};
use crate::signal;
use crate::smp;
use alloc::vec::Vec;

pub fn strings(at: usize) -> Res<Vec<Vec<u8>>> {
    let mut v = Vec::new();
    if at == 0 {
        return Ok(v);
    }
    let mut size = 0;
    loop {
        let p: usize = user::get(at.wrapping_add(v.len() * 8))?;
        if p == 0 {
            return Ok(v);
        }
        let s = user::string(p, 128 << 10).map_err(|e| if e == ENAMETOOLONG { E2BIG } else { e })?;
        size += s.len() + 9;
        if size > 6 << 20 {
            return Err(E2BIG);
        }
        v.push(s);
    }
}
pub fn execve(f: &mut TrapFrame, dir: i32, path: usize, argv: usize, envp: usize, flags: u32) -> Res<()> {
    let name = user::path(path)?;
    let t = sched::current();
    let place = t.place();
    let d = if name.is_empty() && flags & 0x1000 != 0 {
        file(dir as usize)?.spot.clone()
    } else {
        let start = if dir == AT_FDCWD || name.first() == Some(&b'/') { place.cwd.clone() } else { file(dir as usize)?.spot.clone() };
        if start.is_foreign() {
            return Err(EACCES);
        }
        fs::follow(&place, start, &name, flags & 0x100 == 0)?.get()?
    };
    let shown = if name.is_empty() { format!("/dev/fd/{}", dir).into_bytes() } else { name };
    crate::exec::exec(f, d, shown, strings(argv)?, strings(envp)?, None).map(|_| ())
}
pub fn clone(f: &TrapFrame, n: Nr, a: [usize; 6]) -> Res {
    let c = match n {
        Nr::fork => Clone { signal: signal::SIGCHLD, ..Default::default() },
        Nr::vfork => Clone { flags: proc::CLONE_VM | proc::CLONE_VFORK, signal: signal::SIGCHLD, ..Default::default() },
        Nr::clone => {
            let fl = a[0] as u32 as u64;
            if fl & 0xff > 64 {
                return Err(EINVAL);
            }
            // The order of the last two arguments differs between processors.
            let (tls, ctid) = if cfg!(target_arch = "x86_64") { (a[4], a[3]) } else { (a[3], a[4]) };
            Clone { flags: fl & !0xff, signal: (fl & 0xff) as i32, stack: a[1], parent_tid: a[2], child_tid: ctid, tls, pidfd: a[2] }
        }
        _ => {
            if a[1] < 64 {
                return Err(EINVAL);
            }
            let [flags, pidfd, ctid, ptid, sig, stack, size, tls] = user::get::<[u64; 8]>(a[0])?;
            if a[1] >= 80 && user::get::<u64>(a[0].wrapping_add(72))? != 0 {
                return Err(EINVAL); // choosing the process number
            }
            if sig > 64 || (stack == 0) != (size == 0) {
                return Err(EINVAL);
            }
            Clone {
                flags,
                signal: sig as i32,
                stack: stack.wrapping_add(size) as usize,
                parent_tid: ptid as usize,
                child_tid: ctid as usize,
                tls: tls as usize,
                pidfd: pidfd as usize,
            }
        }
    };
    proc::clone(f, c)
}
fn usage(cpu: u64, peak: usize) -> [i64; 18] {
    let mut r = [0; 18];
    // Our clock does not tell the two kinds of time apart; most is the program's.
    r[0] = (cpu / 1_000_000_000) as i64;
    r[1] = (cpu % 1_000_000_000 / 1000) as i64;
    r[4] = peak as i64 * 4;
    r
}
pub fn wait4(pid: i32, status: usize, options: u32, ru: usize) -> Res {
    if options & !0xe000_000b != 0 {
        return Err(EINVAL);
    }
    let who = match pid {
        -1 => Who::Any,
        0 => Who::Group(sched::current().proc.pgid.get()),
        i32::MIN => return Err(ESRCH),
        p if p < 0 => Who::Group(cell::meant(-p)),
        p => Who::Pid(p),
    };
    let Some(n) = proc::wait_child(who, options & 11 | proc::WEXITED)? else { return Ok(0) };
    if status != 0 {
        user::put(status, n.status)?;
    }
    if ru != 0 {
        user::put(ru, usage(n.cpu, n.peak))?;
    }
    Ok(n.pid as usize)
}
pub fn waitid(kind: i32, id: i32, info: usize, options: u32, ru: usize) -> Res {
    if options & (proc::WEXITED | proc::WUNTRACED | proc::WCONTINUED) == 0 {
        return Err(EINVAL);
    }
    let who = match kind {
        0 => Who::Any,
        1 => Who::Pid(id),
        2 => Who::Group(if id == 0 { sched::current().proc.pgid.get() } else { cell::meant(id) }),
        3 => {
            let f = file(id as usize)?;
            let p = fs::events::pidfd_process(&f)?;
            if !cell::sees(&p) {
                return Err(ECHILD);
            }
            if f.nonblock() && p.status.get().is_none() {
                return Err(EAGAIN);
            }
            Who::Pid(p.pid)
        }
        _ => return Err(EINVAL),
    };
    let n = proc::wait_child(who, options)?;
    if info != 0 {
        let mut b = [0u8; 128];
        if let Some(n) = &n {
            let (code, st) = match n.status {
                0xffff => (6, 18),
                s if s & 0xff == 0x7f => (5, s >> 8),
                s if s & 0x7f == 0 => (1, s >> 8 & 0xff),
                s => (2, s & 0x7f),
            };
            for (o, v) in [(0, 17), (8, code), (16, n.pid), (24, st)] {
                b[o..o + 4].copy_from_slice(&i32::to_le_bytes(v));
            }
        }
        user::write(info, &b)?;
    }
    if let (Some(n), true) = (&n, ru != 0) {
        user::put(ru, usage(n.cpu, n.peak))?;
    }
    Ok(0)
}
pub fn futex(a: [usize; 6]) -> Res {
    use crate::futex as fx;
    let [addr, op, val, timeout, addr2, val3] = a;
    let private = op & 128 != 0;
    let clock = if op & 256 != 0 { 0 } else { 1 };
    match op & 127 {
        0 => fx::wait(addr, private, val as u32, u32::MAX, time::opt_deadline(timeout)?),
        9 => {
            let d = if timeout != 0 { Some(time::to_mono(clock, time::get_spec(timeout)?)) } else { None };
            fx::wait(addr, private, val as u32, val3 as u32, d)
        }
        1 => fx::wake(addr, private, val as u32 as usize, u32::MAX),
        10 => fx::wake(addr, private, val as u32 as usize, val3 as u32),
        3 => fx::requeue(addr, addr2, private, val as u32 as usize, timeout as u32 as usize, None),
        4 => fx::requeue(addr, addr2, private, val as u32 as usize, timeout as u32 as usize, Some(val3 as u32)),
        5 => fx::wake_op(addr, addr2, private, val as u32 as usize, timeout as u32 as usize, val3 as u32),
        _ => Err(ENOSYS),
    }
}
/// Which processors a thread may use, as a set of bits.
pub fn affinity(tid: i32, len: usize, at: usize) -> Res {
    let t = thread(tid)?;
    if len % 8 != 0 || len * 8 < smp::count() {
        return Err(EINVAL);
    }
    user::put(at, t.affinity.get() & smp::all_mask())?;
    Ok(8)
}
fn thread(tid: i32) -> Res<Arc<proc::Thread>> {
    if tid == 0 {
        return Ok(sched::current_arc());
    }
    proc::thread(tid).ok_or(ESRCH)
}
pub fn set_affinity(tid: i32, len: usize, at: usize) -> Res {
    let t = thread(tid)?;
    let mut b = [0u8; 8];
    user::read(at, &mut b[..len.min(8)])?;
    let mask = u64::from_le_bytes(b) & smp::all_mask();
    if mask == 0 {
        return Err(EINVAL);
    }
    proc::may_change(&t.proc, cap::SYS_NICE)?;
    sched::set_affinity(&t, mask);
    Ok(0)
}
/// Makes sure that all threads of a program see memory, and code, as this one
/// does now. Every way into the kernel and back does that by itself, so only
/// the processors that run something have to be asked.
pub fn membarrier(cmd: usize, flags: usize) -> Res {
    match (cmd, flags) {
        (0, 0) => Ok(0x7f),
        (1 | 2, 0) => {
            smp::ask(|c| !c.waiting.get());
            Ok(0)
        }
        (8 | 32, 0) => {
            let root = sched::current().root.get();
            smp::ask(|c| c.root.get() == root);
            Ok(0)
        }
        (4 | 16 | 64, 0) => Ok(0),
        _ => Err(EINVAL),
    }
}
pub fn rseq(at: usize, len: u32, flags: u32, _sig: u32) -> Res {
    let t = sched::current();
    if flags & 1 != 0 {
        if t.rseq.get() != at {
            return Err(EINVAL);
        }
        t.rseq.set(0);
        t.rseq_cpu.set(usize::MAX);
        return Ok(0);
    }
    if t.rseq.get() != 0 {
        return Err(if t.rseq.get() == at { EBUSY } else { EINVAL });
    }
    if at % 32 != 0 || len < 32 || flags != 0 {
        return Err(EINVAL);
    }
    user::put(at, [0u32, 0u32])?;
    user::put(at.wrapping_add(20), [0u32, 0u32])?;
    // The numbers are filled in on the way out.
    t.rseq_cpu.set(usize::MAX);
    t.rseq.set(at);
    Ok(0)
}
pub fn other(pid: i32) -> Res<Arc<Process>> {
    if pid == 0 {
        return Ok(sched::current().proc.clone());
    }
    proc::process(pid).ok_or(ESRCH)
}
/// The process of a thread; 0 is the caller.
pub fn by_tid(tid: i32) -> Res<Arc<Process>> {
    match tid {
        0 => Ok(sched::current().proc.clone()),
        t if t < 0 => Err(EINVAL),
        t => proc::thread(t).map(|t| t.proc.clone()).ok_or(ESRCH),
    }
}
pub fn policy(tid: i32, new: Option<i32>, param: usize) -> Res {
    let p = by_tid(tid)?;
    let prio: i32 = user::get(param)?;
    let kind = new.map_or(p.policy.get().0, |n| n & !0x4000_0000);
    let ok = match kind {
        0 | 3 | 5 => prio == 0,
        1 | 2 => (1..=99).contains(&prio),
        _ => false,
    };
    if !ok {
        return Err(EINVAL);
    }
    if new.is_some() || p.policy.get() != (kind, prio) {
        proc::may_change(&p, cap::SYS_NICE)?;
    }
    if !matches!(kind, 0 | 3 | 5) {
        proc::right(cap::SYS_NICE)?;
    }
    p.policy.set((kind, prio));
    Ok(0)
}
/// getpriority and setpriority. The call returns 20 - niceness.
pub fn priority(kind: usize, id: i32, new: Option<i32>) -> Res {
    let me = sched::current().proc.clone();
    let hit: Vec<Arc<Process>> = match kind {
        0 => by_tid(id).into_iter().collect(),
        1 => proc::all().into_iter().filter(|p| p.pgid.get() == if id == 0 { me.pgid.get() } else { cell::meant(id) }).collect(),
        2 => {
            let uid = if id == 0 { proc::cred().uid } else { cell::real_uid(id as u32).map_err(|_| ESRCH)? };
            proc::all().into_iter().filter(|p| p.leader().is_some_and(|l| l.cred.lock().uid == uid)).collect()
        }
        _ => return Err(EINVAL),
    };
    if hit.is_empty() {
        return Err(ESRCH);
    }
    let Some(n) = new else { return Ok(hit.iter().map(|p| 20 - p.nice.get()).max().unwrap() as usize) };
    let n = n.clamp(-20, 19);
    for p in hit {
        proc::may_change(&p, cap::SYS_NICE)?;
        if n < p.nice.get() && !proc::cred().has(cap::SYS_NICE) {
            return Err(EACCES);
        }
        p.nice.set(n);
    }
    Ok(0)
}
pub fn setpgid(pid: i32, pgid: i32) -> Res {
    let me = &sched::current().proc;
    let p = other(pid)?;
    let pgid = if pgid == 0 { p.pid } else { cell::meant(pgid) };
    if pgid < 0 {
        return Err(EINVAL);
    }
    if !Arc::ptr_eq(&p, me) {
        if p.parent_pid() != me.pid {
            return Err(ESRCH);
        }
        if p.did_exec.get() {
            return Err(EACCES);
        }
    }
    if p.sid.get() == p.pid || p.sid.get() != me.sid.get() {
        return Err(EPERM);
    }
    if pgid != p.pid && !proc::all().iter().any(|q| q.pgid.get() == pgid && q.sid.get() == p.sid.get()) {
        return Err(EPERM);
    }
    p.pgid.set(pgid);
    Ok(0)
}
pub fn setsid() -> Res {
    let p = &sched::current().proc;
    if proc::all().iter().any(|q| q.pgid.get() == p.pid) {
        return Err(EPERM);
    }
    p.sid.set(p.pid);
    p.pgid.set(p.pid);
    let old = p.tty.lock().take();
    drop(old);
    Ok(cell::seen(p.pid) as usize)
}
pub fn set_ids(n: Nr, a: [usize; 6]) -> Res {
    let old = proc::cred();
    let mut c = (*old).clone();
    let user = matches!(n, Nr::setuid | Nr::setreuid | Nr::setresuid | Nr::setfsuid);
    let real = if user { cell::real_uid } else { cell::real_gid };
    let count = match n {
        Nr::setresuid | Nr::setresgid => 3,
        Nr::setreuid | Nr::setregid => 2,
        _ => 1,
    };
    let mut v = [u32::MAX; 3];
    for i in 0..count {
        v[i] = real(a[i] as u32)?;
    }
    let root = c.has_here(if user { cap::SETUID } else { cap::SETGID });
    let mut ids = if user { [c.uid, c.euid, c.suid, c.fsuid] } else { [c.gid, c.egid, c.sgid, c.fsgid] };
    let had = ids;
    let ok = |x: u32| root || x == u32::MAX || had[..3].contains(&x);
    match n {
        Nr::setuid | Nr::setgid => {
            if !ok(v[0]) {
                return Err(EPERM);
            }
            ids = if root { [v[0]; 4] } else { [had[0], v[0], had[2], v[0]] };
        }
        Nr::setreuid | Nr::setregid => {
            if !ok(v[0]) || !ok(v[1]) {
                return Err(EPERM);
            }
            if v[0] != u32::MAX {
                ids[0] = v[0];
            }
            if v[1] != u32::MAX {
                ids[1] = v[1];
            }
            if v[0] != u32::MAX || v[1] != u32::MAX && v[1] != had[0] {
                ids[2] = ids[1];
            }
            ids[3] = ids[1];
        }
        Nr::setresuid | Nr::setresgid => {
            if !v.iter().all(|x| ok(*x)) {
                return Err(EPERM);
            }
            for i in 0..3 {
                if v[i] != u32::MAX {
                    ids[i] = v[i];
                }
            }
            ids[3] = ids[1];
        }
        _ => {
            if ok(v[0]) && v[0] != u32::MAX {
                ids[3] = v[0];
            }
        }
    }
    if user {
        [c.uid, c.euid, c.suid, c.fsuid] = ids;
        c.user_changed(&old);
    } else {
        [c.gid, c.egid, c.sgid, c.fsgid] = ids;
    }
    let t = sched::current();
    if (c.euid, c.fsuid, c.egid, c.fsgid) != (old.euid, old.fsuid, old.egid, old.fsgid) {
        t.proc.dumpable.set(0);
    }
    *t.cred.lock() = Arc::new(c);
    Ok(match n {
        Nr::setfsuid => cell::uid(had[3]) as usize,
        Nr::setfsgid => cell::gid(had[3]) as usize,
        _ => 0,
    })
}
pub fn get_ids(n: Nr, a: [usize; 6]) -> Res {
    let c = proc::cred();
    let v = if n == Nr::getresuid { [c.uid, c.euid, c.suid].map(cell::uid) } else { [c.gid, c.egid, c.sgid].map(cell::gid) };
    for i in 0..3 {
        user::put(a[i], v[i])?;
    }
    Ok(0)
}
pub fn getgroups(n: usize, at: usize) -> Res {
    let c = proc::cred();
    if n > 0 {
        if n < c.groups.len() {
            return Err(EINVAL);
        }
        for (i, g) in c.groups.iter().enumerate() {
            user::put(at.wrapping_add(i * 4), cell::gid(*g))?;
        }
    }
    Ok(c.groups.len())
}
pub fn setgroups(n: usize, at: usize) -> Res {
    let mut c = (*proc::cred()).clone();
    proc::right_here(cap::SETGID)?;
    if n > 65536 {
        return Err(EINVAL);
    }
    let known = |g| cell::real_gid(g).ok().filter(|g| *g != u32::MAX).ok_or(EINVAL);
    c.groups = (0..n).map(|i| user::get(at.wrapping_add(i * 4)).and_then(known)).collect::<Res<Vec<u32>>>()?;
    *sched::current().cred.lock() = Arc::new(c);
    Ok(0)
}
pub fn capget(head: usize, data: usize) -> Res {
    let v: u32 = user::get(head)?;
    if v != 0x2008_0522 && v != 0x2007_1026 {
        user::put(head, 0x2008_0522u32)?;
        return if data == 0 { Ok(0) } else { Err(EINVAL) };
    }
    let who: i32 = user::get(head.wrapping_add(4))?;
    let c = match who {
        0 => proc::cred(),
        t => proc::thread(t).ok_or(ESRCH)?.cred.lock().clone(),
    };
    if data != 0 {
        let (l, h) = (|v: u64| v as u32, |v: u64| (v >> 32) as u32);
        let (e, p, i) = (c.effective, c.permitted, c.inheritable);
        user::put(data, [l(e), l(p), l(i), h(e), h(p), h(i)])?;
    }
    Ok(0)
}
pub fn capset(head: usize, data: usize) -> Res {
    let [version, who] = user::get::<[u32; 2]>(head)?;
    if version != 0x2008_0522 && version != 0x2007_1026 {
        user::put(head, 0x2008_0522u32)?;
        return Err(EINVAL);
    }
    if who != 0 && who != cell::seen(sched::current().tid.get()) as u32 {
        return Err(EPERM);
    }
    let v = user::get::<[u32; 6]>(data)?;
    let [e, p, i] = [0, 1, 2].map(|k| (v[k] as u64 | (v[k + 3] as u64) << 32) & ALL_CAPS);
    let mut c = (*proc::cred()).clone();
    let inherit = c.inheritable | if c.has_here(cap::SETPCAP) { c.bounding } else { c.permitted & c.bounding };
    if p & !c.permitted != 0 || e & !p != 0 || i & !inherit != 0 {
        return Err(EPERM);
    }
    (c.effective, c.permitted, c.inheritable) = (e, p, i);
    c.ambient &= p & i;
    *sched::current().cred.lock() = Arc::new(c);
    Ok(0)
}
pub fn rlimit(pid: i32, which: usize, new: usize, old: usize) -> Res {
    if which >= 16 {
        return Err(EINVAL);
    }
    let p = other(pid)?;
    proc::may_change(&p, cap::SYS_RESOURCE)?;
    let was = p.limits.lock()[which];
    let set = if new != 0 { Some(user::get::<[u64; 2]>(new)?) } else { None };
    if old != 0 {
        user::put(old, [was.0, was.1])?;
    }
    if let Some([soft, hard]) = set {
        if soft > hard {
            return Err(EINVAL);
        }
        if hard > was.1 && !proc::cred().has(cap::SYS_RESOURCE) || which == proc::RLIMIT_NOFILE && hard > 1 << 20 {
            return Err(EPERM);
        }
        p.limits.lock()[which] = (soft, hard);
    }
    Ok(0)
}
pub fn getrusage(who: i32, out: usize) -> Res {
    let t = sched::current();
    let peak = t.space().map_or(0, |s| s.inner.lock().peak);
    let r = match who {
        0 => usage(t.proc.cpu_ns(), peak),
        1 => usage(t.cpu_ns(), peak),
        -1 => usage(t.proc.used_children.get(), 0),
        _ => return Err(EINVAL),
    };
    user::put(out, r)?;
    Ok(0)
}
pub fn times(out: usize) -> Res {
    let p = &sched::current().proc;
    if out != 0 {
        user::put(out, [(p.cpu_ns() / 10_000_000) as i64, 0, (p.used_children.get() / 10_000_000) as i64, 0])?;
    }
    Ok((time::now() / 10_000_000) as usize)
}
pub fn prctl(a: [usize; 6]) -> Res {
    let t = sched::current();
    match a[0] {
        1 if a[1] > 64 => return Err(EINVAL),
        1 => t.death_signal.set(a[1] as i32),
        2 => user::put(a[1], t.death_signal.get())?,
        3 => return Ok(t.proc.dumpable.get() as usize),
        4 if a[1] > 1 => return Err(EINVAL),
        4 => t.proc.dumpable.set(a[1] as i32),
        7 => return Ok((proc::cred().bits >> 4 & 1) as usize),
        8 => {
            let mut c = (*proc::cred()).clone();
            if a[1] > 1 {
                return Err(EINVAL);
            }
            if c.bits & 32 != 0 {
                return Err(EPERM);
            }
            c.bits = c.bits & !16 | (a[1] as u32) << 4;
            *t.cred.lock() = Arc::new(c);
        }
        15 => {
            let mut b = [0u8; 16];
            for (i, c) in b[..15].iter_mut().enumerate() {
                *c = user::get(a[1].wrapping_add(i))?;
                if *c == 0 {
                    break;
                }
            }
            t.name.set(proc::Short::new(&b[..b.iter().position(|c| *c == 0).unwrap_or(15)]));
        }
        16 => user::write(a[1], &t.name.get().raw())?,
        21 => return Ok(0), // no filter on system calls
        22 => return Err(EINVAL),
        23 => return if a[1] <= 40 { Ok((proc::cred().bounding >> a[1] & 1) as usize) } else { Err(EINVAL) },
        24 => {
            let mut c = (*proc::cred()).clone();
            if a[1] > 40 {
                return Err(EINVAL);
            }
            proc::right_here(cap::SETPCAP)?;
            c.bounding &= !(1 << a[1]);
            *t.cred.lock() = Arc::new(c);
        }
        27 => return Ok(proc::cred().bits as usize),
        28 => {
            let mut c = (*proc::cred()).clone();
            let (new, locks) = (a[1] as u32, c.bits & 0xaa);
            // What is locked stays, and so do the locks.
            if a[1] > 0xff || locks & !new != 0 || (c.bits ^ new) & (locks >> 1) != 0 {
                return Err(EPERM);
            }
            proc::right_here(cap::SETPCAP)?;
            c.bits = new;
            *t.cred.lock() = Arc::new(c);
        }
        29 => t.slack.set(if a[1] == 0 { sched::SLACK } else { a[1] as u64 }),
        30 => return Ok(t.slack.get() as usize),
        33 | 34 => {}
        36 => t.proc.reaper.set(a[1] != 0),
        37 => user::put(a[1], t.proc.reaper.get() as i32)?,
        38 => t.no_new_privs.set(true),
        39 => return Ok(t.no_new_privs.get() as usize),
        41 | 42 => return Ok(0),
        // Ours: from now on the files of this user and group count as the caller's own, or
        // nobody's any more (docs/CELLS.md).
        crate::cell::CALL => {
            proc::right(cap::SETUID)?;
            let mut c = (*proc::cred()).clone();
            c.friend = (a[1] as u32 != u32::MAX).then_some((a[1] as u32, a[2] as u32));
            *t.cred.lock() = Arc::new(c);
        }
        47 => {
            let mut c = (*proc::cred()).clone();
            if a[1] == 4 {
                c.ambient = 0;
            } else if !(1..=3).contains(&a[1]) || a[2] > 40 {
                return Err(EINVAL);
            } else if a[1] == 1 {
                return Ok((c.ambient >> a[2] & 1) as usize);
            } else if a[1] == 3 {
                c.ambient &= !(1 << a[2]);
            } else if c.permitted & c.inheritable & 1 << a[2] == 0 || c.bits & 64 != 0 {
                return Err(EPERM);
            } else {
                c.ambient |= 1 << a[2];
            }
            *t.cred.lock() = Arc::new(c);
        }
        0x53564d41 => {} // names for areas of memory
        _ => return Err(EINVAL),
    }
    Ok(0)
}
#[cfg(target_arch = "x86_64")]
pub fn arch_prctl(code: usize, addr: usize) -> Res {
    let l = &sched::current().tls;
    match code {
        0x1001 | 0x1002 => {
            if addr >= arch::USER_TOP {
                return Err(EPERM);
            }
            if code == 0x1001 { &l.gs } else { &l.fs }.set(addr as u64);
            l.load();
        }
        0x1003 => user::put(addr, l.fs.get())?,
        0x1004 => user::put(addr, l.gs.get())?,
        _ => return Err(EINVAL),
    }
    Ok(0)
}
#[cfg(not(target_arch = "x86_64"))]
pub fn arch_prctl(_: usize, _: usize) -> Res {
    Err(ENOSYS)
}
pub fn pidfd_open(pid: i32, flags: u32) -> Res {
    if pid <= 0 || flags & !(O_NONBLOCK | O_EXCL) != 0 {
        return Err(EINVAL);
    }
    let p = proc::process(pid).ok_or(ESRCH)?;
    new_fd(fs::events::pidfd(p, flags & O_NONBLOCK), O_CLOEXEC)
}
pub fn unshare(flags: u64) -> Res {
    let t = sched::current();
    if flags & proc::CLONE_FILES != 0 {
        let own = t.files().lock().clone();
        let old = t.files.lock().replace(Arc::new(Mutex::new(own)));
        drop(old);
    }
    if flags & proc::CLONE_FS != 0 {
        let p = t.place();
        *t.place.lock() = Arc::new(Mutex::new(p));
    }
    Ok(0)
}
pub fn sleep(clock: i32, flags: u32, req: usize, rem: usize) -> Res {
    let ns = time::get_spec(req)?;
    if !matches!(clock, 0 | 1 | 2 | 7 | 8 | 9 | 11) {
        return Err(EINVAL);
    }
    let until = if flags & 1 != 0 { time::to_mono(clock, ns) } else { time::deadline(ns) };
    match crate::wait::until(|_| {}, Some(until), || None::<()>) {
        Err(ETIMEDOUT) => Ok(0),
        Err(e) => {
            if flags & 1 == 0 && rem != 0 {
                user::put(rem, time::to_spec(until.saturating_sub(time::now())))?;
            }
            Err(if e == ERESTART { ERESTARTNOHAND } else { e })
        }
        Ok(_) => Ok(0),
    }
}
pub fn uname(out: usize) -> Res {
    let mut b = [0u8; 390];
    let host = super::hostname();
    let machine = if cfg!(target_arch = "x86_64") { "x86_64" } else { "aarch64" };
    for (i, s) in ["Linux", &host, RELEASE, "#1 fridolin-os", machine, "(none)"].iter().enumerate() {
        let n = s.len().min(64);
        b[i * 65..i * 65 + n].copy_from_slice(&s.as_bytes()[..n]);
    }
    user::write(out, &b)?;
    Ok(0)
}
pub fn sysinfo(out: usize) -> Res {
    let (total, free) = crate::mm::frame::seen();
    let (total, free) = (total as u64 * 4096, free as u64 * 4096);
    let mut v = [0u64; 14];
    v[0] = time::now() / 1_000_000_000;
    v[4] = total;
    v[5] = free;
    v[10] = proc::all().len() as u64 & 0xffff;
    v[13] = 1;
    user::put(out, v)?;
    Ok(0)
}
