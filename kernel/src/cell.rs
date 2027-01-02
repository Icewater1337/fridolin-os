//! Cells: walls around programs that nobody has to trust. docs/CELLS.md says
//! what they promise, and how a program gets into one.
//!
//! A cell has its own view of the files, sees only its own processes, and knows
//! one user, or has people of its own, as containers need it. Numbers are the same inside and outside: what is hidden is not
//! renamed, it is not there. Everything in the kernel that finds something by a
//! number or a name asks here first.
use crate::arch::TrapFrame;
use crate::errno::*;
use crate::fs::view::View;
use crate::fs::{self, Mount, Place, Stat, MOUNTS};
use crate::mm::{frame, heap, user};
use crate::net::wire::{self, Ip};
use crate::proc::{self, Cred, Process, Thread, PEOPLE};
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
    /// The user that made it.
    owner: u32,
    /// The first of its people; what follows is their numbers from 0 on.
    pub people: Option<u32>,
    /// Without people, the one user and group it knows: outside, inside.
    uid: (u32, u32),
    gid: (u32, u32),
    /// What it is called inside, if that is not the name of the machine.
    pub host: Option<String>,
    /// The networks it is in, and its address there.
    nets: Vec<(String, Ip)>,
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

/// Which process the caller means. Among people number 1 is their first, for
/// programs that are made for containers say so.
pub fn meant(pid: i32) -> i32 {
    mine().filter(|c| pid == 1 && c.people.is_some()).map_or(pid, |c| c.first)
}
/// The other way round: how the caller sees a number of a process, thread or group.
pub fn seen(pid: i32) -> i32 {
    mine().filter(|c| pid == c.first && c.people.is_some()).map_or(pid, |_| 1)
}

// ---- users ----
/// How the caller sees a user or group.
pub fn uid(u: u32) -> u32 {
    mine().map_or(u, |c| inside(c.people, c.uid, u))
}
pub fn gid(g: u32) -> u32 {
    mine().map_or(g, |c| inside(c.people, c.gid, g))
}
fn inside(people: Option<u32>, pair: (u32, u32), n: u32) -> u32 {
    match people {
        Some(first) => Some(n.wrapping_sub(first)).filter(|i| *i < PEOPLE).unwrap_or(NOBODY),
        None if n == pair.0 => pair.1,
        None => NOBODY,
    }
}
/// Which user the caller means. u32::MAX stands for "leave it" in many calls.
pub fn real_uid(u: u32) -> Res<u32> {
    mine().map_or(Ok(u), |c| outside(c.people, c.uid, u))
}
pub fn real_gid(g: u32) -> Res<u32> {
    mine().map_or(Ok(g), |c| outside(c.people, c.gid, g))
}
fn outside(people: Option<u32>, pair: (u32, u32), n: u32) -> Res<u32> {
    match people {
        _ if n == u32::MAX => Ok(n),
        Some(first) if n < PEOPLE => Ok(first + n),
        None if n == pair.1 => Ok(pair.0),
        _ => Err(EINVAL),
    }
}
pub fn stat(s: Stat) -> Stat {
    let Some(c) = mine() else { return s };
    if c.people.is_some() {
        // In there the friend has no number. Whoever looks finds its own.
        let who = proc::cred();
        if who.likes(s.uid) {
            return Stat { uid: uid(who.fsuid), gid: gid(who.fsgid), ..s };
        }
    }
    Stat { uid: uid(s.uid), gid: gid(s.gid), ..s }
}
/// /proc/PID/uid_map and gid_map: inside, outside, how many.
pub fn map(group: bool) -> String {
    let (o, i, n) = mine().map_or((0, 0, u32::MAX), |c| match c.people {
        Some(first) => (first, 0, PEOPLE),
        None if group => (c.gid.0, c.gid.1, 1),
        None => (c.uid.0, c.uid.1, 1),
    });
    format!("{:>10} {:>10} {:>10}\n", i, o, n)
}

