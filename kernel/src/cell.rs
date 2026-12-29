//! Cells: walls around programs that nobody has to trust. docs/CELLS.md says
//! what they promise, and how a program gets into one.
//!
//! A cell has its own view of the files, sees only its own processes, and knows
//! one user. Numbers are the same inside and outside: what is hidden is not
//! renamed, it is not there. Everything in the kernel that finds something by a
//! number or a name asks here first.
use crate::arch::TrapFrame;
use crate::errno::*;
use crate::fs::view::View;
use crate::fs::{self, Mount, Place, Stat, MOUNTS};
use crate::mm::{frame, heap, user};
use crate::proc::{self, Process, Thread};
use crate::sched;
use crate::sync::{Global, Mutex, Var};
use crate::time;
use crate::syscall::strings;
use crate::wait::{self, WaitQueue};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

/// The number of our own call, far from Linux's.
pub const CALL: usize = 20307;
/// There can be this many, minus the zero, which stands for "in no cell".
pub const MOST: usize = 1024;
/// With less memory not even a shell starts: 8 MB.
const LEAST_PAGES: u64 = 2048;
/// What users and groups that a cell does not know look like.
const NOBODY: u32 = 65534;

pub struct Cell {
    pub id: u16,
    _taken: Id,
    pub name: String,
    first: i32, // its first process: the cell ends with it
    keeper: Weak<Process>,
    ends_with_keeper: bool,
    view: Mutex<Option<View>>,
    /// The one user and group it knows: outside, inside.
    uid: (u32, u32),
    gid: (u32, u32),
    /// May it call other machines?
    pub net: bool,
    pub ending: Var<bool>,
    alive: Var<usize>, // processes
    fewer: WaitQueue,
    pub tasks: Var<usize>,
    most_tasks: usize,
    short: Short,
    /// By how much its disks became fuller through it, in bytes.
    pub stored: Var<i64>,
    pub share: sched::Share,
}
/// Want of memory: when somebody had to end last, when names were given up last,
/// and when somebody last looked at all processes. Thousands may wait here.
#[derive(Default)]
struct Short {
    ended: Var<u64>,
    pruned: Var<u64>,
    looked: Var<u64>,
}
/// True if `last` is that long ago, which it then no longer is.
fn once_in(last: &Var<u64>, ns: u64) -> bool {
    let now = time::now();
    let due = now >= last.get() + ns;
    if due {
        last.set(now);
    }
    due
}
static CELLS: Mutex<BTreeMap<u16, Arc<Cell>>> = Mutex::new(BTreeMap::new());

/// The cell of the program that runs here.
#[inline]
pub fn mine() -> Option<&'static Arc<Cell>> {
    sched::try_current().and_then(|t| t.proc.cell())
}
/// Its number. 0: none.
#[inline]
pub fn here() -> u16 {
    mine().map_or(0, |c| c.id)
}
/// The mounts the caller sees; the root comes first.
pub fn mounts() -> Vec<Arc<Mount>> {
    match mine() {
        Some(c) => c.view.lock().as_ref().map_or(Vec::new(), |v| v.mounts()),
        None => MOUNTS.lock().clone(),
    }
}
/// Does the caller see this process?
pub fn sees(p: &Process) -> bool {
    let h = here();
    h == 0 || p.cell_id() == h
}

// ---- users ----
/// How the caller sees a user or group.
pub fn uid(u: u32) -> u32 {
    mine().map_or(u, |c| inside(c.uid, u))
}
pub fn gid(g: u32) -> u32 {
    mine().map_or(g, |c| inside(c.gid, g))
}
fn inside(pair: (u32, u32), n: u32) -> u32 {
    if n == pair.0 { pair.1 } else { NOBODY }
}
/// Which user the caller means. u32::MAX stands for "leave it" in many calls.
pub fn real_uid(u: u32) -> Res<u32> {
    mine().map_or(Ok(u), |c| outside(c.uid, u))
}
pub fn real_gid(g: u32) -> Res<u32> {
    mine().map_or(Ok(g), |c| outside(c.gid, g))
}
fn outside(pair: (u32, u32), n: u32) -> Res<u32> {
    match n {
        u32::MAX => Ok(n),
        _ if n == pair.1 => Ok(pair.0),
        _ => Err(EINVAL),
    }
}
pub fn stat(s: Stat) -> Stat {
    Stat { uid: uid(s.uid), gid: gid(s.gid), ..s }
}
/// /proc/PID/uid_map and gid_map: inside, outside, how many.
pub fn map(group: bool) -> String {
    let (o, i, n) = mine().map_or((0, 0, u32::MAX), |c| if group { (c.gid.0, c.gid.1, 1) } else { (c.uid.0, c.uid.1, 1) });
    format!("{:>10} {:>10} {:>10}\n", i, o, n)
}

