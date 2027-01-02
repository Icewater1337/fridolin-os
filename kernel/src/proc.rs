//! Processes and threads: how they start, end, and are waited for.
use crate::arch::{self, TrapFrame};
use crate::cell::{self, Cell};
use crate::errno::*;
use crate::fs::{FdTable, Place, Spot, Stat};
use crate::mm::frame::Frame;
use crate::mm::heap;
use crate::mm::space::Space;
use crate::mm::user;
use crate::sched::{self, State};
use crate::signal::{self, Handlers, Info, Pending};
use crate::sync::{Global, Mutex, Var};
use crate::time;
use crate::tty::Tty;
use crate::wait::{self, WaitQueue};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

pub const STACK_ORDER: usize = 3;
pub const STACK_SIZE: usize = 4096 << STACK_ORDER;

/// Who a thread acts as.
#[derive(Clone, PartialEq)]
pub struct Cred {
    pub uid: u32,
    pub euid: u32,
    pub suid: u32,
    pub fsuid: u32,
    pub gid: u32,
    pub egid: u32,
    pub sgid: u32,
    pub fsgid: u32,
    pub groups: Vec<u32>,
    /// Single rights, one bit each: what counts now, what may be switched on,
    /// what is handed on, and the most there can ever be.
    pub effective: u64,
    pub permitted: u64,
    pub inheritable: u64,
    pub ambient: u64,
    pub bounding: u64,
    /// "securebits": bit 0 root is nobody special, 2 a change of user changes
    /// no rights, 4 it leaves the permitted ones, 6 no new ambient ones.
    /// Each has a lock in the bit above it.
    pub bits: u32,
    /// In a cell with people of its own (docs/CELLS.md): the number that is root
    /// there, the first of theirs. What rights they have is for what is theirs.
    pub people: Option<u32>,
    /// A user and its group whose files this one may use as if they were its own, and
    /// so may everybody in the cells it makes (docs/CELLS.md). Only root gives that.
    pub friend: Option<(u32, u32)>,
}
/// So many numbers such a cell has. Those of user U are U * 65536 and up.
pub const PEOPLE: u32 = 65536;
/// The single rights that root's power is made of, numbered as in the manual
/// page capabilities(7), from which the rules here come, too.
pub mod cap {
    pub const CHOWN: u32 = 0;
    pub const DAC_OVERRIDE: u32 = 1;
    pub const DAC_READ_SEARCH: u32 = 2;
    pub const FOWNER: u32 = 3;
    pub const FSETID: u32 = 4;
    pub const KILL: u32 = 5;
    pub const SETGID: u32 = 6;
    pub const SETUID: u32 = 7;
    pub const SETPCAP: u32 = 8;
    pub const NET_BIND_SERVICE: u32 = 10;
    pub const NET_ADMIN: u32 = 12;
    pub const IPC_OWNER: u32 = 15;
    pub const SYS_CHROOT: u32 = 18;
    pub const SYS_PTRACE: u32 = 19;
    pub const SYS_ADMIN: u32 = 21;
    pub const SYS_BOOT: u32 = 22;
    pub const SYS_NICE: u32 = 23;
    pub const SYS_RESOURCE: u32 = 24;
    pub const SYS_TIME: u32 = 25;
    pub const MKNOD: u32 = 27;
    /// Those that are about files: they follow the user that counts for files.
    pub const FILES: u64 = 1 << 32 | 1 << MKNOD | 1 << 9 | 0b11111;
    /// What root in a cell with people of its own can have: nothing that reaches
    /// further than that cell.
    pub const OF_PEOPLE: u64 = 1 << CHOWN | 1 << DAC_OVERRIDE | 1 << FOWNER | 1 << FSETID | 1 << KILL | 1 << SETGID | 1 << SETUID | 1 << SETPCAP | 1 << NET_BIND_SERVICE | 1 << SYS_CHROOT;
}
pub const ALL_CAPS: u64 = (1 << 41) - 1;
impl Cred {
    /// A user without any rights, and without a way to get some.
    pub fn plain(uid: u32, gid: u32) -> Cred {
        Cred { uid, euid: uid, suid: uid, fsuid: uid, gid, egid: gid, sgid: gid, fsgid: gid, groups: Vec::new(), effective: 0, permitted: 0, inheritable: 0, ambient: 0, bounding: 0, bits: 0, people: None, friend: None }
    }
    /// One of the people of a cell.
    pub fn one_of(first: u32, uid: u32, gid: u32, groups: Vec<u32>) -> Cred {
        let most = if uid == first { cap::OF_PEOPLE } else { 0 };
        Cred { effective: most, permitted: most, bounding: cap::OF_PEOPLE, groups, people: Some(first), ..Cred::plain(uid, gid) }
    }
    /// A right over the machine: nobody in a cell has one. Whoever asks for a
    /// right that people of a cell may have too has to say so, with the next two.
    pub fn has(&self, right: u32) -> bool {
        self.people.is_none() && self.has_here(right)
    }
    /// A right over the caller's own cell.
    pub fn has_here(&self, right: u32) -> bool {
        self.effective >> right & 1 != 0
    }
    /// A right over something that belongs to that user and group.
    pub fn has_over(&self, right: u32, uid: u32, gid: u32) -> bool {
        self.has_here(right) && self.knows(uid) && self.knows(gid)
    }
    /// Does a file of this user count as one's own?
    pub fn likes(&self, uid: u32) -> bool {
        self.friend.is_some_and(|f| f.0 == uid)
    }
    /// Whose a new file in that folder is. What is made in a friend's folder is the friend's.
    pub fn new_owner(&self, folder: &Stat) -> (u32, u32) {
        let (uid, gid) = self.friend.filter(|f| f.0 == folder.uid).unwrap_or((self.fsuid, self.fsgid));
        (uid, if folder.mode & 0o2000 != 0 { folder.gid } else { gid })
    }
    fn knows(&self, id: u32) -> bool {
        self.people.is_none_or(|first| id.wrapping_sub(first) < PEOPLE)
    }
    /// Is that one of this user's people? It may do with their files and programs
    /// what root may do with everybody's. Not from within a cell.
    /// May files of `s` be given to these (u32::MAX: left as they are)?
    pub fn may_give(&self, s: &Stat, uid: u32, gid: u32) -> bool {
        let mine = |u: u32, own: u32| u == u32::MAX || u == own || self.leads(u);
        // In a cell there is no number for anybody else.
        self.has_over(cap::CHOWN, s.uid, s.gid)
            || (self.leads(s.uid) || may_lead(self.fsuid) && s.uid == self.fsuid && crate::cell::here() == 0) && mine(uid, self.fsuid) && mine(gid, self.fsgid)
            || self.fsuid == s.uid && (uid == u32::MAX || uid == s.uid) && (gid == u32::MAX || gid == self.fsgid || self.groups.contains(&gid))
    }
    pub fn leads(&self, uid: u32) -> bool {
        may_lead(self.fsuid) && uid / PEOPLE == self.fsuid && crate::cell::here() == 0
    }
    /// After a change of user: `was` is how it was before.
    pub fn user_changed(&mut self, was: &Cred) {
        if self.bits & 4 != 0 {
            return;
        }
        let r = self.people.unwrap_or(0);
        let root = |c: &Cred| c.uid == r || c.euid == r || c.suid == r;
        if root(was) && !root(self) {
            if self.bits & 16 == 0 {
                self.permitted = 0;
            }
            self.ambient = 0;
        }
        if was.euid == r && self.euid != r {
            self.effective = 0;
        } else if was.euid != r && self.euid == r {
            self.effective = self.permitted;
        } else if was.fsuid == r && self.fsuid != r {
            self.effective &= !cap::FILES;
        } else if was.fsuid != r && self.fsuid == r {
            self.effective |= self.permitted & cap::FILES;
        }
        self.effective &= self.permitted;
    }
    /// The rights of a new program. `limited`: it may not gain any.
    pub fn exec(&mut self, was: &Cred, limited: bool) {
        if self.euid != was.euid || self.egid != was.egid {
            self.ambient = 0;
        }
        let root = self.people.unwrap_or(0);
        if self.bits & 1 == 0 && (self.uid == root || self.euid == root) {
            self.permitted = self.inheritable | self.bounding;
            if limited {
                self.permitted &= was.permitted;
            }
            self.effective = if self.euid == root { self.permitted } else { self.ambient };
        } else {
            self.permitted = self.ambient;
            self.effective = self.ambient;
        }
        self.bits &= !16;
    }
    /// May this user do `want` (4 read, 2 write, 1 execute or enter)?
    pub fn check(&self, s: &Stat, want: u32) -> Res<()> {
        let shift = if self.fsuid == s.uid || self.likes(s.uid) {
            6
        } else if self.fsgid == s.gid || self.groups.contains(&s.gid) {
            3
        } else {
            0
        };
        if (s.mode >> shift) & want == want {
            return Ok(());
        }
        let dir = s.mode & crate::fs::S_IFMT == crate::fs::S_IFDIR;
        let all = self.over(cap::DAC_OVERRIDE, s) && (dir || want & 1 == 0 || s.mode & 0o111 != 0);
        let look = self.over(cap::DAC_READ_SEARCH, s) && (want == 4 || dir && want & 2 == 0);
        if all || look {
            Ok(())
        } else {
            Err(EACCES)
        }
    }
    fn over(&self, right: u32, s: &Stat) -> bool {
        self.has_over(right, s.uid, s.gid) || self.leads(s.uid) || self.likes(s.uid) && self.has_here(right)
    }
    /// The set-user-ID bits of a program in a cell count only among its people.
    pub fn may_become(&self, s: &Stat) -> bool {
        self.knows(s.uid) && self.knows(s.gid)
    }
    pub fn check_sticky(&self, dir: &Stat, s: &Stat) -> Res<()> {
        if dir.mode & 0o1000 != 0 && !self.over(cap::FOWNER, s) && ![s.uid, dir.uid].iter().any(|u| self.fsuid == *u || self.likes(*u)) {
            Err(EPERM)
        } else {
            Ok(())
        }
    }
    pub fn owns(&self, s: &Stat) -> Res<()> {
        if self.over(cap::FOWNER, s) || self.fsuid == s.uid || self.likes(s.uid) {
            Ok(())
        } else {
            Err(EPERM)
        }
    }
}

