//! Loading programs: ELF files, their dynamic loader, and "#!" scripts.
use crate::arch::{self, TrapFrame};
use crate::cell;
use crate::errno::*;

use crate::fs::{self, File, Inode, Spot};
use crate::mm::space::{Back, MapRequest, Space, Tag, R, W, X};
use crate::mm::user::{self, Buf};
use crate::mm::{page_down, page_up, PAGE};
use crate::proc::{self, Short};
use crate::random;
use crate::sched;
use crate::sync::Mutex;
use alloc::sync::Arc;
use alloc::vec::Vec;

fn read(i: &Arc<dyn Inode>, off: u64, len: usize) -> Res<Vec<u8>> {
    let mut v = vec![0u8; len];
    let n = i.read_at(off, &mut Buf::kernel(v.as_mut_ptr(), len))?;
    v.truncate(n);
    Ok(v)
}
struct Segment {
    kind: u32,
    flags: u32,
    off: u64,
    va: usize,
    file: usize,
    mem: usize,
}
struct Elf {
    fixed: bool,
    entry: usize,
    phoff: usize,
    phnum: usize,
    segs: Vec<Segment>,
    interp: Option<Vec<u8>>,
}
fn parse(i: &Arc<dyn Inode>) -> Res<Elf> {
    let h = read(i, 0, 64)?;
    if h.len() < 64 || &h[..4] != b"\x7fELF" || h[4] != 2 || h[5] != 1 {
        return Err(ENOEXEC);
    }
    let u16at = |b: &[u8], o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap());
    let u32at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let u64at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let kind = u16at(&h, 16);
    if !(kind == 2 || kind == 3) || u16at(&h, 18) != arch::ELF_MACHINE || u16at(&h, 54) != 56 {
        return Err(ENOEXEC);
    }
    let (phoff, phnum) = (u64at(&h, 32) as usize, u16at(&h, 56) as usize);
    if phnum == 0 || phnum > 128 {
        return Err(ENOEXEC);
    }
    let p = read(i, phoff as u64, phnum * 56)?;
    if p.len() < phnum * 56 {
        return Err(ENOEXEC);
    }
    let mut segs = Vec::new();
    let mut interp = None;
    for p in p.chunks_exact(56) {
        let s = Segment {
            kind: u32at(p, 0),
            flags: u32at(p, 4),
            off: u64at(p, 8),
            va: u64at(p, 16) as usize,
            file: u64at(p, 32) as usize,
            mem: u64at(p, 40) as usize,
        };
        if s.kind == 3 {
            if s.file > 4096 {
                return Err(ENOEXEC);
            }
            let mut n = read(i, s.off, s.file)?;
            while n.last() == Some(&0) {
                n.pop();
            }
            interp = Some(n);
        }
        if s.kind == 1 {
            let end = s.va.checked_add(s.mem).ok_or(ENOEXEC)?;
            if s.file > s.mem || end > arch::USER_TOP || s.off > i64::MAX as u64 - s.file as u64 || s.va % PAGE != s.off as usize % PAGE {
                return Err(ENOEXEC);
            }
            if s.mem > 0 {
                segs.push(s);
            }
        }
    }
    if segs.is_empty() || segs.windows(2).any(|w| w[0].va + w[0].mem > w[1].va) {
        return Err(ENOEXEC);
    }
    Ok(Elf { fixed: kind == 2, entry: u64at(&h, 24) as usize, phoff, phnum, segs, interp })
}
fn prot(f: u32) -> u8 {
    (if f & 4 != 0 { R } else { 0 }) | (if f & 2 != 0 { W } else { 0 }) | (if f & 1 != 0 { X } else { 0 })
}
/// Maps the segments. Returns the offset added to all addresses, and the
/// ranges behind file contents that must be cleared.
fn load(s: &Space, d: &Spot, e: &Elf, base: usize, clear: &mut Vec<(usize, usize)>) -> Res<usize> {
    let lo = page_down(e.segs[0].va);
    let last = e.segs.last().unwrap();
    let span = page_up(last.va + last.mem) - lo;
    let bias = if e.fixed {
        0
    } else {
        // Find room for the whole program first, then place the parts.
        let at = s.map(MapRequest { addr: base, len: span, prot: 0, shared: false, fixed: false, no_replace: false, low: false, back: None, tag: Tag::None })?;
        s.unmap(at, span)?;
        at.wrapping_sub(lo)
    };
    for g in &e.segs {
        let va = g.va.wrapping_add(bias);
        let start = page_down(va);
        let file_end = va + g.file;
        let mem_end = page_up(va + g.mem);
        let p = prot(g.flags);
        let fixed = |addr, len, back| MapRequest { addr, len, prot: p, shared: false, fixed: true, no_replace: false, low: false, back, tag: Tag::None };
        if g.file > 0 {
            s.map(fixed(start, page_up(file_end) - start, Some(Back { spot: d.clone(), off: g.off - (va - start) as u64, ro: true })))?;
            if g.mem > g.file && file_end % PAGE != 0 && p & W != 0 {
                clear.push((file_end, page_up(file_end) - file_end));
            }
        }
        let zero = if g.file > 0 { page_up(file_end) } else { start };
        if mem_end > zero {
            s.map(fixed(zero, mem_end - zero, None))?;
        }
    }
    Ok(bias)
}

