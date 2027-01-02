//! /proc and /sys: the parts that programs read.
use super::file::*;
use super::*;
use crate::cell;
use crate::mm::{frame, space, PAGE};
use crate::proc::{self, Process, Thread};
use crate::sched;
use crate::smp;
use crate::time;
use alloc::string::String;
use alloc::sync::Weak;
use core::fmt::Write;

type Text = fn(&Arc<Process>, &Arc<Thread>) -> Res<Vec<u8>>;
type Target = fn(&Arc<Process>) -> Res<Spot>;
enum Node {
    Root,
    Folder(&'static [(&'static str, Fixed)]),
    Cpus,
    File(fn() -> String),
    Pid(Weak<Process>),
    Task(Weak<Process>),
    Text(Weak<Process>, Weak<Thread>, Text),
    Write(Weak<Process>, &'static str),
    Jump(Weak<Process>, Target),
    Fds(Weak<Thread>),
    Fd(Weak<Thread>, i32),
    FdInfos(Weak<Thread>),
    FdInfo(Weak<Thread>, i32),
    Link(String),
}
#[derive(Clone, Copy)]
enum Fixed {
    Dir(&'static [(&'static str, Fixed)]),
    Gen(fn() -> String),
    Str(&'static str),
    Cpus,
}
struct P {
    node: Node,
    ino: u64,
}
fn node(n: Node, ino: u64) -> Arc<dyn Inode> {
    Arc::new(P { node: n, ino })
}
pub fn root() -> Arc<dyn Inode> {
    node(Node::Root, 1)
}
pub fn sys() -> Arc<dyn Inode> {
    node(Node::Folder(SYS), 2)
}