/// Can this user have people? Not root, whose are all, and not "nobody".
pub fn may_lead(uid: u32) -> bool {
    (1..65534).contains(&uid)
}
/// Does the caller have this right over its own cell?
pub fn right_here(which: u32) -> Res<()> {
    if cred().has_here(which) { Ok(()) } else { Err(EPERM) }
}
/// Does the caller have this right over the machine?
pub fn right(which: u32) -> Res<()> {
    if cred().has(which) {
        Ok(())
    } else {
        Err(EPERM)
    }
}
/// May the caller change how another program runs? If it is its own, or with
/// that right.
pub fn may_change(p: &Arc<Process>, which: u32) -> Res<()> {
    if Arc::ptr_eq(p, &sched::current().proc) {
        return Ok(());
    }
    let c = cred();
    let o = p.leader().map(|t| t.cred.lock().clone());
    if o.is_some_and(|o| c.euid == o.uid || c.euid == o.euid) {
        return Ok(());
    }
    right(which)
}
/// May the caller look inside another program: its memory, its environment,
/// its open files? ptrace(2) has the rules.
pub fn may_look(p: &Arc<Process>) -> Res<()> {
    if Arc::ptr_eq(p, &sched::current().proc) {
        return Ok(());
    }
    let c = cred();
    if c.has(cap::SYS_PTRACE) {
        return Ok(());
    }
    let Some(o) = p.leader().map(|t| t.cred.lock().clone()) else { return Ok(()) };
    let same = [o.uid, o.euid, o.suid] == [c.fsuid; 3] && [o.gid, o.egid, o.sgid] == [c.fsgid; 3];
    if same && o.permitted & !c.permitted == 0 && p.dumpable.get() == 1 {
        Ok(())
    } else {
        Err(EACCES)
    }
}

/// Lets the parent of a vfork continue.
pub struct Release {
    pub done: Var<bool>,
    pub queue: WaitQueue,
}
impl Release {
    fn go(&self) {
        self.done.set(true);
        self.queue.wake();
    }
}

