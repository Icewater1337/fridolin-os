//! A sorted table on the disk: a B+ tree of blocks that are never overwritten.
//!
//! Every change makes new blocks from the changed place up to the root, once
//! for each state; the old ones stay until nobody can need them. Who points to
//! a block knows its checksum and the number of the state it was made in, so
//! a block that is damaged, old or in the wrong place is noticed. Each block is
//! there twice, far apart: the second one takes the place of a damaged one, and
//! puts it right.
use super::space::{For, Space};
use crate::arch::crc32c;
use crate::dev::disk::{Disk, Group, Op};
use crate::errno::*;
use crate::mm::frame::Frame;
use crate::mm::PAGE;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

pub type Key = (u64, u64);
/// The longest value.
pub const LONGEST: usize = 1100;
const HEAD: usize = 32;
const ROOM: usize = PAGE - HEAD;
const MAGIC: u32 = 0x444f_4e46; // "FNOD"
const ITEM: usize = 20; // of a leaf, without the value
const CHILD: usize = 40;
const CHILDREN: usize = ROOM / CHILD;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Ptr {
    pub block: u64,
    /// The same again, or 0: disks from before that, and full ones.
    pub second: u64,
    pub made: u64,
    pub crc: u32,
}
enum Body {
    Leaf(Vec<(Key, Vec<u8>)>),
    Inner(Vec<(Key, Ptr)>),
}
pub struct Node {
    made: u64,
    level: u8,
    body: Body,
    size: usize,
    recent: bool,
}
/// One table, and what has to be known about it to change it.
#[derive(Clone, Copy, Default)]
pub struct Tree {
    pub root: Ptr,
    pub id: u64,
    /// Blocks made up to this state belong to a snapshot as well.
    pub shared: u64,
    /// The list that remembers those of them this table no longer uses.
    pub dead: u64,
    /// Blocks made up to this state belong to the volume this one was copied
    /// from, which looks after them itself.
    pub floor: u64,
    pub used: u64,
}
/// A range of blocks that only snapshots still need.
pub struct Dead {
    pub list: u64,
    pub start: u64,
    pub len: u32,
    pub made: u64,
}
/// What all tables of one disk share.
pub struct Trees {
    pub disk: Arc<dyn Disk>,
    pub space: Space,
    pub now: u64,  // number of the state being made
    pub safe: u64, // and of the last one on the disk
    pub dead: Vec<Dead>,
    nodes: BTreeMap<u64, Node>,
    /// `walk` also looks at the second ones, and at what is in memory already.
    pub thorough: bool,
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
pub fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
#[allow(clippy::mut_from_ref)]
pub fn bytes(f: &Frame) -> &mut [u8] {
    unsafe { core::slice::from_raw_parts_mut(f.ptr(), PAGE) }
}
impl Ptr {
    /// Both places have 48 bits. Those of the second are where there were zeros once.
    pub fn write(&self, b: &mut [u8]) {
        b[..8].copy_from_slice(&(self.block | self.second << 48).to_le_bytes());
        b[8..16].copy_from_slice(&self.made.to_le_bytes());
        b[16..20].copy_from_slice(&self.crc.to_le_bytes());
        b[20..24].copy_from_slice(&((self.second >> 16) as u32).to_le_bytes());
    }
    pub fn read(b: &[u8]) -> Ptr {
        let first = u64_at(b, 0);
        Ptr { block: first << 16 >> 16, second: first >> 48 | (u32_at(b, 20) as u64) << 16, made: u64_at(b, 8), crc: u32_at(b, 16) }
    }
    pub fn places(self) -> impl Iterator<Item = u64> {
        [self.block, self.second].into_iter().filter(|b| *b != 0)
    }
}
impl Node {
    fn leaf(&mut self) -> &mut Vec<(Key, Vec<u8>)> {
        match &mut self.body {
            Body::Leaf(l) => l,
            _ => unreachable!("a leaf was expected"),
        }
    }
    fn inner(&mut self) -> &mut Vec<(Key, Ptr)> {
        match &mut self.body {
            Body::Inner(l) => l,
            _ => unreachable!("an inner block was expected"),
        }
    }
    fn count(&self) -> usize {
        match &self.body {
            Body::Leaf(l) => l.len(),
            Body::Inner(l) => l.len(),
        }
    }
    fn first(&self) -> Key {
        match &self.body {
            Body::Leaf(l) => l.first().map_or((0, 0), |e| e.0),
            Body::Inner(l) => l.first().map_or((0, 0), |e| e.0),
        }
    }
    /// The child that has `key`, if any has. The first one has everything before the
    /// second. Its own key says nothing: when the one before it was dropped, it is higher
    /// than what the child may get from then on.
    fn way(&self, key: Key) -> usize {
        match &self.body {
            Body::Inner(l) => l.get(1..).unwrap_or_default().partition_point(|e| e.0 <= key),
            _ => 0,
        }
    }
    fn write(&self, block: u64, id: u64) -> Frame {
        let f = Frame::spare();
        let b = bytes(&f);
        b.fill(0);
        b[..4].copy_from_slice(&MAGIC.to_le_bytes());
        b[4] = self.level;
        b[6..8].copy_from_slice(&(self.count() as u16).to_le_bytes());
        b[8..16].copy_from_slice(&id.to_le_bytes());
        b[16..24].copy_from_slice(&self.made.to_le_bytes());
        b[24..32].copy_from_slice(&block.to_le_bytes());
        let mut key = |at: usize, k: Key| {
            b[at..at + 8].copy_from_slice(&k.0.to_le_bytes());
            b[at + 8..at + 16].copy_from_slice(&k.1.to_le_bytes());
        };
        match &self.body {
            Body::Inner(l) => {
                for (i, (k, _)) in l.iter().enumerate() {
                    key(HEAD + CHILD * i, *k);
                }
                for (i, (_, p)) in l.iter().enumerate() {
                    p.write(&mut b[HEAD + CHILD * i + 16..]);
                }
            }
            Body::Leaf(l) => {
                for (i, (k, _)) in l.iter().enumerate() {
                    key(HEAD + ITEM * i, *k);
                }
                let mut end = PAGE;
                for (i, (_, v)) in l.iter().enumerate() {
                    end -= v.len();
                    b[end..end + v.len()].copy_from_slice(v);
                    let at = HEAD + ITEM * i + 16;
                    b[at..at + 2].copy_from_slice(&(end as u16).to_le_bytes());
                    b[at + 2..at + 4].copy_from_slice(&(v.len() as u16).to_le_bytes());
                }
            }
        }
        f
    }
    /// Whatever the disk says, this must not crash.
    fn read(b: &[u8], p: Ptr) -> Option<Node> {
        let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
        if !super::intact(b, p.crc) || u32_at(b, 0) != MAGIC || u64_at(b, 16) != p.made || u64_at(b, 24) != p.block {
            return None;
        }
        let (level, n) = (b[4], u16_at(6));
        let key = |o: usize| (u64_at(b, o), u64_at(b, o + 8));
        let mut size = 0;
        let body = if level > 0 {
            if n == 0 || n > CHILDREN || level > 12 {
                return None;
            }
            size = n * CHILD;
            Body::Inner((0..n).map(|i| (key(HEAD + CHILD * i), Ptr::read(&b[HEAD + CHILD * i + 16..]))).collect())
        } else {
            if n * ITEM > ROOM {
                return None;
            }
            let mut l = Vec::with_capacity(n);
            for i in 0..n {
                let at = HEAD + ITEM * i;
                let (from, len) = (u16_at(at + 16), u16_at(at + 18));
                l.push((key(at), b.get(from..from + len)?.to_vec()));
                size += ITEM + len;
            }
            Body::Leaf(l)
        };
        let node = Node { made: p.made, level, body, size, recent: true };
        let sorted = match &node.body {
            Body::Leaf(l) => l.windows(2).all(|w| w[0].0 < w[1].0),
            Body::Inner(l) => l[1..].windows(2).all(|w| w[0].0 < w[1].0), // see `way`
        };
        (size <= ROOM && sorted).then_some(node)
    }
}

/// So many blocks of the trees stay in memory.
pub fn most_nodes() -> usize {
    (crate::mm::frame::total_pages() / 32).clamp(512, 1 << 16)
}
impl Trees {
    pub fn too_many(&self) -> bool {
        self.nodes.len() > most_nodes() * 2
    }
    pub fn new(disk: Arc<dyn Disk>, now: u64) -> Trees {
        let blocks = disk.blocks();
        Trees { disk, space: Space::new(blocks), now, safe: now - 1, dead: Vec::new(), nodes: BTreeMap::new(), thorough: false }
    }
    /// Brings a block into memory. May sleep.
    fn load(&mut self, p: Ptr) -> Res<()> {
        if let Some(n) = self.nodes.get_mut(&p.block) {
            n.recent = true;
            return if n.made == p.made { Ok(()) } else { Err(EIO) };
        }
        let n = self.fetch_node(p)?;
        self.nodes.insert(p.block, n);
        Ok(())
    }
    fn read(&self, p: Ptr, place: u64) -> Option<(Node, Frame)> {
        let f = Frame::spare();
        let g = Group::new();
        g.send(&*self.disk, Op::Read, place, vec![f.clone()]);
        g.wait(0).ok()?;
        Node::read(bytes(&f), p).map(|n| (n, f))
    }
    /// From the first place, or from the second, which then puts the first right.
    fn fetch_node(&self, p: Ptr) -> Res<Node> {
        if let Some((n, _)) = self.read(p, p.block) {
            return Ok(n);
        }
        if let Some((n, f)) = Some(p.second).filter(|b| *b != 0).and_then(|b| self.read(p, b)) {
            self.mend(p.block, f);
            return Ok(n);
        }
        println!("disk: block {} is damaged", p.block);
        Err(EIO)
    }
    /// The one time that something in use is written again: what should be there. If
    /// the power goes now, the other one is still good.
    fn mend(&self, place: u64, f: Frame) {
        println!("disk: block {} was damaged. There is a second one like it, which is good", place);
        if super::sure() {
            let c = &self.space.counts;
            c.mended.set(c.mended.get() + 1);
            let g = Group::new();
            g.send(&*self.disk, Op::Write, place, vec![f]);
            let _ = g.wait(0);
        }
    }
    fn node(&mut self, block: u64) -> &mut Node {
        self.nodes.get_mut(&block).expect("a loaded block")
    }
    /// A new, empty block that belongs to the state being made.
    fn fresh(&mut self, t: &mut Tree, level: u8) -> Res<Ptr> {
        let p = self.places(t)?;
        let body = if level == 0 { Body::Leaf(Vec::new()) } else { Body::Inner(Vec::new()) };
        self.nodes.insert(p.block, Node { made: self.now, level, body, size: 0, recent: true });
        Ok(p)
    }
    /// Two free ones. A single one must do if the disk is full: then somebody deletes.
    fn places(&mut self, t: &mut Tree) -> Res<Ptr> {
        let (block, _) = self.space.take(1, For::Trees).ok_or(ENOSPC)?;
        let second = self.space.take(1, For::Seconds).map_or(0, |b| b.0);
        t.used += 1 + (second != 0) as u64;
        Ok(Ptr { block, second, made: self.now, crc: 0 })
    }
    pub fn plant(&mut self, t: &mut Tree) -> Res<()> {
        t.root = self.fresh(t, 0)?;
        Ok(())
    }
    /// Blocks this table no longer uses.
    pub fn drop_blocks(&mut self, t: &mut Tree, start: u64, len: u32, made: u64) {
        t.used = t.used.saturating_sub(len as u64);
        if made <= t.floor {
        } else if made <= t.shared {
            self.dead.push(Dead { list: t.dead, start, len, made });
        } else {
            self.space.release(start, len, self.now);
        }
    }
    fn drop_node(&mut self, t: &mut Tree, p: Ptr) {
        self.nodes.remove(&p.block);
        for b in p.places() {
            if p.made == self.now {
                t.used = t.used.saturating_sub(1);
                self.space.give_back(b, 1); // it was never written
            } else {
                self.drop_blocks(t, b, 1, p.made);
            }
        }
    }
    /// The same block, but ours to change: a copy if it belongs to an earlier
    /// state.
    fn own(&mut self, t: &mut Tree, p: Ptr) -> Res<Ptr> {
        self.load(p)?;
        if p.made == self.now {
            return Ok(p);
        }
        let new = self.places(t)?;
        let o = self.node(p.block);
        let body = match &o.body {
            Body::Leaf(l) => Body::Leaf(l.clone()),
            Body::Inner(l) => Body::Inner(l.clone()),
        };
        let (level, size) = (o.level, o.size);
        self.nodes.insert(new.block, Node { made: self.now, level, body, size, recent: true });
        if p.made > t.shared {
            self.nodes.remove(&p.block); // no snapshot has it
        }
        p.places().for_each(|b| self.drop_blocks(t, b, 1, p.made));
        Ok(new)
    }
    pub fn get(&mut self, t: &Tree, key: Key) -> Res<Option<Vec<u8>>> {
        let mut p = t.root;
        loop {
            self.load(p)?;
            let n = self.node(p.block);
            match &n.body {
                Body::Leaf(l) => return Ok(l.binary_search_by_key(&key, |e| e.0).ok().map(|i| l[i].1.clone())),
                Body::Inner(l) => p = l[n.way(key)].1,
            }
        }
    }
    /// The nearest entry: from `key` on, or up to `key`.
    fn near(&mut self, p: Ptr, key: Key, up: bool) -> Res<Option<(Key, Vec<u8>)>> {
        self.load(p)?;
        let n = self.node(p.block);
        let at = n.way(key);
        let children: Vec<Ptr> = match &n.body {
            Body::Leaf(l) => {
                let i = l.partition_point(|e| if up { e.0 < key } else { e.0 <= key });
                return Ok(if up { l.get(i) } else { i.checked_sub(1).map(|i| &l[i]) }.cloned());
            }
            // The right child has it, or the one beside it.
            Body::Inner(l) if up => l[at..].iter().take(2).map(|e| e.1).collect(),
            Body::Inner(l) => l[at.saturating_sub(1)..=at].iter().rev().map(|e| e.1).collect(),
        };
        for c in children {
            if let Some(r) = self.near(c, key, up)? {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }
    pub fn next(&mut self, t: &Tree, key: Key) -> Res<Option<(Key, Vec<u8>)>> {
        self.near(t.root, key, true)
    }
    pub fn prev(&mut self, t: &Tree, key: Key) -> Res<Option<(Key, Vec<u8>)>> {
        self.near(t.root, key, false)
    }
    /// Calls `f` for all entries with keys from `a` to `b`, both included.
    pub fn each(&mut self, t: &Tree, a: Key, b: Key, f: &mut dyn FnMut(Key, &[u8])) -> Res<()> {
        self.each_in(t.root, a, b, f)
    }
    fn each_in(&mut self, p: Ptr, a: Key, b: Key, f: &mut dyn FnMut(Key, &[u8])) -> Res<()> {
        self.load(p)?;
        let n = self.node(p.block);
        let (from, to) = (n.way(a), n.way(b));
        let children: Vec<Ptr> = match &n.body {
            Body::Leaf(l) => {
                l.iter().filter(|e| e.0 >= a && e.0 <= b).for_each(|e| f(e.0, &e.1));
                return Ok(());
            }
            Body::Inner(l) => l[from..=to].iter().map(|e| e.1).collect(),
        };
        for c in children {
            self.each_in(c, a, b, f)?;
        }
        Ok(())
    }
    /// Splits child `i` of an inner block, both ours, for `key` to fit in.
    fn split(&mut self, t: &mut Tree, parent: u64, i: usize, key: Key) -> Res<()> {
        let c = self.node(parent).inner()[i].1;
        let level = self.node(c.block).level;
        let r = self.fresh(t, level)?;
        let n = self.node(c.block);
        // In the middle, but behind the last entry when things come in order:
        // then blocks get full.
        let (first, moved, size) = match &mut n.body {
            Body::Leaf(l) => {
                let mut at = l.len();
                if l.last().is_some_and(|e| e.0 >= key) {
                    // Where both halves are nearest to the same size.
                    let (mut sum, mut best) = (0, usize::MAX);
                    for (i, e) in l.iter().enumerate() {
                        let larger = sum.max(n.size - sum);
                        if larger < best {
                            (best, at) = (larger, i);
                        }
                        sum += ITEM + e.1.len();
                    }
                }
                let v = l.split_off(at);
                let size: usize = v.iter().map(|e| ITEM + e.1.len()).sum();
                (v.first().map_or(key, |e| e.0), Body::Leaf(v), size)
            }
            Body::Inner(l) => {
                let at = if l.last().unwrap().0 < key { l.len() - 1 } else { l.len() / 2 };
                let v = l.split_off(at);
                let size = v.len() * CHILD;
                (v[0].0, Body::Inner(v), size)
            }
        };
        n.size -= size;
        let m = self.node(r.block);
        m.body = moved;
        m.size = size;
        let p = self.node(parent);
        p.inner().insert(i + 1, (first, r));
        p.size += CHILD;
        Ok(())
    }
    pub fn put(&mut self, t: &mut Tree, key: Key, value: Vec<u8>) -> Res<()> {
        assert!(value.len() <= LONGEST, "a value of {} bytes", value.len());
        let need = ITEM + value.len();
        t.root = self.own(t, t.root)?;
        let full = |n: &Node| match n.body {
            Body::Leaf(_) => n.size + need > ROOM,
            Body::Inner(_) => n.count() >= CHILDREN,
        };
        if full(self.node(t.root.block)) {
            // The tree grows at the top.
            let old = t.root;
            let level = self.node(old.block).level;
            t.root = self.fresh(t, level + 1)?;
            let n = self.node(t.root.block);
            n.inner().push(((0, 0), old));
            n.size = CHILD;
            self.split(t, t.root.block, 0, key)?;
        }
        let mut at = t.root.block;
        while self.node(at).level > 0 {
            let i = self.node(at).way(key);
            let c = self.node(at).inner()[i].1;
            let c = self.own(t, c)?;
            self.node(at).inner()[i].1 = c;
            if full(self.node(c.block)) {
                self.split(t, at, i, key)?;
                let i = self.node(at).way(key);
                at = self.node(at).inner()[i].1.block;
            } else {
                at = c.block;
            }
        }
        let n = self.node(at);
        let l = n.leaf();
        match l.binary_search_by_key(&key, |e| e.0) {
            Ok(i) => {
                let old = core::mem::replace(&mut l[i].1, value);
                n.size = n.size + need - ITEM - old.len();
            }
            Err(i) => {
                l.insert(i, (key, value));
                n.size += need;
            }
        }
        assert!(n.size <= ROOM, "a block of a tree has {} bytes", n.size);
        Ok(())
    }
    /// Removes an entry and returns what it was.
    pub fn del(&mut self, t: &mut Tree, key: Key) -> Res<Option<Vec<u8>>> {
        if self.get(t, key)?.is_none() {
            return Ok(None);
        }
        t.root = self.own(t, t.root)?;
        let mut path = Vec::new();
        let mut at = t.root.block;
        while self.node(at).level > 0 {
            let i = self.node(at).way(key);
            let c = self.node(at).inner()[i].1;
            let c = self.own(t, c)?;
            self.node(at).inner()[i].1 = c;
            path.push((at, i));
            at = c.block;
        }
        let n = self.node(at);
        let l = n.leaf();
        let i = l.binary_search_by_key(&key, |e| e.0).map_err(|_| EIO)?;
        let old = l.remove(i).1;
        n.size -= ITEM + old.len();
        while let Some((parent, i)) = path.pop() {
            self.join(t, parent, i)?;
        }
        // The tree shrinks at the top.
        loop {
            let root = t.root;
            let n = self.node(root.block);
            if n.level == 0 {
                break;
            }
            match n.count() {
                0 => t.root = self.fresh(t, 0)?,
                1 => t.root = n.inner()[0].1,
                _ => break,
            }
            self.drop_node(t, root);
            self.load(t.root)?;
        }
        Ok(Some(old))
    }
    /// Child `i` has become smaller: drop it if it is empty, or put it together
    /// with one beside it if both are rather empty.
    fn join(&mut self, t: &mut Tree, parent: u64, i: usize) -> Res<()> {
        let c = self.node(parent).inner()[i].1;
        let n = self.node(c.block);
        if n.count() == 0 {
            let p = self.node(parent);
            p.inner().remove(i);
            p.size -= CHILD;
            self.drop_node(t, c);
            return Ok(());
        }
        let size = n.size;
        if size > ROOM / 4 {
            return Ok(());
        }
        let count = self.node(parent).count();
        for left in [i, i.wrapping_sub(1)] {
            if left == usize::MAX || left + 1 >= count {
                continue;
            }
            let (a, b) = (self.node(parent).inner()[left].1, self.node(parent).inner()[left + 1].1);
            let other = if left == i { b } else { a };
            self.load(other)?;
            if self.node(other.block).size + size > ROOM * 3 / 4 {
                continue;
            }
            let a = self.own(t, a)?;
            let b = self.own(t, b)?;
            let between = self.node(parent).inner()[left + 1].0;
            let from = self.node(b.block);
            let (moved, size) = (core::mem::replace(&mut from.body, Body::Leaf(Vec::new())), from.size);
            let to = self.node(a.block);
            match (&mut to.body, moved) {
                (Body::Leaf(x), Body::Leaf(y)) => x.extend(y),
                (Body::Inner(x), Body::Inner(mut y)) => {
                    // Its first child also has what comes before that one's
                    // key, down to the key the parent knows it by.
                    y[0].0 = between;
                    x.extend(y);
                }
                _ => return Err(EIO),
            }
            to.size += size;
            let p = self.node(parent);
            p.inner()[left].1 = a;
            p.inner().remove(left + 1);
            p.size -= CHILD;
            self.drop_node(t, b);
            return Ok(());
        }
        Ok(())
    }
    /// Finishes a tree for the disk: computes the checksums from the bottom up
    /// and collects the blocks to write.
    pub fn seal(&mut self, t: &mut Tree, out: &mut Vec<(u64, Frame)>) {
        if t.root.made == self.now {
            t.root.crc = self.seal_node(t.root, t.id, out);
        }
    }
    fn seal_node(&mut self, p: Ptr, id: u64, out: &mut Vec<(u64, Frame)>) -> u32 {
        let now = self.now;
        if let Body::Inner(l) = &self.node(p.block).body {
            let new: Vec<(usize, Ptr)> = l.iter().enumerate().filter(|(_, e)| e.1.made == now).map(|(i, e)| (i, e.1)).collect();
            for (i, c) in new {
                let crc = self.seal_node(c, id, out);
                self.node(p.block).inner()[i].1.crc = crc;
            }
        }
        let f = self.node(p.block).write(p.block, id);
        let crc = crc32c(0, bytes(&f));
        p.places().for_each(|b| out.push((b, f.clone())));
        crc
    }
    /// Goes through a whole tree and marks its blocks as used, those of the
    /// tree and, through `f`, those its entries name. Parts made up to state
    /// `known` are left out: a snapshot has them, and is walked by itself.
    /// Finds every mistake that could make the functions above stumble.
    pub fn walk(&mut self, p: Ptr, known: u64, f: &mut dyn FnMut(&mut Space, Key, &[u8]) -> bool) -> Res<()> {
        self.walk_in(p, known, None, ((0, 0), (u64::MAX, u64::MAX)), f)
    }
    fn walk_in(&mut self, p: Ptr, known: u64, level: Option<u8>, keys: (Key, Key), f: &mut dyn FnMut(&mut Space, Key, &[u8]) -> bool) -> Res<()> {
        if p.made <= known {
            return Ok(());
        }
        self.load(p)?;
        for b in p.places() {
            if !self.space.mark(b, 1) {
                println!("disk: block {} is used twice", b);
                return Err(EIO);
            }
        }
        if self.thorough && p.made <= self.safe {
            let l: Vec<(u64, Option<Frame>)> = p.places().map(|b| (b, self.read(p, b).map(|n| n.1))).collect();
            let good = l.iter().find_map(|x| x.1.clone()).ok_or(EIO)?;
            l.iter().filter(|x| x.1.is_none()).for_each(|x| self.mend(x.0, good.clone()));
        }
        let n = &self.nodes[&p.block];
        let own = n.level;
        let last = match &n.body {
            Body::Leaf(l) => l.last().map(|e| e.0),
            Body::Inner(l) => l.last().map(|e| e.0),
        };
        if level.is_some_and(|l| l != own) || last.is_some_and(|l| own == 0 && n.first() < keys.0 || l >= keys.1) {
            println!("disk: block {} is in the wrong place: level {}, {:x?} to {:x?} instead of {:x?} to {:x?}", p.block, own, n.first(), last, keys.0, keys.1);
            return Err(EIO);
        }
        match &n.body {
            Body::Leaf(l) => {
                for (k, v) in l {
                    if !f(&mut self.space, *k, v) {
                        println!("disk: entry {:x?} is wrong", k);
                        return Err(EIO);
                    }
                }
            }
            Body::Inner(l) => {
                let children = l.clone();
                self.fetch(&children, known)?;
                for (i, (k, c)) in children.iter().enumerate() {
                    if c.made > p.made {
                        return Err(EIO);
                    }
                    let end = children.get(i + 1).map_or(keys.1, |e| e.0);
                    // The first child also has what is before its key.
                    let start = if i == 0 { keys.0 } else { *k };
                    self.walk_in(*c, known, Some(own - 1), (start, end), f)?;
                }
                self.trim();
                crate::sched::breathe();
            }
        }
        Ok(())
    }
    /// Names the blocks of a tree made after state `known`: its own and those
    /// of the files in it.
    pub fn blocks(&mut self, p: Ptr, known: u64, f: &mut dyn FnMut(u64, u32)) -> Res<()> {
        if p.made <= known {
            return Ok(());
        }
        self.load(p)?;
        p.places().for_each(|b| f(b, 1));
        let children = match &self.nodes[&p.block].body {
            Body::Leaf(l) => {
                for e in l.iter().filter_map(|(k, v)| (k.1 >> 60 == 2).then(|| super::Extent::read(*k, v)).flatten()).filter(|e| e.made > known) {
                    f(e.block, e.crcs.len() as u32);
                }
                Vec::new()
            }
            Body::Inner(l) => l.clone(),
        };
        self.fetch(&children, known)?;
        for (_, c) in children {
            self.blocks(c, known, f)?;
        }
        self.trim();
        crate::sched::breathe();
        Ok(())
    }
    /// Loads several blocks at the same time.
    fn fetch(&mut self, l: &[(Key, Ptr)], known: u64) -> Res<()> {
        let g = Group::new();
        let mut got = Vec::new();
        for (_, p) in l.iter().filter(|e| e.1.made > known) {
            if !self.nodes.contains_key(&p.block) {
                let f = Frame::spare();
                g.send(&*self.disk, Op::Read, p.block, vec![f.clone()]);
                got.push((*p, f));
            }
        }
        g.wait(0)?;
        for (p, f) in got {
            if let Some(n) = Node::read(bytes(&f), p) {
                self.nodes.insert(p.block, n);
            }
        }
        Ok(())
    }
    /// Lets go of blocks that were not used lately when there are many.
    pub fn trim(&mut self) {
        let most = most_nodes();
        if self.nodes.len() <= most {
            self.space.counts.full.set(false);
            return;
        }
        self.let_go(self.nodes.len() - most * 3 / 4);
        self.space.counts.full.set(self.too_many());
    }
    /// When memory is short: half of them, or all that can go if they are few.
    /// Returns how many went.
    pub fn shrink(&mut self) -> usize {
        let n = self.nodes.len();
        self.let_go(n.div_ceil(2).max(256));
        n - self.nodes.len()
    }
    fn let_go(&mut self, mut spare: usize) {
        let safe = self.safe;
        self.nodes.retain(|_, n| {
            if spare == 0 || n.made > safe || core::mem::replace(&mut n.recent, false) {
                return true;
            }
            spare -= 1;
            false
        });
    }
}