const SYS: &[(&str, Fixed)] = &[
    ("devices", Fixed::Dir(&[("system", Fixed::Dir(&[("cpu", Fixed::Cpus)]))])),
    ("fs", Fixed::Dir(&[])),
    ("class", Fixed::Dir(&[
        ("net", Fixed::Dir(&[("lo", Fixed::Dir(&[("address", Fixed::Str("00:00:00:00:00:00\n"))]))])),
        ("rtc", Fixed::Dir(&[("rtc0", Fixed::Dir(&[("since_epoch", Fixed::Gen(|| format!("{}\n", time::hardware())))]))])),
    ])),
    ("kernel", Fixed::Dir(&[("mm", Fixed::Dir(&[("transparent_hugepage", Fixed::Dir(&[("enabled", Fixed::Str("always madvise [never]\n"))]))]))])),
];
const CPUS: &[(&str, Fixed)] = &[("online", Fixed::Gen(cpus)), ("possible", Fixed::Gen(cpus)), ("present", Fixed::Gen(cpus))];
fn cpus() -> String {
    ranges(smp::all_mask()) + "\n"
}
/// A set of processors in the usual notation, such as 0-3,8.
fn ranges(mut set: u64) -> String {
    let mut s = String::new();
    while set != 0 {
        let from = set.trailing_zeros();
        let n = (set >> from).trailing_ones();
        let comma = if s.is_empty() { "" } else { "," };
        let _ = if n == 1 { write!(s, "{}{}", comma, from) } else { write!(s, "{}{}-{}", comma, from, from + n - 1) };
        set &= !(u64::MAX >> (64 - n) << from);
    }
    s
}
const ROOT: &[(&str, Fixed)] = &[
    ("slabinfo", Fixed::Gen(|| if cell::here() == 0 { crate::mm::heap::table() } else { String::new() })),
    ("cells", Fixed::Gen(|| if cell::here() == 0 { cell::list() } else { String::new() })),
    ("cmdline", Fixed::Gen(|| if cell::here() == 0 { crate::CMDLINE.get().clone() + "\n" } else { String::from("\n") })),
    ("cpuinfo", Fixed::Gen(crate::arch::cpuinfo)),
    ("filesystems", Fixed::Str("nodev\tproc\nnodev\tsysfs\nnodev\ttmpfs\nnodev\tdevpts\n")),
    ("loadavg", Fixed::Gen(|| format!("0.00 0.00 0.00 {}/{} {}\n", sched::running(cell::mine().map(|c| &**c)), proc::thread_count(), if cell::here() == 0 { proc::FORKS.get() as i32 } else { cell::seen(sched::current().proc.pid) }))),
    ("meminfo", Fixed::Gen(meminfo)),
    ("stat", Fixed::Gen(stat)),
    ("uptime", Fixed::Gen(|| {
        let (u, i) = (time::now() / 10_000_000, smp::all().iter().map(sched::idle_ns).sum::<u64>() / 10_000_000);
        format!("{}.{:02} {}.{:02}\n", u / 100, u % 100, i / 100, i % 100)
    })),
    ("version", Fixed::Gen(|| format!("Linux version {} (fridolin-os) #1 {}\n", crate::syscall::RELEASE, crate::arch::NAME))),
    ("devices", Fixed::Str("Character devices:\n  1 mem\n  5 /dev/tty\n136 pts\n")),
    ("interrupts", Fixed::Str("           CPU0\n")),
    ("swaps", Fixed::Str("Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n")),
    ("vmstat", Fixed::Gen(|| format!("nr_free_pages {}\npgfault 0\n", frame::free_pages()))),
    ("net", Fixed::Dir(NET)),
    ("sys", Fixed::Dir(&[
        ("kernel", Fixed::Dir(&[
            ("arch", Fixed::Str(if cfg!(target_arch = "x86_64") { "x86_64\n" } else { "aarch64\n" })),
            ("cap_last_cap", Fixed::Str("40\n")),
            ("core_pattern", Fixed::Str("core\n")),
            ("hostname", Fixed::Gen(|| crate::syscall::hostname() + "\n")),
            ("ngroups_max", Fixed::Str("65536\n")),
            ("osrelease", Fixed::Gen(|| format!("{}\n", crate::syscall::RELEASE))),
            ("ostype", Fixed::Str("Linux\n")),
            ("overflowuid", Fixed::Str("65534\n")),
            ("overflowgid", Fixed::Str("65534\n")),
            ("pid_max", Fixed::Str("4194304\n")),
            ("shmall", Fixed::Str("18446744073692774399\n")),
            ("shmmax", Fixed::Str("18446744073692774399\n")),
            ("shmmni", Fixed::Str("4096\n")),
            ("threads-max", Fixed::Str("30000\n")),
            ("version", Fixed::Str("#1\n")),
            ("yama", Fixed::Dir(&[("ptrace_scope", Fixed::Str("1\n"))])),
            ("random", Fixed::Dir(&[
                ("boot_id", Fixed::Gen(|| { static ID: Mutex<Option<String>> = Mutex::new(None); ID.lock().get_or_insert_with(uuid).clone() })),
                ("uuid", Fixed::Gen(uuid)),
                ("entropy_avail", Fixed::Str("256\n")),
            ])),
            ("seccomp", Fixed::Dir(&[("actions_avail", Fixed::Str("\n"))])),
        ])),
        ("vm", Fixed::Dir(&[
            ("overcommit_memory", Fixed::Str("1\n")),
            ("max_map_count", Fixed::Str("1048576\n")),
            ("mmap_min_addr", Fixed::Str("65536\n")),
            ("swappiness", Fixed::Str("0\n")),
        ])),
        ("fs", Fixed::Dir(&[
            ("file-max", Fixed::Str("1048576\n")),
            ("nr_open", Fixed::Str("1048576\n")),
            ("pipe-max-size", Fixed::Str("1048576\n")),
            ("inotify", Fixed::Dir(&[
                ("max_queued_events", Fixed::Str("16384\n")),
                ("max_user_instances", Fixed::Str("8192\n")),
                ("max_user_watches", Fixed::Str("1048576\n")),
            ])),
        ])),
        ("net", Fixed::Dir(&[
            ("core", Fixed::Dir(&[("somaxconn", Fixed::Str("4096\n"))])),
            ("ipv4", Fixed::Dir(&[("ip_local_port_range", Fixed::Str("32768\t60999\n")), ("tcp_keepalive_time", Fixed::Str("7200\n"))])),
            ("ipv6", Fixed::Dir(&[("conf", Fixed::Dir(&[("all", Fixed::Dir(&[("disable_ipv6", Fixed::Str("0\n"))]))]))])),
        ])),
    ])),
];
const NET: &[(&str, Fixed)] = &[
    ("dev", Fixed::Str("Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0\n")),
    ("if_inet6", Fixed::Str("00000000000000000000000000000001 01 80 10 80       lo\n")),
    ("route", Fixed::Str("Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n")),
    ("tcp", Fixed::Str("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n")),
    ("tcp6", Fixed::Str("  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n")),
    ("udp", Fixed::Str("   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n")),
    ("unix", Fixed::Str("Num       RefCount Protocol Flags    Type St Inode Path\n")),
];
fn uuid() -> String {
    let (a, b) = (crate::random::number(), crate::random::number());
    format!("{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}\n", a as u32, a >> 32 & 0xffff, a >> 48 & 0xfff, b & 0x3fff | 0x8000, b >> 16)
}
fn meminfo() -> String {
    let (t, f) = frame::seen();
    // A cell cannot make the machine forget files.
    let files = if crate::cell::here() == 0 { super::store::pages() + super::image::pages() } else { 0 };
    let (t, f, files) = (t * 4, f * 4, files * 4);
    let mut s = String::new();
    for (n, v) in [
        ("MemTotal", t),
        ("MemFree", f),
        ("MemAvailable", f + files),
        ("Buffers", 0),
        ("Cached", files),
        ("SwapCached", 0),
        ("Active", t - f),
        ("Inactive", 0),
        ("SwapTotal", 0),
        ("SwapFree", 0),
        ("Dirty", 0),
        ("Shmem", 0),
        ("VmallocUsed", crate::mm::patch::USED.get() * 4),
        ("Slab", *crate::mm::heap::USED.get() / 1024),
        ("CommitLimit", t),
        ("Committed_AS", 0),
        ("HugePages_Total", 0),
        ("Hugepagesize", 2048),
    ] {
        let unit = if n == "HugePages_Total" { "" } else { " kB" };
        let _ = writeln!(s, "{:<15} {:>8}{}", format!("{}:", n), v, unit);
    }
    s
}
fn stat() -> String {
    let up = time::now() / 10_000_000;
    let mut lines = String::new();
    let (mut busy, mut idle) = (0, 0);
    for c in smp::all() {
        let i = sched::idle_ns(c) / 10_000_000;
        let b = up.saturating_sub(i);
        let _ = writeln!(lines, "cpu{} {} 0 0 {} 0 0 0 0 0 0", c.id.get(), b, i);
        (busy, idle) = (busy + b, idle + i);
    }
    format!(
        "cpu  {} 0 0 {} 0 0 0 0 0 0\n{}intr 0\nctxt {}\nbtime {}\nprocesses {}\nprocs_running {}\nprocs_blocked 0\n",
        busy,
        idle,
        lines,
        sched::switches(),
        time::offset() / 1_000_000_000,
        proc::FORKS.get() + 1,
        sched::running(cell::mine().map(|c| &**c))
    )
}