pub struct Thread {
    pub tid: Var<i32>,
    pub proc: Arc<Process>,
    pub name: Var<Short>,
    // scheduler
    pub state: Var<State>,
    pub queued: Var<bool>,
    pub cpu: Var<Option<usize>>, // the processor it is on
    pub last: Var<usize>,        // and was on before
    pub affinity: Var<u64>,      // may be on
    pub vrun: Var<u64>,
    pub prepaid: Var<u64>, // by its cell, for the slice it has now
    pub used: Var<u64>,
    pub started: Var<u64>,
    // processor state
    stack: usize, // its lowest address
    pub ksp: Var<usize>,
    pub fpu: Frame,
    pub fpu_cpu: Var<usize>, // where its registers were loaded last
    pub tls: arch::Tls,
    // what it shares with others
    pub space: Mutex<Option<Arc<Space>>>,
    pub root: Var<usize>,
    pub files: Mutex<Option<Arc<Mutex<FdTable>>>>,
    /// Files nobody received, on the way out: see `net::flight`.
    pub leaving: Mutex<Option<Vec<Arc<crate::fs::File>>>>,
    pub place: Mutex<Arc<Mutex<Place>>>,
    pub hand: Mutex<Arc<Mutex<Handlers>>>,
    pub cred: Mutex<Arc<Cred>>,
    // signals
    pub sig: Mutex<signal::Own>,
    pub attention: Var<bool>,
    pub dying: Var<bool>,
    ending: Var<bool>, // already on its way out, see `end_thread`
    pub code: Var<i32>,
    // small things programs set
    pub clear_tid: Var<usize>,
    pub robust: Var<usize>,
    pub rseq: Var<usize>,
    pub rseq_cpu: Var<usize>, // the processor the program was told
    pub release: Mutex<Option<Arc<Release>>>,
    pub deadline: Var<Option<u64>>,
    pub restart: Var<Option<Errno>>,
    pub restarted: Var<bool>,
    pub last_call: Var<usize>,
    pub last_args: Var<[usize; 6]>,
    pub absent: Var<Option<(usize, u8)>>, // the address a copy could not wait for
    pub death_signal: Var<i32>,
    pub no_new_privs: Var<bool>,
    pub slack: Var<u64>, // it does not mind sleeping so many nanoseconds longer
    job: Mutex<Option<Job>>, // of a thread that never becomes a program
    pub task: Mutex<Option<cell::Task>>,
    /// The cell that pays for the memory this thread takes, 0 for none.
    pub pays: Var<u16>,
}
type Job = Box<dyn FnOnce() + Send>;
#[derive(Clone, Copy)]
pub struct Short([u8; 16]);
impl Short {
    pub fn new(s: &[u8]) -> Short {
        let mut b = [0; 16];
        let n = s.len().min(15);
        b[..n].copy_from_slice(&s[..n]);
        Short(b)
    }
    pub fn raw(&self) -> [u8; 16] {
        self.0
    }
    fn len(&self) -> usize {
        self.0.iter().position(|&b| b == 0).unwrap_or(16)
    }
}
impl core::ops::Deref for Short {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0[..self.len()]
    }
}

pub const RLIMIT_FSIZE: usize = 1;
pub const RLIMIT_STACK: usize = 3;
pub const RLIMIT_NOFILE: usize = 7;

pub struct Process {
    pub pid: i32,
    pub parent: Mutex<Weak<Process>>,
    pub children: Mutex<Vec<Arc<Process>>>,
    pub threads: Mutex<Vec<Arc<Thread>>>,
    pub pgid: Var<i32>,
    pub sid: Var<i32>,
    pub tty: Mutex<Option<Arc<Tty>>>,
    pub pending: Mutex<Pending>,
    pub group_code: Var<Option<i32>>,
    pub status: Var<Option<i32>>, // set once it has ended
    /// Has locked parts of files.
    pub locks: Var<bool>,
    forking: Var<u32>, // calls under way that make a child
    missed: Mutex<Vec<Info>>, // and what a whole group was sent meanwhile
    pub stopped: Var<Option<i32>>,
    pub stopping: Var<bool>, // and not all threads stand still yet
    pub report: Var<Option<i32>>, // stop or continue, not yet reported
    pub child_event: WaitQueue,
    pub ended: WaitQueue,
    pub sig_event: WaitQueue,
    pub thread_event: WaitQueue,
    pub limits: Mutex<[(u64, u64); 16]>,
    pub exe: Mutex<Option<Spot>>,
    pub start: u64,
    pub exit_signal: Var<i32>,
    pub used_dead: Var<u64>, // processor time of ended threads
    pub used_children: Var<u64>,
    pub peak: Var<usize>,
    pub reaper: Var<bool>,
    pub dumpable: Var<i32>,
    pub oom_adj: Var<i32>,
    /// Below this only somebody with the right RESOURCE sets it.
    pub oom_least: Var<i32>,
    pub timers: Mutex<signal::Timers>,
    pub did_exec: Var<bool>,
    pub nice: Var<i32>,
    pub policy: Var<(i32, i32)>, // as asked for; all threads are treated alike
    /// setitimer for processor time: what is left and the interval.
    pub cpu_clocks: [Var<(u64, u64)>; 2],
    cell: Global<Option<Arc<Cell>>>, // set once
}
impl Process {
    #[inline]
    pub fn cell(&self) -> Option<&Arc<Cell>> {
        self.cell.get().as_ref()
    }
    pub fn cell_id(&self) -> u16 {
        self.cell().map_or(0, |c| c.id)
    }
    pub fn set_cell(&self, c: Arc<Cell>) {
        let was = self.cell.get().replace(c);
        assert!(was.is_none(), "out of one cell into another");
    }
    /// How much would its end give back? In pages, and as far as it says itself
    /// that it does or does not matter (oom_score_adj).
    pub fn weight(&self) -> usize {
        let rss = self.space().map_or(0, |s| s.inner.lock().rss);
        rss * (1000 + self.oom_adj.get()).max(0) as usize / 1000
    }
    pub fn cpu_ns(&self) -> u64 {
        self.used_dead.get() + self.threads.lock().iter().map(|t| t.cpu_ns()).sum::<u64>()
    }
    /// The parent, as the caller sees it. One it does not see, or that is gone
    /// for good, counts as the first process.
    pub fn parent_pid(&self) -> i32 {
        match self.parent.lock().upgrade() {
            Some(p) if cell::sees(&p) => p.pid,
            // Among people, where the first is number 1, it is nobody, as in a container.
            Some(_) if self.cell().is_some_and(|c| c.people.is_some()) => 0,
            None if self.cell().is_none() => 0,
            _ => 1,
        }
    }
    pub fn leader(&self) -> Option<Arc<Thread>> {
        let t = self.threads.lock();
        t.iter().find(|t| t.tid.get() == self.pid).or(t.first()).cloned()
    }
    pub fn space(&self) -> Option<Arc<Space>> {
        self.leader().and_then(|t| t.space())
    }
}
impl Thread {
    pub fn cpu_ns(&self) -> u64 {
        let live = if self.cpu.get().is_some() { time::now().saturating_sub(self.started.get()) } else { 0 };
        self.used.get() + live
    }
    pub fn is_idle(&self) -> bool {
        self.proc.pid == 0
    }
    pub fn allowed(&self, cpu: usize) -> bool {
        self.affinity.get() >> cpu & 1 != 0
    }
    pub fn space(&self) -> Option<Arc<Space>> {
        self.space.lock().clone()
    }
    pub fn files(&self) -> Arc<Mutex<FdTable>> {
        self.files.lock().clone().expect("files")
    }
    pub fn place(&self) -> Place {
        let p = self.place.lock().clone();
        let g = p.lock();
        g.clone()
    }
    /// Must a sleeping system call end now?
    pub fn interrupted(&self) -> bool {
        self.dying.get() || self.proc.stopped.get().is_some() || (self.attention.get() && signal::waiting(self))
    }
    pub fn stack_top(&self) -> usize {
        self.stack + STACK_SIZE
    }
    pub fn check_stack(&self) {
        let p = self.stack as *const u64;
        assert!(unsafe { *p } == CANARY, "kernel stack overflow in thread {}", self.tid.get());
    }
}
const CANARY: u64 = 0x5afe_57ac_5afe_57ac;
impl Drop for Thread {
    fn drop(&mut self) {
        self.check_stack();
        heap::free_block(self.stack, STACK_ORDER);
    }
}

