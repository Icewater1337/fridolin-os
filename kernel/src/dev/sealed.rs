//! An encrypted part of a disk: AES with 256 bits in the mode XTS (IEEE 1619), made
//! for disks. Each block of 4 KB for itself, with its number. Whoever has the disk
//! sees how much is written and where, not what; nor can the disk tell if somebody
//! changed something, but the checksums of the file system can.
//!
//! How the key is kept, and what makes it out of a password, is not the kernel's
//! business: parts/locks.go.
use super::disk::{Disk, Done, Op, Request};
use crate::arch;
use crate::mm::frame::Frame;
use crate::mm::PAGE;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

type Keys = [u128; 15]; // in memory as the processor wants them
struct Cipher {
    seal: Keys,
    open: Keys,
    number: Keys,
}
// Computed once at the start, not looked up from a list of 256 numbers without meaning.
const fn times(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        a = a << 1 ^ if a & 0x80 != 0 { 0x1b } else { 0 };
        b >>= 1;
    }
    r
}
const fn box_of() -> [u8; 256] {
    let mut out = [0x63; 256];
    // 3 reaches every number but 0 by its powers, and 0xf6 is what it needs to become 1.
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p = times(p, 3);
        q = times(q, 0xf6);
        out[p as usize] = 0x63 ^ q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        if p == 1 {
            return out;
        }
    }
}
static BOX: [u8; 256] = box_of();

fn round_keys(key: &[u8]) -> Keys {
    let mut w = [[0u8; 4]; 60];
    let mut round = 1;
    for i in 0..60 {
        if i < 8 {
            w[i].copy_from_slice(&key[4 * i..4 * i + 4]);
            continue;
        }
        let mut t = w[i - 1];
        if i % 4 == 0 {
            t = t.map(|b| BOX[b as usize]);
        }
        if i % 8 == 0 {
            t.rotate_left(1);
            t[0] ^= round;
            round = times(round, 2);
        }
        for (k, b) in t.iter().enumerate() {
            w[i][k] = w[i - 8][k] ^ b;
        }
    }
    core::array::from_fn(|r| u128::from_le_bytes(core::array::from_fn(|i| w[4 * r + i / 4][i % 4])))
}
/// For the way back: the other way round, and those in the middle mixed.
fn backwards(k: &Keys) -> Keys {
    core::array::from_fn(|r| {
        let b = k[14 - r].to_le_bytes();
        if r == 0 || r == 14 {
            return k[14 - r];
        }
        u128::from_le_bytes(core::array::from_fn(|i| (0..4).fold(0, |s, j| s ^ times(b[i / 4 * 4 + j], [14, 11, 13, 9][(j + 4 - i % 4) % 4]))))
    })
}
impl Cipher {
    fn new(key: &[u8; 64]) -> Cipher {
        let seal = round_keys(&key[..32]);
        Cipher { open: backwards(&seal), seal, number: round_keys(&key[32..]) }
    }
    fn page(&self, block: u64, from: &Frame, to: &Frame, seal: bool) {
        let mut n = block as u128;
        arch::aes(&self.number, &mut n);
        arch::xts(if seal { &self.seal } else { &self.open }, &n, from.ptr(), to.ptr(), PAGE / 128, seal);
    }
}

pub struct Sealed {
    under: Arc<dyn Disk>,
    first: u64, // before that is what is needed to get at the key
    cipher: Cipher,
    me: Weak<Sealed>,
}
impl Sealed {
    pub fn new(under: Arc<dyn Disk>, first: u64, key: &[u8; 64]) -> Option<Arc<Sealed>> {
        (arch::has_aes() && first < under.blocks()).then(|| Arc::new_cyclic(|me| Sealed { under, first, cipher: Cipher::new(key), me: me.clone() }))
    }
}
/// A request that is under way below.
struct Under {
    r: Request,
    by: Arc<Sealed>,
}
impl Done for Under {
    fn done(&self, _: &Request, ok: bool) {
        if ok && self.r.op == Op::Read {
            for (i, f) in self.r.pages.iter().enumerate() {
                self.by.cipher.page(self.r.block + i as u64, f, f, false);
            }
        }
        self.r.done.done(&self.r, ok);
    }
}
impl Disk for Sealed {
    fn blocks(&self) -> u64 {
        self.under.blocks() - self.first
    }
    fn longest(&self) -> usize {
        self.under.longest()
    }
    fn sector(&self) -> usize {
        self.under.sector()
    }
    fn poll(&self) {
        self.under.poll()
    }
    fn send(&self, r: Request) {
        let len = if let Op::Forget(n) = r.op { n } else { r.pages.len() as u64 };
        let Some(by) = self.me.upgrade().filter(|_| r.block.checked_add(len).is_some_and(|e| e <= self.blocks())) else {
            return r.done.done(&r, false);
        };
        let pages: Vec<Frame> = if r.op == Op::Write {
            // What is in memory stays readable, so the disk gets a copy.
            let seal = |(i, f): (usize, &Frame)| {
                // Without any memory left: what is on its way to the disk gives some back.
                let end = crate::time::now() + 10_000_000_000;
                let out = loop {
                    match Frame::if_spare() {
                        Some(f) => break f,
                        None if crate::time::now() > end => break Frame::spare(),
                        None => self.under.poll(),
                    }
                };
                self.cipher.page(r.block + i as u64, f, &out, true);
                out
            };
            r.pages.iter().enumerate().map(seal).collect()
        } else {
            r.pages.clone()
        };
        self.under.send(Request { op: r.op, block: r.block + self.first, pages, done: Arc::new(Under { r, by }) });
    }
}