// ---- one process ----
const TEXTS: &[(&str, Text)] = &[
    ("cmdline", |p, _| Ok(memory(p, |l| l.args))),
    ("environ", |p, _| proc::may_look(p).map(|_| memory(p, |l| l.env))),
    ("auxv", |p, _| proc::may_look(p).map(|_| p.space().map_or(Vec::new(), |s| s.inner.lock().auxv.clone()))),
    ("comm", |_, t| Ok([&t.name.get()[..], b"\n"].concat())),
    ("maps", |p, _| proc::may_look(p).map(|_| maps(p, false))),
    ("smaps", |p, _| proc::may_look(p).map(|_| maps(p, true))),
    ("smaps_rollup", |p, _| proc::may_look(p).map(|_| rollup(p))),
    ("stat", |p, t| Ok(pid_stat(p, t).into_bytes())),
    ("statm", |p, _| Ok(statm(p).into_bytes())),
    ("status", |p, t| Ok(status(p, t).into_bytes())),
    ("limits", |p, _| Ok(limits(p).into_bytes())),
    ("cgroup", |_, _| Ok(b"0::/\n".to_vec())),
    ("mounts", |_, _| Ok(mounts(false).into_bytes())),
    ("mountinfo", |_, _| Ok(mounts(true).into_bytes())),
    ("uid_map", |_, _| Ok(cell::map(false).into_bytes())),
    ("gid_map", |_, _| Ok(cell::map(true).into_bytes())),
    ("setgroups", |_, _| Ok(if cell::here() == 0 { &b"allow\n"[..] } else { b"deny\n" }.to_vec())),
    ("personality", |_, _| Ok(b"00000000\n".to_vec())),
    ("wchan", |_, _| Ok(b"0".to_vec())),
    ("io", |_, _| Ok(b"rchar: 0\nwchar: 0\nsyscr: 0\nsyscw: 0\nread_bytes: 0\nwrite_bytes: 0\ncancelled_write_bytes: 0\n".to_vec())),
    ("sessionid", |_, _| Ok(b"4294967295".to_vec())),
    ("loginuid", |_, _| Ok(b"4294967295".to_vec())),
];
const WRITES: &[&str] = &["oom_score_adj", "oom_adj", "coredump_filter", "oom_score", "clear_refs"];
const JUMPS: &[(&str, Target)] = &[
    ("exe", |p| p.exe.lock().clone().ok_or(ENOENT)),
    ("cwd", |p| p.leader().map(|t| t.place().cwd).ok_or(ENOENT)),
    ("root", |p| p.leader().map(|t| t.place().root).ok_or(ENOENT)),
];
const NAMESPACES: &[&str] = &["cgroup", "ipc", "mnt", "net", "pid", "user", "uts"];