static THREADS: Mutex<BTreeMap<i32, Arc<Thread>>> = Mutex::new(BTreeMap::new());
static PROCESSES: Mutex<BTreeMap<i32, Arc<Process>>> = Mutex::new(BTreeMap::new());
static NEXT: Global<i32> = Global::new(1);
pub static FORKS: Var<u64> = Var::new(0);
pub const PID_MAX: i32 = 4_194_304;

/// Those the caller sees. For the kernel's own needs there are the three below.
pub fn thread(tid: i32) -> Option<Arc<Thread>> {
    any_thread(cell::meant(tid)).filter(|t| cell::sees(&t.proc))
}
/// The first program ends everything in order: on SIGTERM for good, on SIGINT to start anew.
pub fn ask_first(signo: i32) {
    if let Some(p) = process(1) {
        signal::to_process(&p, signal::Info::kernel(signo));
    }
}
pub fn process(pid: i32) -> Option<Arc<Process>> {
    any_process(cell::meant(pid)).filter(|p| cell::sees(p))
}
pub fn all() -> Vec<Arc<Process>> {
    PROCESSES.lock().values().filter(|p| cell::sees(p)).cloned().collect()
}
pub fn any_thread(tid: i32) -> Option<Arc<Thread>> {
    THREADS.lock().get(&tid).cloned()
}
pub fn any_process(pid: i32) -> Option<Arc<Process>> {
    PROCESSES.lock().get(&pid).cloned()
}
pub fn every() -> Vec<Arc<Process>> {
    PROCESSES.lock().values().cloned().collect()
}
pub fn thread_count() -> usize {
    cell::mine().map_or_else(|| THREADS.lock().len(), |c| c.tasks.get())
}
pub fn cred() -> Arc<Cred> {
    sched::try_current().map_or_else(root_cred, |t| t.cred.lock().clone())
}
fn root_cred() -> Arc<Cred> {
    Arc::new(Cred { uid: 0, euid: 0, suid: 0, fsuid: 0, gid: 0, egid: 0, sgid: 0, fsgid: 0, groups: Vec::new(), effective: ALL_CAPS, permitted: ALL_CAPS, inheritable: 0, ambient: 0, bounding: ALL_CAPS, bits: 0, people: None, friend: None })
}
pub fn limit(which: usize) -> u64 {
    sched::try_current().map_or(1024, |t| t.proc.limits.lock()[which].0)
}
fn new_pid() -> i32 {
    let n = NEXT.get();
    loop {
        let pid = *n;
        *n = if pid >= PID_MAX { 300 } else { pid + 1 };
        let used = THREADS.lock().contains_key(&pid)
            || PROCESSES.lock().values().any(|p| p.pid == pid || p.pgid.get() == pid || p.sid.get() == pid);
        if !used {
            return pid;
        }
    }
}
fn new_stack() -> Res<usize> {
    let s = heap::block(STACK_ORDER).ok_or(ENOMEM)?;
    unsafe { *(s as *mut u64) = CANARY };
    Ok(s)
}
fn new_process(pid: i32, limits: [(u64, u64); 16]) -> Process {
    Process {
        pid,
        parent: Mutex::new(Weak::new()),
        children: Mutex::new(Vec::new()),
        threads: Mutex::new(Vec::new()),
        pgid: Var::new(pid),
        sid: Var::new(pid),
        tty: Mutex::new(None),
        pending: Mutex::new(Pending::new()),
        group_code: Var::new(None),
        status: Var::new(None),
        locks: Var::new(false),
        forking: Var::new(0),
        missed: Mutex::new(Vec::new()),
        stopped: Var::new(None),
        stopping: Var::new(false),
        report: Var::new(None),
        child_event: WaitQueue::new(),
        ended: WaitQueue::new(),
        sig_event: WaitQueue::new(),
        thread_event: WaitQueue::new(),
        limits: Mutex::new(limits),
        exe: Mutex::new(None),
        start: time::now(),
        exit_signal: Var::new(signal::SIGCHLD),
        used_dead: Var::new(0),
        used_children: Var::new(0),
        peak: Var::new(0),
        reaper: Var::new(false),
        dumpable: Var::new(1),
        oom_adj: Var::new(0),
        oom_least: Var::new(0),
        timers: Mutex::new(signal::Timers::new()),
        did_exec: Var::new(false),
        nice: Var::new(0),
        policy: Var::new((0, 0)),
        cpu_clocks: [Var::new((0, 0)), Var::new((0, 0))],
        cell: Global::new(None),
    }
}
fn new_thread(tid: i32, proc: Arc<Process>, like: Option<&Thread>) -> Res<Thread> {
    let place = match like {
        Some(t) => t.place.lock().clone(),
        None => Arc::new(Mutex::new(crate::fs::root_place())),
    };
    let pays = proc.cell_id();
    let fpu = Frame::zeroed().ok_or(ENOMEM)?;
    arch::fpu_init(fpu.ptr());
    Ok(Thread {
        tid: Var::new(tid),
        proc,
        name: Var::new(like.map_or(Short::new(b"init"), |t| t.name.get())),
        state: Var::new(State::Running),
        queued: Var::new(false),
        cpu: Var::new(None),
        last: Var::new(like.map_or(0, |t| t.last.get())),
        affinity: Var::new(like.map_or(u64::MAX, |t| t.affinity.get())),
        vrun: Var::new(0),
        prepaid: Var::new(0),
        used: Var::new(0),
        started: Var::new(time::now()),
        stack: new_stack()?,
        ksp: Var::new(0),
        fpu,
        fpu_cpu: Var::new(usize::MAX),
        tls: like.map_or_else(arch::Tls::new, |t| t.tls.copy()),
        space: Mutex::new(None),
        root: Var::new(arch::kernel_root()),
        files: Mutex::new(None),
        leaving: Mutex::new(None),
        place: Mutex::new(place),
        hand: Mutex::new(match like {
            Some(t) => t.hand.lock().clone(),
            None => Arc::new(Mutex::new(Handlers::new())),
        }),
        cred: Mutex::new(match like {
            Some(t) => t.cred.lock().clone(),
            None => root_cred(),
        }),
        sig: Mutex::new(signal::Own::new(like.map_or(0, |t| t.sig.lock().mask))),
        attention: Var::new(false),
        dying: Var::new(false),
        ending: Var::new(false),
        code: Var::new(0),
        clear_tid: Var::new(0),
        robust: Var::new(0),
        rseq: Var::new(0),
        rseq_cpu: Var::new(usize::MAX),
        release: Mutex::new(None),
        deadline: Var::new(None),
        restart: Var::new(None),
        restarted: Var::new(false),
        last_call: Var::new(0),
        last_args: Var::new([0; 6]),
        absent: Var::new(None),
        death_signal: Var::new(0),
        no_new_privs: Var::new(like.is_some_and(|t| t.no_new_privs.get())),
        slack: Var::new(like.map_or(sched::SLACK, |t| t.slack.get())),
        job: Mutex::new(None),
        task: Mutex::new(None),
        pays: Var::new(pays),
    })
}

