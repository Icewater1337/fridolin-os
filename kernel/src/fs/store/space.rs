//! Which blocks of the disk are free. Kept in memory only: a mount finds out
//! by walking through everything that is in use, so this can never disagree
//! with the trees.
use alloc::collections::VecDeque;
use crate::sync::Var;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// Numbers that can be looked at while somebody else works with the trees.
pub struct Counts {
    pub free: Var<u64>,
    pub held: Var<u64>, // freed, but not to be used again yet
    pub changed: Var<bool>,
    pub full: Var<bool>, // too many changed blocks of the trees in memory
    pub mended: Var<u64>, // damaged blocks that were put right
    pub forgot: Var<u64>, // free blocks that the disk was told of
}
/// What a free block is wanted for. Each has its own place to look first.
#[derive(Clone, Copy)]
pub enum For {
    Files,
    Trees,
    Seconds,
}
impl Counts {
    pub fn new(free: u64) -> Arc<Counts> {
        Arc::new(Counts { free: Var::new(free), held: Var::new(0), changed: Var::new(false), full: Var::new(false), mended: Var::new(0), forgot: Var::new(0) })
    }
    fn add(&self, free: i64, held: i64) {
        self.free.set(self.free.get().wrapping_add_signed(free));
        self.held.set(self.held.get().wrapping_add_signed(held));
        self.changed.set(true);
    }
}
pub struct Space {
    used: Vec<u64>, // one bit for each block
    pub blocks: u64,
    pub counts: Arc<Counts>,
    /// Freed, but part of a state the disk may still fall back to: when that
    /// was, and what.
    waiting: VecDeque<(u64, Vec<(u64, u32)>)>,
    next: [u64; 3],
    /// What the disk does not know to be free: these since the last time, or all that
    /// is free from some block on.
    news: Vec<(u64, u32)>,
    all: Option<u64>,
}
impl Space {
    pub fn new(blocks: u64) -> Space {
        let mut used = vec![0u64; blocks.div_ceil(64) as usize];
        if blocks % 64 != 0 {
            *used.last_mut().unwrap() = u64::MAX << (blocks % 64);
        }
        Space { used, blocks, counts: Counts::new(blocks), waiting: VecDeque::new(), next: [blocks / 8, 0, blocks / 2], news: Vec::new(), all: Some(0) }
    }
    fn is_used(&self, b: u64) -> bool {
        self.used[(b / 64) as usize] >> (b % 64) & 1 != 0
    }
    /// Marks a range as used. False if some of it already is, or not there.
    pub fn mark(&mut self, start: u64, n: u32) -> bool {
        if start.checked_add(n as u64).is_none_or(|e| e > self.blocks) || (start..start + n as u64).any(|b| self.is_used(b)) {
            return false;
        }
        for b in start..start + n as u64 {
            self.used[(b / 64) as usize] |= 1 << (b % 64);
        }
        self.counts.add(-(n as i64), 0);
        true
    }
    /// The first free block from `at` on.
    fn first(&self, at: u64) -> Option<u64> {
        let mut w = (at / 64) as usize;
        let mut word = *self.used.get(w)? | ((1u64 << (at % 64)) - 1);
        while word == u64::MAX {
            w += 1;
            word = *self.used.get(w)?;
        }
        Some(w as u64 * 64 + word.trailing_ones() as u64)
    }
    /// Up to `want` blocks in a row: a full piece if there is one near, else
    /// the longest seen.
    pub fn take(&mut self, want: u32, what: For) -> Option<(u64, u32)> {
        if self.counts.free.get() == 0 {
            return None;
        }
        let mut at = self.next[what as usize];
        let mut best = (0, 0);
        let mut wrapped = false;
        let mut tries = 0;
        while best.1 < want && (tries < 256 || best.1 == 0) {
            tries += 1;
            let Some(s) = self.first(at) else {
                if wrapped {
                    break;
                }
                wrapped = true;
                at = 0;
                continue;
            };
            let mut n = 1;
            while n < want && s + (n as u64) < self.blocks && !self.is_used(s + n as u64) {
                n += 1;
            }
            if n > best.1 {
                best = (s, n);
            }
            at = s + n as u64;
        }
        let (s, n) = best;
        if n == 0 || !self.mark(s, n) {
            return None;
        }
        self.next[what as usize] = s + n as u64;
        Some((s, n))
    }
    /// Never written, so nothing can need it: free at once.
    pub fn give_back(&mut self, start: u64, n: u32) {
        for b in start..start + n as u64 {
            debug_assert!(self.is_used(b));
            self.used[(b / 64) as usize] &= !(1 << (b % 64));
        }
        self.counts.add(n as i64, 0);
    }
    /// No longer used by the state that is being made, number `now`.
    pub fn release(&mut self, start: u64, n: u32, now: u64) {
        self.counts.add(0, n as i64);
        match self.waiting.back_mut() {
            Some((g, l)) if *g == now => l.push((start, n)),
            _ => self.waiting.push_back((now, vec![(start, n)])),
        }
    }
    /// State number `safe` is on the disk. What it did not need any more stays
    /// for one more round, so that the state before is whole as well.
    pub fn settle(&mut self, safe: u64) {
        while self.waiting.front().is_some_and(|w| w.0 < safe) {
            for (s, n) in self.waiting.pop_front().unwrap().1 {
                self.counts.add(0, -(n as i64));
                self.give_back(s, n);
                if self.news.len() < 1 << 16 {
                    self.news.push((s, n));
                } else {
                    self.news.clear();
                    self.all = Some(0);
                }
            }
        }
    }
    /// The next free blocks the disk is to be told of. They are held until
    /// `forgotten`, so that nobody takes them meanwhile.
    pub fn take_free(&mut self, most: u64) -> Option<(u64, u64)> {
        let (from, end) = match self.all {
            Some(at) => (at, self.blocks),
            None => self.news.pop().map(|(s, n)| (s, s + n as u64))?,
        };
        let start = self.first(from).unwrap_or(self.blocks).min(end);
        let mut n = 0;
        while n < most && start + n < end && !self.is_used(start + n) {
            self.used[((start + n) / 64) as usize] |= 1 << ((start + n) % 64);
            n += 1;
        }
        let rest = start + n;
        if self.all.is_some() {
            self.all = (rest < end).then_some(rest);
        } else if rest < end {
            self.news.push((rest, (end - rest) as u32));
        }
        let c = &self.counts;
        c.free.set(c.free.get() - n);
        c.held.set(c.held.get() + n);
        Some((start, n))
    }
    pub fn forgotten(&mut self, start: u64, n: u64) {
        (start..start + n).for_each(|b| self.used[(b / 64) as usize] &= !(1 << (b % 64)));
        let c = &self.counts;
        c.held.set(c.held.get() - n);
        c.free.set(c.free.get() + n);
        c.forgot.set(c.forgot.get() + n);
    }
    /// Is exactly what `walked` found in use here, too, or still waiting?
    /// Else one block where they differ.
    pub fn compare(&self, walked: &mut Space) -> Option<u64> {
        for (_, l) in &self.waiting {
            for (s, n) in l {
                if !walked.mark(*s, *n) {
                    return Some(*s);
                }
            }
        }
        let i = (0..self.used.len()).find(|i| self.used[*i] != walked.used[*i])?;
        Some(i as u64 * 64 + (self.used[i] ^ walked.used[i]).trailing_zeros() as u64)
    }
}