fn memory(p: &Arc<Process>, which: fn(&space::Layout) -> (usize, usize)) -> Vec<u8> {
    let Some(s) = p.space() else { return Vec::new() };
    let (a, b) = which(&s.inner.lock().layout);
    let mut v = vec![0u8; (b - a).min(1 << 20)];
    let n = s.peek(a, &mut v);
    v.truncate(n);
    v
}
fn maps(p: &Arc<Process>, detail: bool) -> Vec<u8> {
    let Some(s) = p.space() else { return Vec::new() };
    // Of each area: its pages, and how many of its own it still shares after a fork.
    let rows: Vec<(usize, space::Area, usize, usize)> = {
        let i = s.inner.lock();
        let mut v = Vec::new();
        for (a, x) in i.areas.iter() {
            let (mut n, mut both) = (0, 0);
            if detail {
                i.pt.each(*a, x.end, |_, e| {
                    n += 1;
                    both += (x.back.is_none() && frame::refs(crate::arch::pte::addr(*e)) > 1) as usize;
                });
            }
            v.push((*a, x.clone(), n, both));
        }
        v
    };
    let root = sched::current().place().root;
    let mut out = Vec::new();
    for (start, a, pages, both) in rows {
        let f = |b: u8, c: char| if a.prot & b != 0 { c } else { '-' };
        let (off, dev, ino, name) = match &a.back {
            Some(b) => {
                let s = b.spot.inode.stat();
                (b.off, s.dev, s.ino, b.spot.path(&root))
            }
            None => (
                0,
                0,
                0,
                match a.tag {
                    space::Tag::Heap => b"[heap]".to_vec(),
                    space::Tag::Stack => b"[stack]".to_vec(),
                    space::Tag::Helpers => b"[vdso]".to_vec(),
                    space::Tag::None => Vec::new(),
                },
            ),
        };
        let mut l = format!(
            "{:08x}-{:08x} {}{}{}{} {:08x} {:02x}:{:02x} {} ",
            start,
            a.end,
            f(1, 'r'),
            f(2, 'w'),
            f(4, 'x'),
            if a.shared { 's' } else { 'p' },
            off,
            dev >> 8,
            dev & 255,
            ino
        );
        if !name.is_empty() {
            while l.len() < 73 {
                l.push(' ');
            }
        }
        out.extend_from_slice(l.as_bytes());
        out.extend_from_slice(&name);
        out.push(b'\n');
        if detail {
            let kb = |n: usize| n * 4;
            let l = format!(
                "Size:           {:>8} kB\nKernelPageSize:        4 kB\nMMUPageSize:           4 kB\nRss:            {:>8} kB\nPss:            {:>8} kB\nShared_Clean:          0 kB\nShared_Dirty:   {:>8} kB\nPrivate_Clean:         0 kB\nPrivate_Dirty:  {:>8} kB\nAnonymous:      {:>8} kB\nSwap:                  0 kB\nVmFlags: rd\n",
                (a.end - start) / 1024, kb(pages), kb(pages - both / 2), kb(both), kb(pages - both), if a.back.is_none() { kb(pages) } else { 0 }
            );
            out.extend_from_slice(l.as_bytes());
        }
    }
    out
}
fn rollup(p: &Arc<Process>) -> Vec<u8> {
    let rss = p.space().map_or(0, |s| s.inner.lock().rss) * 4;
    format!("00000000-7fffffffffff ---p 00000000 00:00 0                          [rollup]\nRss:            {:>8} kB\nPss:            {:>8} kB\nPrivate_Dirty:  {:>8} kB\nSwap:                  0 kB\n", rss, rss, rss).into_bytes()
}
fn letter(p: &Process, t: &Thread) -> char {
    if p.status.get().is_some() {
        'Z'
    } else if p.stopped.get().is_some() {
        'T'
    } else if t.state.get() == sched::State::Sleeping {
        'S'
    } else {
        'R'
    }
}
struct Numbers {
    size: usize,
    rss: usize,
    peak: usize,
    l: space::Layout,
    brk: usize,
    data: usize,
}
fn numbers(p: &Process) -> Numbers {
    p.space().map_or(Numbers { size: 0, rss: 0, peak: 0, l: Default::default(), brk: 0, data: 0 }, |s| {
        let i = s.inner.lock();
        let data = i.areas.iter().filter(|(_, a)| a.prot & 2 != 0 && !a.shared).map(|(s, a)| a.end - s).sum();
        Numbers { size: i.mapped_bytes(), rss: i.rss, peak: i.peak, l: i.layout, brk: i.brk_start, data }
    })
}
fn pid_stat(p: &Arc<Process>, t: &Arc<Thread>) -> String {
    let n = numbers(p);
    let (tty, group) = p.tty.lock().as_ref().map_or((0, -1), |t| (t.device(), t.group()));
    let cpu = p.cpu_ns() / 10_000_000;
    let kids = p.used_children.get() / 10_000_000;
    let threads = p.threads.lock().len();
    let mask = t.sig.lock().mask;
    let pend = crate::signal::pending_set(t);
    format!(
        "{} ({}) {} {} {} {} {} {} 4194304 0 0 0 0 {} 0 {} 0 20 0 {} 0 {} {} {} 18446744073709551615 {} {} {} 0 0 {} {} 0 0 0 0 0 {} 0 0 0 0 0 0 {} {} {} {} {} {} {} 0\n",
        cell::seen(t.tid.get()),
        String::from_utf8_lossy(&t.name.get()),
        letter(p, t),
        cell::seen(p.parent_pid()),
        cell::seen(p.pgid.get()),
        cell::seen(p.sid.get()),
        tty,
        group,
        cpu,
        kids,
        threads,
        p.start / 10_000_000,
        n.size,
        n.rss,
        n.l.code.0,
        n.l.code.1,
        n.l.stack,
        pend as u32,
        mask as u32,
        p.exit_signal.get(),
        n.l.data.0,
        n.l.data.1,
        n.brk,
        n.l.args.0,
        n.l.args.1,
        n.l.env.0,
        n.l.env.1,
    )
}
fn statm(p: &Arc<Process>) -> String {
    let n = numbers(p);
    format!("{} {} {} {} 0 {} 0\n", n.size / PAGE, n.rss, n.rss / 4, (n.l.code.1 - n.l.code.0).div_ceil(PAGE), n.data / PAGE)
}
fn status(p: &Arc<Process>, t: &Arc<Thread>) -> String {
    let n = numbers(p);
    let c = t.cred.lock().clone();
    let (mask, own) = {
        let s = t.sig.lock();
        (s.mask, s.pending.set)
    };
    let shared = p.pending.lock().set;
    let h = t.hand.lock().clone();
    let (mut ign, mut cat) = (0u64, 0u64);
    for s in 1..=64 {
        match h.lock().get(s).handler {
            0 => {}
            1 => ign |= crate::signal::bit(s),
            _ => cat |= crate::signal::bit(s),
        }
    }
    let l = letter(p, t);
    let word = match l {
        'R' => "running",
        'S' => "sleeping",
        'T' => "stopped",
        _ => "zombie",
    };
    // Only those outside hear that there are cells.
    let inside = if cell::here() == 0 && p.cell_id() != 0 { format!("Cell:\t{}\n", p.cell_id()) } else { String::new() };
    let groups: Vec<String> = c.groups.iter().map(|g| format!("{} ", cell::gid(*g))).collect();
    format!(
        "Name:\t{}\nUmask:\t{:04o}\nState:\t{} ({})\nTgid:\t{}\nNgid:\t0\nPid:\t{}\nPPid:\t{}\nTracerPid:\t0\nUid:\t{}\t{}\t{}\t{}\nGid:\t{}\t{}\t{}\t{}\nFDSize:\t256\nGroups:\t{}\nNStgid:\t{}\nNSpid:\t{}\nNSpgid:\t{}\nNSsid:\t{}\nVmPeak:\t{:>8} kB\nVmSize:\t{:>8} kB\nVmLck:\t       0 kB\nVmPin:\t       0 kB\nVmHWM:\t{:>8} kB\nVmRSS:\t{:>8} kB\nRssAnon:\t{:>8} kB\nRssFile:\t       0 kB\nRssShmem:\t       0 kB\nVmData:\t{:>8} kB\nVmStk:\t    8192 kB\nVmExe:\t{:>8} kB\nVmLib:\t       0 kB\nVmPTE:\t       0 kB\nVmSwap:\t       0 kB\nCoreDumping:\t0\nTHP_enabled:\t0\nThreads:\t{}\nSigQ:\t0/32768\nSigPnd:\t{:016x}\nShdPnd:\t{:016x}\nSigBlk:\t{:016x}\nSigIgn:\t{:016x}\nSigCgt:\t{:016x}\nCapInh:\t{:016x}\nCapPrm:\t{:016x}\nCapEff:\t{:016x}\nCapBnd:\t{:016x}\nCapAmb:\t{:016x}\nNoNewPrivs:\t{}\nSeccomp:\t0\nSeccomp_filters:\t0\nCpus_allowed:\t{:x}\nCpus_allowed_list:\t{}\nMems_allowed:\t1\nMems_allowed_list:\t0\nvoluntary_ctxt_switches:\t0\nnonvoluntary_ctxt_switches:\t0\n{}",
        String::from_utf8_lossy(&t.name.get()), t.place().umask, l, word, cell::seen(p.pid), cell::seen(t.tid.get()), cell::seen(p.parent_pid()),
        cell::uid(c.uid), cell::uid(c.euid), cell::uid(c.suid), cell::uid(c.fsuid), cell::gid(c.gid), cell::gid(c.egid), cell::gid(c.sgid), cell::gid(c.fsgid), groups.concat(), cell::seen(p.pid), cell::seen(t.tid.get()), cell::seen(p.pgid.get()), cell::seen(p.sid.get()),
        n.size / 1024, n.size / 1024, n.peak * 4, n.rss * 4, n.rss * 4, n.data / 1024, (n.l.code.1 - n.l.code.0) / 1024,
        p.threads.lock().len(), own, shared, mask, ign, cat, c.inheritable, c.permitted, c.effective, c.bounding, c.ambient, t.no_new_privs.get() as u8, t.affinity.get() & smp::all_mask(), ranges(t.affinity.get() & smp::all_mask()), inside
    )
}
fn limits(p: &Arc<Process>) -> String {
    let l = *p.limits.lock();
    let mut s = String::from("Limit                     Soft Limit           Hard Limit           Units     \n");
    for (i, n, u) in [
        (0, "Max cpu time", "seconds"),
        (1, "Max file size", "bytes"),
        (2, "Max data size", "bytes"),
        (3, "Max stack size", "bytes"),
        (4, "Max core file size", "bytes"),
        (5, "Max resident set", "bytes"),
        (6, "Max processes", "processes"),
        (7, "Max open files", "files"),
        (8, "Max locked memory", "bytes"),
        (9, "Max address space", "bytes"),
        (10, "Max file locks", "locks"),
        (11, "Max pending signals", "signals"),
        (12, "Max msgqueue size", "bytes"),
        (13, "Max nice priority", ""),
        (14, "Max realtime priority", ""),
        (15, "Max realtime timeout", "us"),
    ] {
        let t = |v: u64| if v == u64::MAX { String::from("unlimited") } else { format!("{}", v) };
        let _ = writeln!(s, "{:<25} {:<20} {:<20} {:<10}", n, t(l[i].0), t(l[i].1), u);
    }
    s
}
fn mounts(info: bool) -> String {
    let mut s = String::new();
    let all = cell::mounts();
    let Some(root) = all.first().map(|m| m.spot()) else { return s };
    for (i, m) in all.iter().enumerate() {
        let m = m.spot();
        let kind = match m.inode.fs_type() {
            0x9fa0 if i > 0 && m.path(&root) == b"/sys" => "sysfs",
            0x9fa0 => "proc",
            0x1cd1 => "devpts",
            store::TYPE => "fos",
            _ => "tmpfs",
        };
        let path = String::from_utf8_lossy(&m.path(&root)).into_owned();
        let how = if m.mnt.ro.get() { "ro" } else { "rw" };
        let how = if m.mnt.devices { how.into() } else { format!("{},nosuid,nodev", how) };
        let _ = if info {
            writeln!(s, "{} {} 0:{} / {} {},relatime - {} {} rw", 20 + i, if i == 0 { 1 } else { 20 }, m.inode.stat().dev, path, how, kind, kind)
        } else {
            writeln!(s, "{} {} {} {},relatime 0 0", kind, path, kind, how)
        };
    }
    s
}