/// The process of the idle threads has number 0 and is in no list.
pub fn idle_process() -> Arc<Process> {
    Arc::new(new_process(0, [(u64::MAX, u64::MAX); 16]))
}
pub fn idle_thread(p: &Arc<Process>, cpu: usize) -> Arc<Thread> {
    let t = new_thread(0, p.clone(), None).expect("memory");
    t.name.set(Short::new(b"idle"));
    t.affinity.set(1 << cpu);
    t.cpu.set(Some(cpu));
    t.last.set(cpu);
    Arc::new(t)
}
/// There is no memory for a page the current program needs. It ends on its way
/// out of the kernel.
pub fn out_of_memory() {
    let p = &sched::current().proc;
    if p.group_code.get().is_none() {
        if p.cell().is_none() {
            println!("out of memory: ending process {}", p.pid);
        }
        exit_group(p, signal::SIGKILL);
    }
}
/// Starts a thread of the kernel's own.
pub fn kernel_thread(name: &str, job: impl FnOnce() + Send + 'static) {
    static KERNEL: Global<Option<Arc<Process>>> = Global::new(None);
    let p = KERNEL.get().get_or_insert_with(|| Arc::new(new_process(-1, [(u64::MAX, u64::MAX); 16]))).clone();
    let t = new_thread(0, p, None).expect("memory");
    t.name.set(Short::new(name.as_bytes()));
    *t.job.lock() = Some(Box::new(job));
    let t = Arc::new(t);
    t.ksp.set(arch::new_stack_frame(&t, &unsafe { core::mem::zeroed() }, None, None));
    sched::start(&t);
}
/// The first thing a new thread without a program does: its job, if it has one.
pub fn kernel_job() {
    let job = sched::current().job.lock().take();
    if let Some(j) = job {
        j();
        sched::end();
    }
}
/// Process number 1. It loads its program itself, as its first action.
pub fn first() -> Arc<Thread> {
    let inf = u64::MAX;
    let mut l = [(inf, inf); 16];
    l[RLIMIT_STACK] = (8 << 20, inf);
    l[4] = (0, inf); // core files
    l[6] = (32768, 32768); // processes
    l[RLIMIT_NOFILE] = (1024, 1 << 20);
    l[8] = (8 << 20, 8 << 20);
    l[11] = (32768, 32768);
    l[12] = (819200, 819200);
    l[13] = (0, 0);
    l[14] = (0, 0);
    let pid = new_pid();
    let p = Arc::new(new_process(pid, l));
    let t = Arc::new(new_thread(pid, p.clone(), None).expect("memory"));
    *t.files.lock() = Some(Arc::new(Mutex::new(FdTable::new())));
    p.threads.lock().push(t.clone());
    THREADS.lock().insert(pid, t.clone());
    PROCESSES.lock().insert(pid, p);
    t.ksp.set(arch::new_stack_frame(&t, &unsafe { core::mem::zeroed() }, None, None));
    t
}

#[derive(Default)]
pub struct Clone {
    pub flags: u64,
    pub stack: usize,
    pub parent_tid: usize,
    pub child_tid: usize,
    pub tls: usize,
    pub signal: i32,
    pub pidfd: usize,
}
pub const CLONE_VM: u64 = 0x100;
pub const CLONE_FS: u64 = 0x200;
pub const CLONE_FILES: u64 = 0x400;
pub const CLONE_SIGHAND: u64 = 0x800;
pub const CLONE_PIDFD: u64 = 0x1000;
pub const CLONE_VFORK: u64 = 0x4000;
pub const CLONE_PARENT: u64 = 0x8000;
pub const CLONE_THREAD: u64 = 0x10000;
const CLONE_SETTLS: u64 = 0x80000;
const CLONE_PARENT_SETTID: u64 = 0x100000;
const CLONE_CHILD_CLEARTID: u64 = 0x200000;
const CLONE_CHILD_SETTID: u64 = 0x1000000;
const CLONE_NEW: u64 = 0x7e020080; // name spaces: there are cells instead
const CLONE_CLEAR_SIGHAND: u64 = 0x1_0000_0000;

/// Making a child may take a while, with sleep in between. A signal to its group
/// must not miss it just because it is on no list yet.
struct Forking<'a>(&'a Process, usize);
impl Forking<'_> {
    fn new(p: &Process) -> Forking<'_> {
        p.forking.set(p.forking.get() + 1);
        Forking(p, p.missed.lock().len())
    }
    fn missed(&self) -> Vec<Info> {
        self.0.missed.lock()[self.1..].to_vec()
    }
}
impl Drop for Forking<'_> {
    fn drop(&mut self) {
        self.0.forking.set(self.0.forking.get() - 1);
        if self.0.forking.get() == 0 {
            self.0.missed.lock().clear();
        }
    }
}
/// A signal for `p` as one of many.
pub fn signal_member(p: &Arc<Process>, i: Info) {
    if p.forking.get() > 0 {
        p.missed.lock().push(i);
    }
    signal::to_process(p, i);
}