/// Replaces the running program. On success the frame leads into the new one,
/// which is in the cell `into`, if there is one.
pub fn exec(f: &mut TrapFrame, mut d: Spot, name: Vec<u8>, mut argv: Vec<Vec<u8>>, envp: Vec<Vec<u8>>, into: Option<cell::Entry>) -> Res {
    let t = sched::current();
    let place = into.as_ref().map_or_else(|| t.place(), |e| e.place.clone());
    let cred = proc::cred();
    let mut shown = name.clone();
    let mut depth = 0;
    let elf = loop {
        let st = d.inode.stat();
        if st.mode & fs::S_IFMT != fs::S_IFREG {
            return Err(EACCES);
        }
        cred.check(&st, 1)?;
        let head = read(&d.inode, 0, 256)?;
        if !head.starts_with(b"#!") {
            break parse(&d.inode)?;
        }
        depth += 1;
        if depth > 5 {
            return Err(ELOOP);
        }
        let line = &head[2..head.iter().position(|&b| b == b'\n').unwrap_or(head.len())];
        let line = line.trim_ascii();
        let cut = line.iter().position(|&b| b == b' ' || b == b'\t').unwrap_or(line.len());
        let (prog, arg) = (line[..cut].to_vec(), line[cut..].trim_ascii().to_vec());
        if prog.is_empty() {
            return Err(ENOEXEC);
        }
        let mut new = vec![prog.clone()];
        if !arg.is_empty() {
            new.push(arg);
        }
        new.push(shown);
        new.extend(argv.into_iter().skip(1));
        argv = new;
        d = fs::follow(&place, place.cwd.clone(), &prog, true)?.get()?;
        shown = prog;
    };
    if argv.is_empty() {
        argv.push(Vec::new());
    }
    let loader = match &elf.interp {
        Some(p) => {
            let i = fs::follow(&place, place.cwd.clone(), p, true)?.get()?;
            let e = parse(&i.inode)?;
            Some((i, e))
        }
        None => None,
    };
    let words = argv.len() + envp.len();
    let bytes: usize = argv.iter().chain(envp.iter()).map(|a| a.len() + 1).sum();
    if bytes + words * 8 > (6 << 20) || words > 1 << 20 {
        return Err(E2BIG);
    }

    // Build the new address space beside the old one.
    let space = Space::new()?;
    let mut clear = Vec::new();
    let entropy = random::number();
    let stack_top = arch::USER_TOP - ((entropy as usize & 0xffff) << 12) - PAGE;
    let stack_size = (t.proc.limits.lock()[proc::RLIMIT_STACK].0.clamp(1 << 20, 64 << 20)) as usize & !(PAGE - 1);
    space.map(MapRequest { addr: stack_top - stack_size, len: stack_size, prot: R | W, shared: false, fixed: true, no_replace: false, low: false, back: None, tag: Tag::Stack })?;
    space.inner.lock().map_top = stack_top - stack_size - (((entropy >> 16) as usize & 0xffff) << 12) - (1 << 20);
    let base = 0x5555_5555_0000usize + (((entropy >> 32) as usize & 0xfffff) << 12);
    let bias = load(&space, &d, &elf, base, &mut clear)?;
    let mut entry = elf.entry.wrapping_add(bias);
    let mut loader_base = 0;
    if let Some((i, e)) = &loader {
        loader_base = load(&space, i, e, 0, &mut clear)?;
        entry = e.entry.wrapping_add(loader_base);
    }
    let end = elf.segs.iter().map(|s| s.va + s.mem).max().unwrap().wrapping_add(bias);
    {
        let mut i = space.inner.lock();
        // Next to the program, but far enough away for programs at fixed places.
        let gap = if elf.fixed { (entropy >> 52) as usize & 0x3ff } else { 0 };
        i.brk_start = page_up(end) + gap * PAGE;
        i.brk = i.brk_start;
        for s in &elf.segs {
            let r = (s.va.wrapping_add(bias), (s.va + s.mem).wrapping_add(bias));
            if s.flags & 1 != 0 && i.layout.code.0 == 0 {
                i.layout.code = r;
            }
            if s.flags & 2 != 0 {
                i.layout.data = r;
            }
        }
    }

    // From here on there is no way back.
    proc::alone()?;
    let old = t.space.lock().replace(space.clone());
    t.root.set(space.root);
    arch::use_root(space.root);
    proc::release_parent(t);
    drop(old);
    if let Some(e) = into {
        e.commit(t);
    }
    let done = (|| -> Res<usize> {
        for (a, l) in clear {
            user::zero(a, l)?;
        }
        arch::prepare_program(&space)?;
        let mut sp = stack_top;
        let push = |sp: &mut usize, b: &[u8]| -> Res<usize> {
            *sp -= b.len();
            user::write(*sp, b)?;
            Ok(*sp)
        };
        sp -= 8;
        user::put(sp, 0u64)?;
        let mut line = name.clone();
        line.push(0);
        let execfn = push(&mut sp, &line)?;
        let mut strings = |list: &[Vec<u8>]| -> Res<(Vec<usize>, (usize, usize))> {
            // Laid out in order, one after the other, as ps expects.
            let total: usize = list.iter().map(|s| s.len() + 1).sum();
            sp -= total;
            let start = sp;
            let mut all = Vec::with_capacity(total);
            let mut at = Vec::new();
            for s in list {
                at.push(start + all.len());
                all.extend_from_slice(s);
                all.push(0);
            }
            user::write(start, &all)?;
            Ok((at, (start, start + total)))
        };
        let (env_at, env_range) = strings(&envp)?;
        let (arg_at, arg_range) = strings(&argv)?;
        sp &= !15;
        let mut plat = arch::PLATFORM.as_bytes().to_vec();
        plat.push(0);
        let platform = push(&mut sp, &plat)?;
        sp &= !15;
        let mut rnd = [0; 16];
        random::fill(&mut rnd);
        let random = push(&mut sp, &rnd)?;
        let phdr = elf
            .segs
            .iter()
            .find(|s| s.off as usize <= elf.phoff && elf.phoff < s.off as usize + s.file)
            .map_or(0, |s| s.va + elf.phoff - s.off as usize)
            .wrapping_add(bias);
        let c = proc::cred();
        let (hw1, hw2) = arch::hwcaps();
        let mut aux: Vec<usize> = Vec::new();
        for (k, v) in [
            (16, hw1),
            (6, PAGE),
            (17, 100),
            (3, phdr),
            (4, 56),
            (5, elf.phnum),
            (7, loader_base),
            (8, 0),
            (9, elf.entry.wrapping_add(bias)),
            (11, cell::uid(c.uid) as usize),
            (12, cell::uid(c.euid) as usize),
            (13, cell::gid(c.gid) as usize),
            (14, cell::gid(c.egid) as usize),
            (23, 0),
            (25, random),
            (26, hw2),
            (31, execfn),
            (15, platform),
            (51, arch::min_signal_stack()),
            (0, 0),
        ] {
            aux.push(k);
            aux.push(v);
        }
        let mut words: Vec<usize> = vec![argv.len()];
        words.extend(&arg_at);
        words.push(0);
        words.extend(&env_at);
        words.push(0);
        words.extend(&aux);
        sp = (sp - words.len() * 8) & !15;
        let b: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        user::write(sp, &b)?;
        let mut i = space.inner.lock();
        i.layout.args = arg_range;
        i.layout.env = env_range;
        i.layout.stack = sp;
        i.auxv = aux.iter().flat_map(|w| w.to_le_bytes()).collect();
        Ok(sp)
    })();
    let Ok(sp) = done else {
        proc::exit_group(&t.proc, crate::signal::SIGSEGV);
        return Err(EFAULT);
    };

    let files = t.files();
    // Shared with nobody from now on.
    let own = Arc::new(Mutex::new(files.lock().clone()));
    let closed = own.lock().exec();
    let before = t.files.lock().replace(own);
    closed.iter().for_each(crate::net::flight::closed);
    drop(closed);
    drop(before);
    drop(files);
    let mut h = t.hand.lock().lock().clone();
    h.reset(true);
    *t.hand.lock() = Arc::new(Mutex::new(h));
    t.sig.lock().alt = Default::default();
    t.sig.lock().alt.flags = 2;
    t.robust.set(0);
    t.clear_tid.set(0);
    t.rseq.set(0);
    t.rseq_cpu.set(usize::MAX);
    // a script goes by its own name, not by its interpreter's
    let file = name.rsplit(|&b| b == b'/').next().unwrap_or(&name);
    t.name.set(Short::new(file));
    *t.proc.exe.lock() = Some(d.clone());
    t.proc.did_exec.set(true);
    // set-user-ID programs
    let st = d.inode.stat();
    let was = proc::cred();
    let mut c = (*was).clone();
    if st.mode & 0o6000 != 0 && !t.no_new_privs.get() && c.may_become(&st) {
        if st.mode & 0o4000 != 0 {
            (c.euid, c.suid, c.fsuid) = (st.uid, st.uid, st.uid);
        }
        if st.mode & 0o2010 == 0o2010 {
            (c.egid, c.sgid, c.fsgid) = (st.gid, st.gid, st.gid);
        }
    }
    c.exec(&was, t.no_new_privs.get());
    // Nobody else looks into a program that runs as another user than its caller.
    t.proc.dumpable.set((c.euid == c.uid && c.egid == c.gid) as i32);
    *t.cred.lock() = Arc::new(c);
    signal_timers(t);
    arch::fpu_reset();
    t.tls.reset();
    f.start(entry, sp);
    Ok(0)
}
fn signal_timers(t: &proc::Thread) {
    let l = core::mem::take(&mut t.proc.timers.lock().list);
    for x in l.into_values() {
        x.set(None, 0);
    }
}

/// The first program of the system, named by `init=` on the command line.
pub fn init(f: &mut TrapFrame) {
    crate::dev::watch(); // the first moment at which threads can be made
    let path = crate::option("init").unwrap_or("/sbin/init");
    let mut argv = vec![path.as_bytes().to_vec()];
    if let Some(a) = crate::option("args") {
        argv.extend(a.split(',').map(|s| s.as_bytes().to_vec()));
    }
    let console = fs::at("/dev/console").and_then(|d| File::open(&d, 2));
    let files = sched::current().files();
    if let Ok(c) = console {
        for _ in 0..3 {
            let _ = files.lock().add(c.clone(), 0, false);
        }
    }
    let env = [
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "HOME=/root",
        "TERM=linux",
    ];
    let env = env.iter().map(|s| s.as_bytes().to_vec()).collect();
    let r = fs::at(path).and_then(|d| exec(f, d, path.as_bytes().to_vec(), argv, env, None));
    if let Err(e) = r {
        println!("cannot start {}: error {}", path, e.0);
        arch::power_off(103);
    }
}