impl P {
    fn child_ino(&self, i: usize) -> u64 {
        self.ino * 1000 + i as u64 + 10
    }
    fn fixed(&self, l: &'static [(&'static str, Fixed)], name: &[u8]) -> Res<Arc<dyn Inode>> {
        let i = l.iter().position(|e| e.0.as_bytes() == name).ok_or(ENOENT)?;
        let ino = self.child_ino(i);
        Ok(match l[i].1 {
            Fixed::Dir(d) => node(Node::Folder(d), ino),
            Fixed::Gen(g) => node(Node::File(g), ino),
            Fixed::Str(s) => Arc::new(Static(s, ino)),
            Fixed::Cpus => node(Node::Cpus, ino),
        })
    }
}
/// The device number files here carry.
pub const DEVICE: u64 = 15;
struct Static(&'static str, u64);
impl Inode for Static {
    fn stat(&self) -> Stat {
        Stat { dev: DEVICE, ino: self.1, mode: S_IFREG | 0o444, nlink: 1, ..now() }
    }
    fn open(&self, _: u32) -> Res<Option<Arc<dyn Ops>>> {
        Ok(Some(Arc::new(Snapshot(self.0.as_bytes().to_vec(), None))))
    }
    fn truncate(&self, _: u64) -> Res<()> {
        Ok(())
    }
    fn fs_type(&self) -> u32 {
        0x9fa0
    }
}
fn now() -> Stat {
    let t = time::real();
    Stat { atime: t, mtime: t, ctime: t, ..Default::default() }
}
fn number(name: &[u8]) -> Res<i32> {
    core::str::from_utf8(name).ok().and_then(|s| s.parse().ok()).filter(|n| *n >= 0).ok_or(ENOENT)
}
fn fd_file(t: &Weak<Thread>, fd: i32) -> Res<Arc<File>> {
    let t = t.upgrade().ok_or(ENOENT)?;
    proc::may_look(&t.proc)?;
    let f = t.files.lock().clone().ok_or(ENOENT)?;
    let r = f.lock().get(fd).cloned().map_err(|_| ENOENT);
    r
}
fn fd_numbers(t: &Weak<Thread>) -> Vec<i32> {
    let f = t.upgrade().and_then(|t| t.files.lock().clone());
    f.map_or(Vec::new(), |f| f.lock().numbers())
}
impl Inode for P {
    fn stat(&self) -> Stat {
        let (mode, nlink) = match &self.node {
            Node::Root | Node::Folder(_) | Node::Cpus | Node::Pid(..) | Node::Task(_) => (S_IFDIR | 0o555, 2),
            Node::Fds(_) | Node::FdInfos(_) => (S_IFDIR | 0o500, 2),
            Node::Jump(..) | Node::Link(_) => (S_IFLNK | 0o777, 1),
            Node::Fd(t, fd) => {
                let m = fd_file(t, *fd).map_or(0, |f| f.flags.get() & O_ACCMODE);
                (S_IFLNK | if m != 1 { 0o500 } else { 0 } | if m != 0 { 0o300 } else { 0 }, 1)
            }
            Node::Write(..) => (S_IFREG | 0o644, 1),
            _ => (S_IFREG | 0o444, 1),
        };
        let owner = match &self.node {
            Node::Pid(p) | Node::Text(p, ..) | Node::Write(p, _) | Node::Task(p) => {
                p.upgrade().and_then(|p| p.leader()).map(|t| t.cred.lock().clone())
            }
            Node::Fds(t) | Node::Fd(t, _) => t.upgrade().map(|t| t.cred.lock().clone()),
            _ => None,
        };
        let (uid, gid) = owner.map_or((0, 0), |c| (c.euid, c.egid));
        Stat { dev: DEVICE, ino: self.ino, mode, nlink, uid, gid, ..now() }
    }
    fn lookup(&self, name: &[u8]) -> Res<Arc<dyn Inode>> {
        match &self.node {
            Node::Root => match name {
                b"self" => Ok(node(Node::Link(format!("{}", cell::seen(sched::current().proc.pid))), 3)),
                b"sysrq-trigger" if cell::here() == 0 => Ok(Arc::new(Trigger)),
                b"thread-self" => {
                    let t = sched::current();
                    Ok(node(Node::Link(format!("{}/task/{}", cell::seen(t.proc.pid), cell::seen(t.tid.get()))), 4))
                }
                b"mounts" => Ok(node(Node::Link("self/mounts".into()), 5)),
                _ => match number(name) {
                    Ok(n) => {
                        let p = proc::process(n).or_else(|| proc::thread(n).map(|t| t.proc.clone())).ok_or(ENOENT)?;
                        Ok(node(Node::Pid(Arc::downgrade(&p)), n as u64 * 100_000))
                    }
                    Err(_) => self.fixed(ROOT, name),
                },
            },
            Node::Folder(l) => self.fixed(l, name),
            Node::Cpus => match name.strip_prefix(b"cpu").map(number) {
                Some(Ok(n)) if (n as usize) < smp::count() => Ok(node(Node::Folder(&[]), self.child_ino(100 + n as usize))),
                _ => self.fixed(CPUS, name),
            },
            Node::Pid(w) => {
                let p = w.upgrade().ok_or(ENOENT)?;
                let t = p.leader();
                let tw = t.as_ref().map_or(Weak::new(), Arc::downgrade);
                if let Some(i) = TEXTS.iter().position(|e| e.0.as_bytes() == name) {
                    return Ok(node(Node::Text(w.clone(), tw, TEXTS[i].1), self.ino + 100 + i as u64));
                }
                if let Some(i) = JUMPS.iter().position(|e| e.0.as_bytes() == name) {
                    return Ok(node(Node::Jump(w.clone(), JUMPS[i].1), self.ino + 200 + i as u64));
                }
                if let Some(i) = WRITES.iter().position(|e| e.as_bytes() == name) {
                    return Ok(node(Node::Write(w.clone(), WRITES[i]), self.ino + 300 + i as u64));
                }
                match name {
                    b"fd" => Ok(node(Node::Fds(tw), self.ino + 1)),
                    b"fdinfo" => Ok(node(Node::FdInfos(tw), self.ino + 2)),
                    b"task" => Ok(node(Node::Task(w.clone()), self.ino + 3)),
                    b"net" => Ok(node(Node::Folder(NET), self.ino + 4)),
                    b"ns" => Ok(Arc::new(Ns(self.ino + 5))),
                    _ => Err(ENOENT),
                }
            }
            Node::Task(w) => {
                let p = w.upgrade().ok_or(ENOENT)?;
                let n = number(name)?;
                let t = proc::thread(n).filter(|t| Arc::ptr_eq(&t.proc, &p)).ok_or(ENOENT)?;
                Ok(Arc::new(ThreadFolder(Arc::downgrade(&p), Arc::downgrade(&t), n as u64 * 100_000 + 50_000)))
            }
            Node::Fds(t) => {
                let n = number(name)?;
                fd_file(t, n)?;
                Ok(node(Node::Fd(t.clone(), n), self.ino * 100 + n as u64))
            }
            Node::FdInfos(t) => {
                let n = number(name)?;
                fd_file(t, n)?;
                Ok(node(Node::FdInfo(t.clone(), n), self.ino * 100 + n as u64))
            }
            _ => Err(ENOTDIR),
        }
    }
    fn list(&self) -> Res<Vec<Entry>> {
        let e = |name: &str, mode: u32, i: usize| Entry { name: name.as_bytes().to_vec(), ino: self.child_ino(i), mode };
        let fixed = |l: &'static [(&'static str, Fixed)]| -> Vec<Entry> {
            l.iter().enumerate().map(|(i, x)| e(x.0, if matches!(x.1, Fixed::Dir(_) | Fixed::Cpus) { S_IFDIR } else { S_IFREG }, i)).collect()
        };
        Ok(match &self.node {
            Node::Root => {
                let mut v = fixed(ROOT);
                v.push(e("self", S_IFLNK, 900));
                v.push(e("thread-self", S_IFLNK, 901));
                v.push(e("mounts", S_IFLNK, 902));
                for p in proc::all() {
                    v.push(Entry { name: format!("{}", cell::seen(p.pid)).into_bytes(), ino: p.pid as u64 * 100_000, mode: S_IFDIR });
                }
                v
            }
            Node::Folder(l) => fixed(l),
            Node::Cpus => {
                let mut v = fixed(CPUS);
                v.extend((0..smp::count()).map(|i| e(&format!("cpu{}", i), S_IFDIR, 100 + i)));
                v
            }
            Node::Pid(..) => pid_entries(self.ino),
            Node::Task(w) => {
                let p = w.upgrade().ok_or(ENOENT)?;
                let v: Vec<i32> = p.threads.lock().iter().map(|t| cell::seen(t.tid.get())).collect();
                v.iter().map(|t| Entry { name: format!("{}", t).into_bytes(), ino: *t as u64 * 100_000 + 50_000, mode: S_IFDIR }).collect()
            }
            Node::Fds(t) | Node::FdInfos(t) => {
                let mode = if matches!(self.node, Node::Fds(_)) { S_IFLNK } else { S_IFREG };
                fd_numbers(t).iter().map(|n| Entry { name: format!("{}", n).into_bytes(), ino: self.ino * 100 + *n as u64, mode }).collect()
            }
            _ => return Err(ENOTDIR),
        })
    }
    fn readlink(&self) -> Res<Vec<u8>> {
        match &self.node {
            Node::Link(s) => Ok(s.clone().into_bytes()),
            Node::Fd(t, n) => fd_file(t, *n)?.spot.full(&sched::current().place().root),
            Node::Jump(..) => self.jump().unwrap()?.full(&sched::current().place().root),
            _ => Err(EINVAL),
        }
    }
    fn jump(&self) -> Option<Res<Spot>> {
        match &self.node {
            Node::Jump(p, f) => Some(p.upgrade().ok_or(ENOENT).and_then(|p| proc::may_look(&p).and_then(|_| f(&p)))),
            Node::Fd(t, n) => Some(fd_file(t, *n).and_then(|f| {
                if !f.spot.is_foreign() {
                    return Ok(f.spot.clone());
                }
                if f.spot.is_dir() {
                    return Err(EACCES);
                }
                // What a cell was given from outside can be opened again, but
                // not for more than it was given for.
                Ok(Mount::new(f.spot.d.clone(), crate::cell::here(), f.can_write().is_err(), true).spot())
            })),
            _ => None,
        }
    }
    fn open(&self, _: u32) -> Res<Option<Arc<dyn Ops>>> {
        let (text, w) = match &self.node {
            Node::File(g) => (g().into_bytes(), None),
            Node::Text(p, t, g) => {
                let p = p.upgrade().ok_or(ESRCH)?;
                let t = t.upgrade().or_else(|| p.leader());
                match t {
                    Some(t) => (g(&p, &t)?, None),
                    None if self.ino % 100_000 == 100 + 7 => (zombie_stat(&p), None),
                    None => (Vec::new(), None),
                }
            }
            Node::Write(p, n) => {
                let q = p.upgrade().ok_or(ESRCH)?;
                let v = match *n {
                    "oom_score_adj" | "oom_adj" => format!("{}\n", q.oom_adj.get()),
                    "coredump_filter" => String::from("00000033\n"),
                    _ => String::from("0\n"),
                };
                (v.into_bytes(), Some((p.clone(), *n)))
            }
            Node::FdInfo(t, n) => {
                let f = fd_file(t, *n)?;
                (format!("pos:\t{}\nflags:\t{:07o}\nmnt_id:\t20\nino:\t{}\n", f.pos.get(), f.flags.get(), f.spot.inode.stat().ino).into_bytes(), None)
            }
            _ => return Ok(None),
        };
        Ok(Some(Arc::new(Snapshot(text, w))))
    }
    fn truncate(&self, _: u64) -> Res<()> {
        Ok(())
    }
    fn changing(&self) -> bool {
        true
    }
    fn fs_type(&self) -> u32 {
        0x9fa0
    }
}
fn zombie_stat(p: &Arc<Process>) -> Vec<u8> {
    format!("{} (?) Z {} {} {} 0 -1 0 0 0 0 0 0 0 0 0 20 0 0 0 {} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n", cell::seen(p.pid), cell::seen(p.parent_pid()), cell::seen(p.pgid.get()), cell::seen(p.sid.get()), p.start / 10_000_000)
        .into_bytes()
}
fn pid_entries(ino: u64) -> Vec<Entry> {
    let mut v = Vec::new();
    for (i, t) in TEXTS.iter().enumerate() {
        v.push(Entry { name: t.0.as_bytes().to_vec(), ino: ino + 100 + i as u64, mode: S_IFREG });
    }
    for (i, t) in JUMPS.iter().enumerate() {
        v.push(Entry { name: t.0.as_bytes().to_vec(), ino: ino + 200 + i as u64, mode: S_IFLNK });
    }
    for (i, t) in WRITES.iter().enumerate() {
        v.push(Entry { name: t.as_bytes().to_vec(), ino: ino + 300 + i as u64, mode: S_IFREG });
    }
    for (i, t) in ["fd", "fdinfo", "task", "net", "ns"].iter().enumerate() {
        v.push(Entry { name: t.as_bytes().to_vec(), ino: ino + 1 + i as u64, mode: S_IFDIR });
    }
    v
}
/// /proc/PID/task/TID: like the process's folder, but of this thread.
struct ThreadFolder(Weak<Process>, Weak<Thread>, u64);
impl Inode for ThreadFolder {
    fn stat(&self) -> Stat {
        Stat { dev: DEVICE, ino: self.2, mode: S_IFDIR | 0o555, nlink: 2, ..now() }
    }
    fn lookup(&self, name: &[u8]) -> Res<Arc<dyn Inode>> {
        if let Some(i) = TEXTS.iter().position(|e| e.0.as_bytes() == name) {
            return Ok(node(Node::Text(self.0.clone(), self.1.clone(), TEXTS[i].1), self.2 + 100 + i as u64));
        }
        if name == b"fd" {
            return Ok(node(Node::Fds(self.1.clone()), self.2 + 1));
        }
        if name == b"task" {
            return Err(ENOENT);
        }
        P { node: Node::Pid(self.0.clone()), ino: self.2 }.lookup(name)
    }
    fn list(&self) -> Res<Vec<Entry>> {
        Ok(pid_entries(self.2))
    }
    fn changing(&self) -> bool {
        true
    }
    fn fs_type(&self) -> u32 {
        0x9fa0
    }
}
/// The name spaces of a process: everybody shares the only ones.
struct Ns(u64);
impl Inode for Ns {
    fn stat(&self) -> Stat {
        Stat { dev: DEVICE, ino: self.0, mode: S_IFDIR | 0o511, nlink: 2, ..now() }
    }
    fn lookup(&self, name: &[u8]) -> Res<Arc<dyn Inode>> {
        let i = NAMESPACES.iter().position(|n| n.as_bytes() == name).ok_or(ENOENT)?;
        Ok(node(Node::Link(format!("{}:[{}]", NAMESPACES[i], 4_026_531_835u64 + i as u64)), 6 + i as u64))
    }
    fn list(&self) -> Res<Vec<Entry>> {
        Ok(NAMESPACES.iter().enumerate().map(|(i, n)| Entry { name: n.as_bytes().to_vec(), ino: 6 + i as u64, mode: S_IFLNK }).collect())
    }
    fn fs_type(&self) -> u32 {
        0x9fa0
    }
}
/// Root writes "c" here, and the kernel stops as if it had found a fault of its
/// own. So a test can crash a bucket, or see what a crash leaves on the disk.
struct Trigger;
impl Inode for Trigger {
    fn stat(&self) -> Stat {
        Stat { dev: DEVICE, ino: 9, mode: S_IFREG | 0o200, nlink: 1, ..now() }
    }
    fn open(&self, _: u32) -> Res<Option<Arc<dyn Ops>>> {
        Ok(Some(Arc::new(Trigger)))
    }
    fn truncate(&self, _: u64) -> Res<()> {
        Ok(())
    }
    fn fs_type(&self) -> u32 {
        0x9fa0
    }
}
impl Ops for Trigger {
    fn write(&self, _: &File, buf: &mut Buf, _: u64) -> Res {
        if !crate::proc::cred().has(crate::proc::cap::SYS_ADMIN) {
            return Err(EPERM);
        }
        let b = buf.take_all()?;
        if b.first() == Some(&b'c') {
            panic!("somebody asked for it");
        }
        // What is said about calls: nothing, those that fail, or all.
        if let Some(n @ b'0'..=b'2') = b.first() {
            crate::syscall::TRACE.set((n - b'0') as u32);
        }
        Ok(b.len())
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
/// The text of a generated file, taken when it was opened.
struct Snapshot(Vec<u8>, Option<(Weak<Process>, &'static str)>);
impl Ops for Snapshot {
    fn read(&self, _: &File, buf: &mut Buf, off: u64) -> Res {
        let at = (off as usize).min(self.0.len());
        buf.put(&self.0[at..])
    }
    fn write(&self, _: &File, buf: &mut Buf, _: u64) -> Res {
        let Some((p, name)) = &self.1 else { return Err(EACCES) };
        let b = buf.take_all()?;
        if name.starts_with("oom") {
            let v = core::str::from_utf8(&b).ok().and_then(|s| s.trim().parse::<i32>().ok()).ok_or(EINVAL)?;
            let p = p.upgrade().ok_or(ESRCH)?;
            let may = crate::proc::cred().has(crate::proc::cap::SYS_RESOURCE);
            match *name {
                "oom_score" => return Err(EACCES),
                _ if !(-1000..=1000).contains(&v) => return Err(EINVAL),
                _ if v < p.oom_least.get() && !may => return Err(EACCES),
                _ => {}
            }
            p.oom_adj.set(v);
            if may {
                p.oom_least.set(v);
            }
        }
        Ok(b.len())
    }
    fn seekable(&self) -> bool {
        true
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