pub fn clone(f: &TrapFrame, a: Clone) -> Res {
    let me = sched::current();
    let fl = a.flags;
    if fl & CLONE_NEW != 0 {
        return Err(EPERM);
    }
    if fl & CLONE_SIGHAND != 0 && fl & CLONE_VM == 0 || fl & CLONE_THREAD != 0 && fl & CLONE_SIGHAND == 0 {
        return Err(EINVAL);
    }
    // The processor would refuse such an address at the first switch to it.
    if cfg!(target_arch = "x86_64") && fl & CLONE_SETTLS != 0 && a.tls >= arch::USER_TOP {
        return Err(EPERM);
    }
    let is_thread = fl & CLONE_THREAD != 0;
    // The last ones are for those outside of cells.
    let cell = me.proc.cell();
    if thread_count() > if cell.is_some() { 24000 } else { 30000 } {
        return Err(EAGAIN);
    }
    // The first process of a cell has a parent outside, which wants no others.
    if fl & CLONE_PARENT != 0 && me.proc.parent.lock().upgrade().is_some_and(|q| q.cell_id() != me.proc.cell_id()) {
        return Err(EINVAL);
    }
    let task = cell.map(|c| c.task()).transpose()?;
    // What was sent before comes first: a program that is to end has no more
    // children, and none that the signal to its group has missed.
    if me.interrupted() {
        return Err(ERESTARTSURE);
    }
    let forking = (!is_thread).then(|| Forking::new(&me.proc));
    let tid = new_pid();
    let proc = if is_thread {
        me.proc.clone()
    } else {
        let limits = *me.proc.limits.lock();
        let p = new_process(tid, limits);
        p.pgid.set(me.proc.pgid.get());
        p.sid.set(me.proc.sid.get());
        *p.tty.lock() = me.proc.tty.lock().clone();
        *p.exe.lock() = me.proc.exe.lock().clone();
        p.nice.set(me.proc.nice.get());
        p.policy.set(me.proc.policy.get());
        // A sibling reports to a parent that did not choose its signal.
        p.exit_signal.set(if a.flags & CLONE_PARENT != 0 { me.proc.exit_signal.get() } else { a.signal });
        p.oom_adj.set(me.proc.oom_adj.get());
        p.oom_least.set(me.proc.oom_least.get());
        p.dumpable.set(me.proc.dumpable.get());
        if let Some(c) = cell {
            p.set_cell(c.clone());
        }
        Arc::new(p)
    };
    let t = new_thread(tid, proc.clone(), Some(me))?;
    *t.task.lock() = task;
    let space = me.space().ok_or(EINVAL)?;
    let space = if fl & CLONE_VM != 0 { space } else { space.fork()? };
    t.root.set(space.root);
    *t.space.lock() = Some(space);
    let files = me.files();
    *t.files.lock() = Some(if fl & CLONE_FILES != 0 {
        files
    } else {
        let c = files.lock().clone();
        Arc::new(Mutex::new(c))
    });
    if fl & CLONE_FS == 0 {
        let p = me.place();
        *t.place.lock() = Arc::new(Mutex::new(p));
    }
    if fl & CLONE_SIGHAND == 0 {
        let mut h = me.hand.lock().lock().clone();
        if fl & CLONE_CLEAR_SIGHAND != 0 {
            h.reset(false);
        }
        *t.hand.lock() = Arc::new(Mutex::new(h));
    }
    if fl & CLONE_VM == 0 || fl & CLONE_VFORK != 0 {
        t.sig.lock().alt = me.sig.lock().alt;
    }
    if !is_thread && fl & CLONE_VM == 0 {
        t.rseq.set(me.rseq.get());
    }
    arch::fpu_copy(t.fpu.ptr());
    let tls = (fl & CLONE_SETTLS != 0).then_some(a.tls);
    let sp = (a.stack != 0).then_some(a.stack);
    t.ksp.set(arch::new_stack_frame(&t, f, sp, tls));
    if fl & CLONE_CHILD_CLEARTID != 0 {
        t.clear_tid.set(a.child_tid);
    }
    if fl & CLONE_PARENT_SETTID != 0 {
        let _ = user::put(a.parent_tid, tid);
    }
    if fl & CLONE_CHILD_SETTID != 0 {
        // The child's memory: write through its own address space.
        write_child(&t, a.child_tid, tid);
    }
    let t = Arc::new(t);
    let release = (fl & CLONE_VFORK != 0).then(|| Arc::new(Release { done: Var::new(false), queue: WaitQueue::new() }));
    *t.release.lock() = release.clone();
    if fl & CLONE_PIDFD != 0 {
        let f = crate::fs::events::pidfd(proc.clone(), 0);
        let fd = me.files().lock().add(f, 0, true)?;
        user::put(a.pidfd, fd)?;
    }
    // From here to the start nothing sleeps. If the process came to its end in
    // the meantime, or this thread to that of all but one, the new one was on no
    // list; it goes the same way.
    if is_thread && me.dying.get() {
        t.dying.set(true);
    }
    proc.threads.lock().push(t.clone());
    THREADS.lock().insert(tid, t.clone());
    if let Some(forking) = forking {
        let parent = if fl & CLONE_PARENT != 0 { me.proc.parent.lock().upgrade().unwrap_or(me.proc.clone()) } else { me.proc.clone() };
        *proc.parent.lock() = Arc::downgrade(&parent);
        parent.children.lock().push(proc.clone());
        PROCESSES.lock().insert(tid, proc.clone());
        FORKS.set(FORKS.get() + 1);
        for i in forking.missed() {
            signal::to_process(&proc, i);
        }
        if let Some(c) = cell {
            c.joined();
            if c.ending.get() {
                exit_group(&proc, signal::SIGKILL);
            }
        }
    }
    sched::start(&t);
    drop(t);
    if let Some(r) = release {
        // Only a deadly signal may end this wait: the child uses our memory.
        while !r.done.get() && !me.dying.get() {
            wait_uninterrupted(&r.queue, || r.done.get());
        }
    }
    Ok(tid as usize)
}
/// Waits without looking at ordinary signals.
pub fn wait_uninterrupted(q: &WaitQueue, ready: impl Fn() -> bool) {
    let me = sched::current();
    let w = Arc::new(wait::Waiter::Thread(sched::current_arc()));
    q.add(&w);
    loop {
        me.state.set(State::Sleeping);
        if ready() || me.dying.get() {
            break;
        }
        sched::block(None);
    }
    me.state.set(State::Running);
    q.remove(&w);
}
fn write_child(t: &Thread, addr: usize, v: i32) {
    let Some(s) = t.space() else { return };
    if addr % 4 != 0 || addr >= arch::USER_TOP {
        return;
    }
    loop {
        let i = s.inner.lock();
        if let Some(e) = i.pt.find(addr).filter(|e| arch::pte::present(**e) && arch::pte::writable(**e)) {
            let pa = arch::pte::addr(*e) + addr % 4096;
            unsafe { *(arch::phys_to_virt(pa) as *mut i32) = v };
            return;
        }
        drop(i);
        if s.fault(addr, crate::mm::space::W).is_err() {
            return;
        }
    }
}

