//! Files on their way from one program to another, through a Unix socket.
//!
//! A socket on its way may itself carry files, and in the end itself. Then no
//! program can reach it any more, and yet it is in use. `sweep` finds such
//! sockets and empties them.
use super::unix::Unix;
use super::*;
use crate::sync::Var;
use crate::time::{self, Alarm, What};
use alloc::sync::Weak;

/// So many may a cell, or all outside of cells together, have on their way.
const MOST: usize = 16384;
/// And so many with one message, as with Linux.
pub const AT_ONCE: usize = 253;

#[derive(Default)]
struct Flying {
    /// How many of whom: by cell.
    count: BTreeMap<u16, usize>,
    /// The Unix sockets among them, by the number of the file.
    sockets: BTreeMap<u64, (Weak<File>, usize)>,
}
static FLYING: Mutex<Flying> = Mutex::new(Flying { count: BTreeMap::new(), sockets: BTreeMap::new() });

/// The files of one message.
#[derive(Default)]
pub struct Files {
    list: Vec<Arc<File>>,
    from: u16,
}
fn unix(f: &File) -> Option<&Unix> {
    f.ops.any().downcast_ref::<Unix>()
}
impl Files {
    pub fn new(list: Vec<Arc<File>>) -> Res<Files> {
        let from = cell::here();
        if !list.is_empty() {
            let mut a = FLYING.lock();
            let n = a.count.entry(from).or_default();
            if *n + list.len() > MOST {
                return Err(ETOOMANYREFS);
            }
            *n += list.len();
            for f in list.iter().filter(|f| unix(f).is_some()) {
                a.sockets.entry(f.id).or_insert_with(|| (Arc::downgrade(f), 0)).1 += 1;
            }
        }
        Ok(Files { list, from })
    }
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
    /// They have arrived.
    pub fn land(mut self) -> Vec<Arc<File>> {
        self.out()
    }
    fn out(&mut self) -> Vec<Arc<File>> {
        let l = core::mem::take(&mut self.list);
        if !l.is_empty() {
            let mut a = FLYING.lock();
            if let Some(n) = a.count.get_mut(&self.from) {
                *n -= l.len();
                if *n == 0 {
                    a.count.remove(&self.from);
                }
            }
            for f in l.iter().filter(|f| unix(f).is_some()) {
                if let Some(s) = a.sockets.get_mut(&f.id) {
                    s.1 -= 1;
                    if s.1 == 0 {
                        a.sockets.remove(&f.id);
                    }
                }
            }
        }
        l
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let l = self.out();
        if !l.is_empty() {
            let_go(l);
        }
    }
}
/// Nobody will receive these. The end of one may be the end of others: they go
/// one after the other, not in calls inside each other.
fn let_go(files: Vec<Arc<File>>) {
    let mine = &crate::sched::current().leaving;
    let first = {
        let mut l = mine.lock();
        let first = l.is_none();
        l.get_or_insert_default().extend(files);
        first
    };
    if !first {
        return;
    }
    let mut n = 0;
    loop {
        let Some(f) = mine.lock().as_mut().and_then(|l| l.pop()) else { break };
        closed(&f);
        drop(f);
        n += 1;
        if n % 64 == 0 {
            crate::smp::rest();
        }
    }
    *mine.lock() = None;
}

/// A look that is planned: soon, or just to be sure.
struct Sweep(bool);
static SOON: Var<bool> = Var::new(false);
static LATER: Var<bool> = Var::new(false);
/// Somebody closed `f`, which others still hold. If they are only messages, it
/// may be out of reach now.
pub fn closed(f: &Arc<File>) {
    if Arc::strong_count(f) > 1 && unix(f).is_some() {
        plan(true);
    }
}
fn plan(soon: bool) {
    let (planned, ns) = if soon { (&SOON, 100_000_000) } else { (&LATER, 2_000_000_000) };
    if !FLYING.lock().sockets.is_empty() && !planned.replace(true) {
        time::add(time::now() + ns, What::Ring(Arc::new(Sweep(soon))));
    }
}
impl Alarm for Sweep {
    fn ring(self: Arc<Self>) {
        if self.0 { &SOON } else { &LATER }.set(false);
        sweep();
        // A call that still used one may have been the last to do so.
        plan(false);
    }
}
/// Empties the sockets that only wait inside each other. Those are what remains
/// when everything is taken out that a program, a running call or a message to
/// a living socket still holds, and what that in turn carries.
fn sweep() {
    let all: Vec<Arc<File>> = FLYING.lock().sockets.values().filter_map(|s| s.0.upgrade()).collect();
    let place: BTreeMap<u64, usize> = all.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
    let mut inside = vec![0; all.len()];
    let carried = |i: usize, f: &mut dyn FnMut(usize)| {
        if let Some(u) = unix(&all[i]) {
            u.carries(&mut |x| x.list.iter().filter_map(|x| place.get(&x.id)).for_each(|n| f(*n)));
        }
    };
    for i in 0..all.len() {
        carried(i, &mut |n| inside[n] += 1);
    }
    // One reference is that of `all`.
    let mut reached: Vec<bool> = all.iter().zip(&inside).map(|(f, n)| Arc::strong_count(f) > 1 + n).collect();
    let mut next: Vec<usize> = (0..all.len()).filter(|i| reached[*i]).collect();
    while let Some(i) = next.pop() {
        carried(i, &mut |n| {
            if !core::mem::replace(&mut reached[n], true) {
                next.push(n);
            }
        });
    }
    let mut out = Vec::new();
    for (i, f) in all.iter().enumerate().filter(|(i, _)| !reached[*i]) {
        let _ = i;
        if let Some(u) = unix(f) {
            u.carries(&mut |x| out.push(core::mem::take(x)));
        }
    }
    drop(all);
    drop(out);
}