// ---- addresses ----
/// So many cells have one.
static NETWORKED: Var<usize> = Var::new(0);
/// Who has this address, as far as the caller reaches it: the cell, and where the
/// caller seems to be from there. From a cell: those of the same user that share
/// a network with it. From outside: one's own.
pub fn at(ip: &Ip) -> Option<(u16, Ip)> {
    if NETWORKED.get() == 0 || !wire::is4(ip) {
        return None;
    }
    let Some(m) = mine() else { return of(proc::cred().euid, ip).map(|id| (id, door(ip))) };
    let l = CELLS.lock();
    m.nets.iter().find_map(|(net, me)| l.values().find(|c| c.owner == m.owner && c.nets.iter().any(|(n, a)| n == net && a == ip)).map(|c| (c.id, *me)))
}
/// The cell of this user that has this address.
pub fn of(owner: u32, ip: &Ip) -> Option<u16> {
    CELLS.lock().values().find(|c| c.owner == owner && c.nets.iter().any(|(_, a)| a == ip)).map(|c| c.id)
}
/// Is it an address of somebody here, or of a network the caller is in? If the caller
/// does not reach it, it is nobody's business outside of this machine.
pub fn taken(ip: &Ip) -> bool {
    NETWORKED.get() > 0 && wire::is4(ip) && (mine().is_some_and(|c| c.nets.iter().any(|(_, a)| door(a) == door(ip))) || CELLS.lock().values().any(|c| c.nets.iter().any(|(_, a)| a == ip)))
}
/// Whoever comes from outside of a network comes from its first address. Nobody
/// has that one. A network's addresses begin with the same two numbers.
pub fn door(ip: &Ip) -> Ip {
    wire::v4([ip[12], ip[13], 0, 1])
}
/// The caller's addresses, if it is in a cell that has some.
pub fn addresses() -> Option<Vec<Ip>> {
    mine().filter(|c| !c.nets.is_empty()).map(|c| c.nets.iter().map(|n| n.1).collect())
}
/// The first address of that cell.
pub fn address_of(id: u16) -> Option<Ip> {
    CELLS.lock().get(&id).and_then(|c| c.nets.first().map(|n| n.1))
}
/// Whose cell the caller is in.
pub fn owner() -> Option<u32> {
    mine().map(|c| c.owner)
}
/// Is the caller in a cell of this user that may call other machines, with an
/// address of its own?
pub fn calls_for(owner: u32) -> bool {
    mine().is_some_and(|c| c.net && c.owner == owner && !c.nets.is_empty())
}
/// May this cell's user have that address for it?
fn free(owner: u32, text: &[u8]) -> Res<Ip> {
    let mut a = [0u8; 4];
    let mut parts = core::str::from_utf8(text).map_err(|_| EINVAL)?.split('.');
    for x in &mut a {
        *x = parts.next().and_then(|p| p.parse().ok()).ok_or(EINVAL)?;
    }
    let private = a[0] == 10 || a[0] == 172 && a[1] & 0xf0 == 16 || a[0] == 192 && a[1] == 168;
    if parts.next().is_some() || !private || a[2..] == [0, 0] || a[2..] == [0, 1] || a[2..] == [255, 255] {
        return Err(EINVAL);
    }
    let ip = wire::v4(a);
    if wire::ours(&ip) || of(owner, &ip).is_some() {
        return Err(EADDRINUSE);
    }
    Ok(ip)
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
    fn root(&self) -> Res<fs::Spot> {
        self.view.lock().as_ref().map(|v| v.root()).ok_or(ESRCH)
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
        crate::syscall::shm::cell_over(self.id);
        let c = CELLS.lock().remove(&self.id);
        NETWORKED.set(NETWORKED.get() - !self.nets.is_empty() as usize);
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
    new: bool,
    task: Task,
    pub place: Place,
    who: Cred,
}
impl Entry {
    /// There is no way back any more: the caller is in the cell from now on.
    pub fn commit(self, t: &Thread) {
        let p = &t.proc;
        if self.new {
            CELLS.lock().insert(self.cell.id, self.cell.clone());
            NETWORKED.set(NETWORKED.get() + !self.cell.nets.is_empty() as usize);
        }
        *t.task.lock() = Some(self.task);
        self.cell.joined();
        t.pays.set(self.cell.id);
        // What it used so far was not the cell's.
        sched::enter_cell(&self.cell);
        let (people, ending) = (self.cell.people.is_some(), self.cell.ending.get());
        p.set_cell(self.cell);
        let old = core::mem::replace(&mut *t.place.lock(), Arc::new(Mutex::new(self.place)));
        drop(old);
        // Whatever rights the caller has stay outside, with its further groups.
        *t.cred.lock() = Arc::new(self.who);
        // Programs that run as their owner lead nowhere else among a cell's people.
        t.no_new_privs.set(!people || t.no_new_privs.get());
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
            tty.moves_to(p.cell_id(), people);
        }
        if ending {
            proc::exit_group(p, crate::signal::SIGKILL);
        }
    }
}
/// The number of a cell, taken for as long as anything of it is there.
struct Id(u16);
static TAKEN: Global<[bool; MOST]> = Global::new([false; MOST]);
impl Drop for Id {
    fn drop(&mut self) {
        heap::pass_on(self.0);
        TAKEN.get()[self.0 as usize] = false;
    }
}
pub fn exists(id: u16) -> bool {
    TAKEN.get()[id as usize]
}
fn new_id() -> Res<Id> {
    static LAST: Global<usize> = Global::new(0);
    // Things a cell made may outlive it, such as the name of a file, and still
    // count for its number. When only such numbers are left, that ends.
    for swept in [false, true] {
        for _ in 1..MOST {
            *LAST.get() = *LAST.get() % (MOST - 1) + 1;
            let id = *LAST.get() as u16;
            if !exists(id) && heap::pass_on(id) && frame::used(id) == 0 {
                TAKEN.get()[id as usize] = true;
                return Ok(Id(id));
            }
        }
        if !swept {
            frame::sweep(|id| !exists(id));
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
/// As whom a program starts in a cell with people.
#[derive(Default)]
struct Who {
    uid: u32,
    gid: u32,
    groups: Vec<u32>,
    rights: Option<u64>,
}
impl Who {
    /// False if that word is not about this.
    fn word(&mut self, what: &[u8], w: &mut Words) -> Res<bool> {
        let mut one = || w.id().and_then(|n| if n < PEOPLE { Ok(n) } else { Err(EINVAL) });
        match what {
            b"uid" => self.uid = one()?,
            b"gid" => self.gid = one()?,
            b"group" if self.groups.len() < 64 => self.groups.push(one()?),
            b"rights" => self.rights = Some(w.number()?),
            _ => return Ok(false),
        }
        Ok(true)
    }
    fn cred(self, first: u32) -> Cred {
        let mut c = Cred::one_of(first, first + self.uid, first + self.gid, self.groups.iter().map(|g| first + g).collect());
        c.friend = proc::cred().friend;
        let most = self.rights.unwrap_or(u64::MAX);
        (c.effective, c.permitted, c.bounding) = (c.effective & most, c.permitted & most, c.bounding & most);
        c
    }
}
/// Replaces the caller with a program in a new cell, or in one of the caller's
/// that is there already, if the first word is "join". The arguments: the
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
    if text.last().is_some_and(|b| *b != 0) {
        return Err(EINVAL);
    }
    let path = user::path(a[2])?;
    let (argv, envp) = (strings(a[3])?, strings(a[4])?);
    let new = !text.starts_with(b"join\0");
    let mut wrong = u32::MAX;
    let (cell, who, cwd) = match if new { build(Words(&text), &mut wrong) } else { join(Words(&text), &mut wrong) } {
        Ok(x) => x,
        Err(e) => {
            user::put(a[5], wrong)?;
            return Err(e);
        }
    };
    user::put(a[5], u32::MAX)?;
    let root = cell.root()?;
    let place = Place { root: root.clone(), cwd: cwd.unwrap_or(root), umask: sched::current().place().umask };
    let (d, path) = program(&place, path, &envp)?;
    // Who kept us alive until here may be gone already.
    if new && cell.ends_with_keeper && cell.keeper.upgrade().is_none_or(|k| k.status.get().is_some() || k.pid == 1) {
        return Err(ESRCH);
    }
    let task = cell.task()?;
    crate::exec::exec(f, d, path, argv, envp, Some(Entry { cell, new, task, place, who })).map(|_| ())
}
type Made = (Arc<Cell>, Cred, Option<fs::Spot>);
/// A new cell. `n`: the word that is being read.
fn build(mut w: Words, n: &mut u32) -> Res<Made> {
    let c = proc::cred();
    let taken = new_id()?;
    let id = taken.0;
    let mut view = View::new(id)?;
    let mut cwd = None;
    let mut who = Who::default();
    let mut most = frame::total_pages() / 2;
    let t = sched::current();
    let mut cell = Cell {
        id,
        _taken: taken,
        name: String::from("cell"),
        first: t.proc.pid,
        keeper: t.proc.parent.lock().clone(),
        ends_with_keeper: false,
        view: Mutex::new(None),
        owner: c.euid,
        people: None,
        uid: (c.euid, c.euid),
        gid: (c.egid, c.egid),
        host: None,
        nets: Vec::new(),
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
    let plain = |b: &[u8]| String::from_utf8_lossy(b).chars().filter(|c| !c.is_control()).take(64).collect::<String>();
    *n = 0;
    while !w.0.is_empty() {
        match w.text()? {
            b"users" if *n == 0 => {
                if !proc::may_lead(c.euid) {
                    return Err(EPERM);
                }
                cell.people = Some(c.euid * PEOPLE);
                view.people(c.euid * PEOPLE)?;
            }
            what if cell.people.is_some() && who.word(what, &mut w)? => {}
            b"name" => cell.name = plain(w.text()?),
            b"host" => cell.host = Some(plain(w.text()?)),
            b"uid" => cell.uid.1 = w.id()?,
            b"gid" => cell.gid.1 = w.id()?,
            what @ (b"bind" | b"ro-bind") => view.bind(w.text()?, w.text()?, what[0] == b'r')?,
            what @ (b"bind-try" | b"ro-bind-try") => match view.bind(w.text()?, w.text()?, what[0] == b'r') {
                Err(ENOENT) => {}
                r => r?,
            },
            b"tmpfs" => view.tmpfs(w.text()?)?,
            b"proc" => view.proc(w.text()?)?,
            b"dev" => view.dev(w.text()?)?,
            b"dir" => view.dir(w.text()?)?,
            b"symlink" => view.symlink(w.text()?, w.text()?)?,
            b"remount-ro" => view.remount_ro(w.text()?)?,
            b"chdir" => cwd = Some(fs::view::folder(&view.root(), w.text()?)?),
            b"chdir-try" => cwd = fs::view::folder(&view.root(), w.text()?).ok().or(cwd),
            b"with-parent" => cell.ends_with_keeper = true,
            b"no-net" => cell.net = false,
            b"network" if cell.nets.len() < 16 => {
                let (net, ip) = (plain(w.text()?), free(c.euid, w.text()?)?);
                if cell.nets.iter().any(|(n, a)| *n == net || *a == ip) {
                    return Err(EINVAL);
                }
                cell.nets.push((net, ip));
            }
            b"memory" => most = (w.number()? / 4096).clamp(LEAST_PAGES, frame::total_pages() as u64) as usize,
            b"tasks" => cell.most_tasks = w.number()?.clamp(1, 30000) as usize,
            _ => return Err(EINVAL),
        }
        *n += 1;
    }
    *n = u32::MAX;
    frame::set_limit(id, most);
    *cell.view.lock() = Some(view);
    // Whatever rights the caller has stay outside, with its further groups.
    let who = cell.people.map_or_else(|| Cred::plain(c.euid, c.egid), |first| who.cred(first));
    Ok((Arc::new(cell), who, cwd))
}
/// One that is there, with people, and the caller's.
fn join(mut w: Words, n: &mut u32) -> Res<Made> {
    w.text()?;
    *n = 0;
    let (id, owner) = (w.id()?, proc::cred().euid);
    let cell = CELLS.lock().values().find(|c| c.id as u32 == id && c.owner == owner && !c.ending.get()).cloned().ok_or(ESRCH)?;
    let first = cell.people.ok_or(ESRCH)?;
    let root = cell.root()?;
    let mut who = Who::default();
    let mut cwd = None;
    while !w.0.is_empty() {
        *n += 1;
        match w.text()? {
            b"chdir" => cwd = Some(fs::view::folder(&root, w.text()?)?),
            what if who.word(what, &mut w)? => {}
            _ => return Err(EINVAL),
        }
    }
    *n = u32::MAX;
    Ok((cell, who.cred(first), cwd))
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
        s += &format!("{:>4} {:>6} {:>10} {:>8} {:>7.1} MB {:>7.0} MB {:>7.1} MB {:>6.2}s  {}\n", c.id, c.first, c.alive.get(), c.tasks.get(), mb(frame::used(c.id)), mb(frame::limit(c.id)), c.stored.get() as f32 / (1 << 20) as f32, c.share.used() as f32 / 1e9, c.name);
    }
    s
}