/// Before the way back to the program: signals, end, other threads' turn.
pub fn before_user(f: &mut TrapFrame) {
    let t = sched::current();
    loop {
        if t.dying.get() {
            end_thread();
        }
        if crate::mm::frame::too_much() && cell::relief() {
            continue;
        }
        if t.proc.stopped.get().is_some() {
            t.state.set(State::Sleeping);
            if t.proc.stopped.get().is_some() && !t.dying.get() {
                sched::block(None);
            }
            t.state.set(State::Running);
            continue;
        }
        if t.proc.cpu_clocks.iter().any(|c| c.get().0 > 0) {
            sched::charge();
        }
        if t.attention.get() {
            if signal::deliver(f) {
                continue;
            }
            t.attention.set(false);
        }
        if sched::need_resched() {
            sched::yield_now(false);
            signal::rseq_moved(f);
            continue;
        }
        break;
    }
    if t.restart.get().is_some() {
        // No handler ran: the call simply starts again.
        t.restart.set(None);
        t.restarted.set(true);
        f.restart_call();
    }
    signal::restore_mask(t);
    signal::rseq_tell(t);
    debug_assert!(*crate::sync::HELD.get() == 0, "lock held on the way out");
    sched::arm();
}

/// Marks this process, or thread, as ending. The end itself happens on the
/// way back to the program, when nothing is held any more.
pub fn exit(code: i32) {
    let t = sched::current();
    t.code.set(code);
    t.dying.set(true);
}
pub fn exit_group(p: &Process, status: i32) {
    if p.group_code.get().is_none() {
        p.group_code.set(Some(status));
    }
    let all: Vec<Arc<Thread>> = p.threads.lock().clone();
    for t in all {
        t.dying.set(true);
        sched::poke(&t);
    }
}
/// Ends all other threads and waits until they are gone.
pub fn alone() -> Res<()> {
    let me = sched::current();
    let others: Vec<Arc<Thread>> = me.proc.threads.lock().iter().filter(|t| !core::ptr::eq(&***t, me)).cloned().collect();
    for t in others {
        t.dying.set(true);
        sched::poke(&t);
    }
    wait_uninterrupted(&me.proc.thread_event, || me.proc.threads.lock().len() == 1);
    if me.dying.get() {
        return Err(EINTR);
    }
    if me.tid.get() != me.proc.pid {
        let mut all = THREADS.lock();
        let a = all.remove(&me.tid.get());
        me.tid.set(me.proc.pid);
        if let Some(a) = a {
            all.insert(me.proc.pid, a);
        }
    }
    Ok(())
}
/// The parent of a vfork may go on: this thread no longer uses its memory.
pub fn release_parent(t: &Thread) {
    let r = t.release.lock().take();
    if let Some(r) = r {
        r.go();
    }
}