// ---- processes ----
/// Counts one thread of a cell for as long as it takes up memory.
pub struct Task(Arc<Cell>);
impl Drop for Task {
    fn drop(&mut self) {
        self.0.tasks.set(self.0.tasks.get() - 1);
    }
}
impl Cell {
    pub fn task(self: &Arc<Self>) -> Res<Task> {
        if self.tasks.get() >= self.most_tasks {
            return Err(EAGAIN);
        }
        self.tasks.set(self.tasks.get() + 1);
        Ok(Task(self.clone()))
    }
    /// A process of the cell started.
    pub fn joined(&self) {
        self.alive.set(self.alive.get() + 1);
    }
    pub fn left(&self) {
        self.alive.set(self.alive.get() - 1);
        self.fewer.wake();
    }
    /// Is this the process that keeps the cell?
    pub fn is_kept_by(&self, pid: i32) -> bool {
        self.keeper.upgrade().is_some_and(|k| k.pid == pid)
    }
    pub fn begins_with(&self, p: &Process) -> bool {
        self.first == p.pid
    }
    /// The first process ends, and everything else in the cell before it: whoever
    /// waits for it can rely on nothing being left.
    pub fn end(&self) {
        self.ending.set(true);
        for p in proc::every() {
            if p.cell_id() == self.id && !self.begins_with(&p) {
                proc::exit_group(&p, crate::signal::SIGKILL);
            }
        }
        wait::surely(&self.fewer, || self.alive.get() == 1);
    }
    /// Nothing runs in it any more. Its files in memory go first, which can take a
    /// while: when it is not listed any more, everything is back.
    pub fn over(&self) {
        let v = self.view.lock().take();
        drop(v);
        let c = CELLS.lock().remove(&self.id);
        drop(c);
    }
}
/// A process ended: the cells it kept, and that asked for it, end too.
pub fn keeper_gone(p: &Arc<Process>) {
    let kept: Vec<i32> = CELLS.lock().values().filter(|c| c.ends_with_keeper && core::ptr::eq(c.keeper.as_ptr(), Arc::as_ptr(p))).map(|c| c.first).collect();
    for first in kept.into_iter().filter_map(proc::any_process) {
        proc::exit_group(&first, crate::signal::SIGKILL);
    }
}

/// What a cell did made a disk fuller, or emptier.
pub fn bill(id: u16, bytes: i64) {
    if id != 0 {
        if let Some(c) = CELLS.lock().get(&id) {
            c.stored.set(c.stored.get().saturating_add(bytes));
        }
    }
}

// ---- when memory is short ----
/// Something must end before the caller can go on: its cell is at its limit, or
/// the machine is, and then it is somebody in a cell, never one outside. What
/// can be read again goes first, then the largest process. True once there is
/// enough; false if the caller is the one that ends, or nobody is left. Not with
/// a lock held.
pub fn relief() -> bool {
    let (t, id) = (sched::current(), here());
    let full = id != 0 && frame::full(id);
    if t.dying.get() {
        return false;
    }
    static SHORT: Short = Short { ended: Var::new(0), pruned: Var::new(0), looked: Var::new(0) };
    let s = mine().filter(|_| full).map_or(&SHORT, |c| &c.short);
    let less = if full { once_in(&s.pruned, 100_000_000) && fs::prune() > 0 } else { fs::make_room() };
    if less && frame::enough(id) {
        return true;
    }
    // Many threads may be here at the same time. One victim after the other: a
    // process that ends gives back what it has in a moment.
    while !frame::enough(id) {
        if once_in(&s.looked, 4_000_000) {
            let mut all = proc::every();
            all.retain(|p| p.status.get().is_none() && if full { p.cell_id() == id } else { p.cell_id() != 0 });
            if all.iter().all(|p| p.group_code.get().is_none()) || time::now() > s.ended.get() + 200_000_000 {
                let Some(p) = all.iter().filter(|p| p.group_code.get().is_none()).max_by_key(|p| p.weight()) else { return false };
                s.ended.set(time::now());
                tell(p);
                proc::exit_group(p, crate::signal::SIGKILL);
            }
        }
        if !t.dying.get() {
            t.state.set(sched::State::Sleeping);
            sched::block(Some(time::now() + 5_000_000));
            t.state.set(sched::State::Running);
        }
        if t.dying.get() {
            return false;
        }
    }
    true
}
/// Says which process had to end. Not every time: the console is slow, and a
/// cell could keep the kernel busy with it.
fn tell(p: &Process) {
    static LAST: Var<u64> = Var::new(0);
    let now = time::now();
    if now >= LAST.get() {
        LAST.set(now + 1_000_000_000);
        let c = p.cell();
        println!("out of memory: ending process {} of cell {} ({}), {} MB", p.pid, p.cell_id(), c.map_or("", |c| &c.name), p.weight() / 256);
    }
}