fn end_thread() -> ! {
    let t = sched::current();
    let p = t.proc.clone();
    // Some of what follows may wait for a disk. If several end at the same time, the
    // last one to begin with it is the last one of the process, and lets the others
    // finish.
    t.ending.set(true);
    let last = p.threads.lock().iter().all(|x| x.ending.get());
    if last {
        wait::surely(&p.thread_event, || p.threads.lock().len() == 1);
    }
    if let Some(c) = p.cell().filter(|c| last && c.begins_with(&p)) {
        c.end();
    }
    crate::futex::thread_ends(t);
    if last {
        if let Some(s) = t.space() {
            p.peak.set(p.peak.get().max(s.inner.lock().peak));
        }
    }
    let files = t.files.lock().take();
    drop(files);
    t.root.set(arch::kernel_root());
    arch::use_root(arch::kernel_root());
    let space = t.space.lock().take();
    drop(space);
    release_parent(t);
    p.used_dead.set(p.used_dead.get() + t.cpu_ns());
    t.used.set(0);
    t.started.set(time::now());
    let me = THREADS.lock().remove(&t.tid.get());
    drop(me);
    let me = {
        let mut l = p.threads.lock();
        let i = l.iter().position(|x| core::ptr::eq(&**x, t)).unwrap();
        l.remove(i)
    };
    drop(me);
    // Children learn of a parent thread's end if they asked for it.
    if last {
        end_process(&p, p.group_code.get().unwrap_or(t.code.get()));
    } else {
        stands(&p);
        p.thread_event.wake();
    }
    drop(p);
    sched::end()
}
fn end_process(p: &Arc<Process>, status: i32) {
    if p.pid == 1 {
        println!("init ended with status {:#x}", status);
        arch::power_off(if status == 0 { 0 } else { 102 });
    }
    crate::syscall::shm::tidy();
    signal::stop_timers(p);
    if p.locks.get() {
        crate::fs::locks::drop_process(p.pid);
    }
    // The leader of a session takes its terminal along.
    let tty = p.tty.lock().take();
    if let Some(tty) = tty {
        if p.sid.get() == p.pid {
            tty.session_ends(p.pid);
        }
    }
    // Groups that this process ties to the rest of its session: its own by its
    // parent, those of its children by itself.
    let mut tied = Vec::new();
    if p.parent.lock().upgrade().is_some_and(|q| ties(&q, p)) {
        tied.push(p.pgid.get());
    }
    cell::keeper_gone(p);
    let heir = heir(p);
    let children = core::mem::take(&mut *p.children.lock());
    for c in &children {
        if ties(p, c) && !tied.contains(&c.pgid.get()) {
            tied.push(c.pgid.get());
        }
    }
    for c in children {
        *c.parent.lock() = heir.as_ref().map_or(Weak::new(), Arc::downgrade);
        // The signal was agreed on with the old parent, not with this one.
        c.exit_signal.set(signal::SIGCHLD);
        if let Some(l) = c.leader() {
            if l.death_signal.get() != 0 {
                signal::to_process(&c, Info::kill(l.death_signal.get(), p.pid, 0));
            }
        }
        let ended = c.status.get().is_some();
        if let Some(heir) = &heir {
            heir.children.lock().push(c.clone());
        }
        if ended {
            tell_parent(&c);
        }
    }
    for g in tied {
        untied(g, p);
    }
    p.status.set(Some(status));
    p.ended.wake();
    if let Some(c) = p.cell() {
        c.left();
        if c.begins_with(p) {
            c.over();
        }
    }
    tell_parent(p);
}
/// Who takes care of the children of a process that ended. In a cell nobody has
/// to: its first program does not know that this would be its job.
fn heir(p: &Arc<Process>) -> Option<Arc<Process>> {
    let mut a = p.parent.lock().upgrade();
    while let Some(x) = a {
        if x.cell_id() != p.cell_id() {
            break;
        }
        if x.reaper.get() && x.status.get().is_none() {
            return Some(x);
        }
        a = x.parent.lock().upgrade();
    }
    if p.cell().is_some() { None } else { any_process(1) }
}
/// Can the parent bring back the group of its child when that is stopped?
fn ties(parent: &Process, child: &Process) -> bool {
    parent.pgid.get() != child.pgid.get() && parent.sid.get() == child.sid.get()
}
/// The living members of a group, and whether one of them has a parent outside
/// that can bring it back. `gone` counts as neither.
fn group(g: i32, gone: Option<&Arc<Process>>) -> (Vec<Arc<Process>>, bool) {
    let gone = |x: &Arc<Process>| x.status.get().is_some() || gone.is_some_and(|p| Arc::ptr_eq(x, p));
    let members: Vec<Arc<Process>> = every().into_iter().filter(|x| x.pgid.get() == g && !gone(x)).collect();
    let tied = members.iter().any(|m| m.parent.lock().upgrade().is_some_and(|q| ties(&q, m) && !gone(&q)));
    (members, tied)
}
pub fn on_its_own(p: &Process) -> bool {
    !group(p.pgid.get(), None).1
}
/// A group lost `p`. If nobody outside can bring it back any more, and some of
/// it is stopped, it gets HUP and CONT.
fn untied(g: i32, p: &Arc<Process>) {
    let (members, tied) = group(g, Some(p));
    if !tied && members.iter().any(|m| m.stopped.get().is_some()) {
        for m in members {
            signal::to_process(&m, Info::kernel(signal::SIGHUP));
            signal::to_process(&m, Info::kernel(signal::SIGCONT));
        }
    }
}
fn child_info(p: &Process, code: i32, status: i32) -> Info {
    let mut i = Info::kill(signal::SIGCHLD, p.pid, 0);
    i.code = code;
    i.cell = p.cell_id();
    i.value = status as u32 as u64;
    i.times = (p.cpu_ns() / 10_000_000, 0);
    i
}
fn split(status: i32) -> (i32, i32) {
    if status & 0x7f == 0 {
        (1, status >> 8 & 0xff) // CLD_EXITED
    } else {
        (if status & 0x80 != 0 { 3 } else { 2 }, status & 0x7f)
    }
}
fn tell_parent(p: &Arc<Process>) {
    let Some(q) = p.parent.lock().upgrade() else {
        let gone = PROCESSES.lock().remove(&p.pid);
        drop(gone);
        return;
    };
    let (code, st) = split(p.status.get().unwrap_or(0));
    let ignored = signal::ignores_children(&q);
    let sig = p.exit_signal.get();
    if sig != 0 {
        let mut i = child_info(p, code, st);
        i.signo = sig;
        signal::to_process(&q, i);
    }
    if ignored && sig == signal::SIGCHLD {
        bury(&q, p);
    }
    q.child_event.wake();
}
/// Tells the parent of a stop as soon as no thread runs any more. One that is on
/// its way to sleep, but still has its processor, asks here itself when it goes.
pub fn stands(p: &Arc<Process>) {
    let Some(signo) = p.stopped.get().filter(|_| p.stopping.get()) else { return };
    let gone = |t: &Thread| t.cpu.get().is_none() || core::ptr::eq(t, sched::current());
    if p.threads.lock().iter().all(|t| t.state.get() != sched::State::Running && gone(t)) {
        p.stopping.set(false);
        tell_stop(p, signo << 8 | 0x7f);
    }
}
/// Stop and continue are reported to the parent too.
pub fn tell_stop(p: &Arc<Process>, status: i32) {
    p.report.set(Some(status));
    let Some(q) = p.parent.lock().upgrade() else { return };
    let (code, st) = if status == 0xffff { (6, signal::SIGCONT) } else { (5, status >> 8) };
    if !signal::no_stop_news(&q) {
        signal::to_process(&q, child_info(p, code, st));
    }
    q.child_event.wake();
}
fn bury(parent: &Arc<Process>, p: &Arc<Process>) {
    parent.used_children.set(parent.used_children.get() + p.cpu_ns() + p.used_children.get());
    parent.children.lock().retain(|c| !Arc::ptr_eq(c, p));
    let gone = PROCESSES.lock().remove(&p.pid);
    drop(gone);
}

pub const WNOHANG: u32 = 1;
pub const WUNTRACED: u32 = 2;
pub const WEXITED: u32 = 4;
pub const WCONTINUED: u32 = 8;
pub const WNOWAIT: u32 = 0x0100_0000;
#[derive(Clone, Copy)]
pub enum Who {
    Any,
    Pid(i32),
    Group(i32),
}
/// What a wait call found: the process, its status, its times.
pub struct News {
    pub pid: i32,
    pub status: i32,
    pub cpu: u64,
    pub peak: usize,
}
pub fn wait_child(who: Who, options: u32) -> Res<Option<News>> {
    let me = &sched::current().proc;
    let look = || -> Option<Res<Option<News>>> {
        let kids: Vec<Arc<Process>> = me
            .children
            .lock()
            .iter()
            .filter(|c| match who {
                Who::Any => true,
                Who::Pid(p) => c.pid == p,
                Who::Group(g) => c.pgid.get() == g,
            })
            .cloned()
            .collect();
        if kids.is_empty() {
            return Some(Err(ECHILD));
        }
        for c in &kids {
            let news = |status| News { pid: c.pid, status, cpu: c.cpu_ns() + c.used_children.get(), peak: c.peak.get() };
            if let Some(s) = c.status.get() {
                if options & WEXITED != 0 {
                    let n = news(s);
                    if options & WNOWAIT == 0 {
                        bury(me, c);
                    }
                    return Some(Ok(Some(n)));
                }
                continue;
            }
            if let Some(s) = c.report.get() {
                let want = if s == 0xffff { WCONTINUED } else { WUNTRACED };
                if options & want != 0 {
                    if options & WNOWAIT == 0 {
                        c.report.set(None);
                    }
                    return Some(Ok(Some(news(s))));
                }
            }
        }
        if options & WNOHANG != 0 {
            return Some(Ok(None));
        }
        None
    };
    wait::on(&me.child_event, look)?
}