// ---- how a program gets into one ----
/// What `exec` needs to start a program in a cell.
pub struct Entry {
    cell: Arc<Cell>,
    pub place: Place,
}
impl Entry {
    /// There is no way back any more: the caller is in the cell from now on.
    pub fn commit(self, t: &Thread) {
        let p = &t.proc;
        CELLS.lock().insert(self.cell.id, self.cell.clone());
        *t.task.lock() = self.cell.task().ok();
        self.cell.joined();
        t.pays.set(self.cell.id);
        // What it used so far was not the cell's.
        sched::enter_cell(&self.cell);
        p.set_cell(self.cell);
        let old = core::mem::replace(&mut *t.place.lock(), Arc::new(Mutex::new(self.place)));
        drop(old);
        // Whatever rights the caller has stay outside, with its further groups.
        let c = proc::cred();
        *t.cred.lock() = Arc::new(proc::Cred::plain(c.euid, c.egid));
        t.no_new_privs.set(true);
        t.death_signal.set(0);
        p.oom_adj.set(0);
        p.oom_least.set(0);
        // Whoever leads a session already keeps it, with its terminal.
        if p.sid.get() != p.pid {
            p.sid.set(p.pid);
            p.pgid.set(p.pid);
            let tty = p.tty.lock().take();
            drop(tty);
        } else if let Some(tty) = &*p.tty.lock() {
            tty.moves_to(p.cell_id());
        }
    }
}
/// The number of a cell, taken for as long as anything of it is there.
struct Id(u16);
static TAKEN: Global<[bool; MOST]> = Global::new([false; MOST]);
impl Drop for Id {
    fn drop(&mut self) {
        heap::drain(self.0);
        TAKEN.get()[self.0 as usize] = false;
    }
}
fn new_id() -> Res<Id> {
    static LAST: Global<usize> = Global::new(0);
    // Things a cell made may outlive it, such as the name of a file, and still
    // count for its number. When only such numbers are left, that ends.
    for swept in [false, true] {
        for _ in 1..MOST {
            *LAST.get() = *LAST.get() % (MOST - 1) + 1;
            let id = *LAST.get() as u16;
            if !TAKEN.get()[id as usize] {
                heap::drain(id);
                if frame::used(id) == 0 {
                    TAKEN.get()[id as usize] = true;
                    return Ok(Id(id));
                }
            }
        }
        if !swept {
            frame::sweep(|id| !TAKEN.get()[id as usize]);
        }
    }
    Err(EAGAIN)
}
/// The words of a description, each ended by a zero.
struct Words<'a>(&'a [u8]);
impl<'a> Words<'a> {
    fn text(&mut self) -> Res<&'a [u8]> {
        let end = self.0.iter().position(|b| *b == 0).ok_or(EINVAL)?;
        let (word, rest) = (&self.0[..end], &self.0[end + 1..]);
        self.0 = rest;
        Ok(word)
    }
    fn number(&mut self) -> Res<u64> {
        core::str::from_utf8(self.text()?).ok().and_then(|s| s.parse().ok()).ok_or(EINVAL)
    }
    fn id(&mut self) -> Res<u32> {
        self.number().and_then(|n| u32::try_from(n).ok().filter(|n| *n != u32::MAX).ok_or(EINVAL))
    }
}
/// Replaces the caller with a program in a new cell. The arguments: the
/// description and its length, the program, its arguments, its environment, and
/// where to say which part of the description was the wrong one.
pub fn enter(f: &mut TrapFrame, a: [usize; 6]) -> Res<()> {
    if here() != 0 {
        return Err(EPERM);
    }
    if a[1] > 1 << 20 {
        return Err(E2BIG);
    }
    let mut text = vec![0u8; a[1]];
    user::read(a[0], &mut text)?;
    let path = user::path(a[2])?;
    let (argv, envp) = (strings(a[3])?, strings(a[4])?);
    let t = sched::current();
    let c = proc::cred();
    let taken = new_id()?;
    let id = taken.0;
    let mut view = View::new(id)?;
    let mut cwd = None;
    let mut most = frame::total_pages() / 2;
    let mut cell = Cell {
        id,
        _taken: taken,
        name: String::from("cell"),
        first: t.proc.pid,
        keeper: t.proc.parent.lock().clone(),
        ends_with_keeper: false,
        view: Mutex::new(None),
        uid: (c.euid, c.euid),
        gid: (c.egid, c.egid),
        net: true,
        ending: Var::new(false),
        alive: Var::new(0),
        fewer: WaitQueue::new(),
        tasks: Var::new(0),
        most_tasks: 4096,
        short: Short::default(),
        stored: Var::new(0),
        share: sched::Share::new(),
    };
    if text.last().is_some_and(|b| *b != 0) {
        return Err(EINVAL);
    }
    let mut w = Words(&text);
    let mut n = 0u32;
    while let Ok(what) = w.text() {
        let mut one = || -> Res<()> {
            match what {
                b"name" => cell.name = String::from_utf8_lossy(w.text()?).chars().filter(|c| !c.is_control()).take(64).collect(),
                b"uid" => cell.uid.1 = w.id()?,
                b"gid" => cell.gid.1 = w.id()?,
                b"bind" | b"ro-bind" => view.bind(w.text()?, w.text()?, what[0] == b'r')?,
                b"bind-try" | b"ro-bind-try" => match view.bind(w.text()?, w.text()?, what[0] == b'r') {
                    Err(ENOENT) => {}
                    r => r?,
                },
                b"tmpfs" => view.tmpfs(w.text()?)?,
                b"proc" => view.proc(w.text()?)?,
                b"dev" => view.dev(w.text()?)?,
                b"dir" => view.dir(w.text()?)?,
                b"symlink" => view.symlink(w.text()?, w.text()?)?,
                b"remount-ro" => view.remount_ro(w.text()?)?,
                b"chdir" => cwd = Some(view.folder(w.text()?)?),
                b"chdir-try" => cwd = view.folder(w.text()?).ok().or(cwd.take()),
                b"with-parent" => cell.ends_with_keeper = true,
                b"no-net" => cell.net = false,
                b"memory" => most = (w.number()? / 4096).clamp(LEAST_PAGES, frame::total_pages() as u64) as usize,
                b"tasks" => cell.most_tasks = w.number()?.clamp(1, 30000) as usize,
                _ => return Err(EINVAL),
            }
            Ok(())
        };
        if let Err(e) = one() {
            user::put(a[5], n)?;
            return Err(e);
        }
        n += 1;
    }
    user::put(a[5], u32::MAX)?;
    frame::set_limit(id, most);
    let root = view.root();
    let place = Place { root: root.clone(), cwd: cwd.unwrap_or(root), umask: t.place().umask };
    let (d, path) = program(&place, path, &envp)?;
    *cell.view.lock() = Some(view);
    // Who kept us alive until here may be gone already.
    if cell.ends_with_keeper && cell.keeper.upgrade().is_none_or(|k| k.status.get().is_some() || k.pid == 1) {
        return Err(ESRCH);
    }
    crate::exec::exec(f, d, path, argv, envp, Some(Entry { cell: Arc::new(cell), place })).map(|_| ())
}
/// Finds a program the way a shell does, but inside.
fn program(place: &Place, path: Vec<u8>, envp: &[Vec<u8>]) -> Res<(fs::Spot, Vec<u8>)> {
    if path.contains(&b'/') {
        return Ok((fs::follow(place, place.cwd.clone(), &path, true)?.get()?, path));
    }
    let dirs = envp.iter().find_map(|e| e.strip_prefix(b"PATH=")).unwrap_or(b"/usr/local/bin:/usr/bin:/bin");
    let mut last = ENOENT;
    for d in dirs.split(|b| *b == b':').filter(|d| !d.is_empty()) {
        let full = [d, b"/", &path].concat();
        match fs::follow(place, place.cwd.clone(), &full, true).and_then(|f| f.get()) {
            Ok(s) if s.inode.stat().mode & fs::S_IFMT == fs::S_IFREG => match proc::cred().check(&s.inode.stat(), 1) {
                Ok(()) => return Ok((s, full)),
                Err(e) => last = e,
            },
            _ => {}
        }
    }
    Err(last)
}
/// /proc/cells, for those outside.
pub fn list() -> String {
    let mut s = String::from("cell  first  processes  threads     memory      limit       disk    time  name\n");
    for c in CELLS.lock().values() {
        let mb = |pages: usize| pages as f32 / 256.0;
        s += &format!("{:>4} {:>6} {:>10} {:>8} {:>7.1} MB {:>7.0} MB {:>7.1} MB {:>6.1}s  {}\n", c.id, c.first, c.alive.get(), c.tasks.get(), mb(frame::used(c.id)), mb(frame::limit(c.id)), c.stored.get() as f32 / (1 << 20) as f32, c.share.used() as f32 / 1e9, c.name);
    }
    s
}
