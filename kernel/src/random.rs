//! Random numbers fit for keys.
//!
//! Nothing here is invented. Bytes come from ChaCha20 (RFC 8439) in the way
//! D. J. Bernstein published as "fast key erasure": each answer first replaces
//! the key, so who reads the kernel's memory later learns nothing about
//! numbers given out before. What the machine offers as chance is collected
//! with BLAKE2s (RFC 7693) and enters the key only in portions of at least 256
//! bits, so nobody can follow the key by guessing small portions one by one.
use crate::arch;
use crate::errno::*;
use crate::mm::user::Buf;
use crate::sched;
use crate::sync::Mutex;
use crate::time;

const ENOUGH: usize = 256;
/// Every so often the key takes in new chance.
const RENEW: u64 = 60_000_000_000;

struct State {
    key: [u32; 8],
    pool: Blake,
    bits: usize, // of chance in the pool, by a careful estimate
    ready: bool,
    renewed: u64,
}
static STATE: Mutex<State> = Mutex::new(State { key: [0; 8], pool: Blake::new(0), bits: 0, ready: false, renewed: 0 });

/// Puts something unpredictable into the pool. `bits` says how much of it an
/// attacker cannot know; 0 is always safe.
pub fn add(data: &[u8], bits: usize) {
    let mut s = STATE.lock();
    s.pool.add(&(data.len() as u64).to_le_bytes());
    s.pool.add(&arch::cycles().to_le_bytes());
    s.pool.add(data);
    s.bits += bits;
    if s.bits >= ENOUGH {
        // The new key depends on the old one and on all that was collected.
        let mut h = core::mem::replace(&mut s.pool, Blake::new(0));
        for w in s.key {
            h.add(&w.to_le_bytes());
        }
        let d = h.end();
        s.key = core::array::from_fn(|i| u32::from_le_bytes(d[4 * i..4 * i + 4].try_into().unwrap()));
        s.bits = 0;
        s.ready = true;
        s.renewed = arch::now();
    }
}
/// Asks the processor's own generator for a full portion.
fn from_processor() {
    let mut b = [0u8; 64];
    let mut n = 0;
    for c in b.chunks_mut(8) {
        if let Some(v) = arch::hardware_random() {
            c.copy_from_slice(&v.to_le_bytes());
            n += 1;
        }
    }
    // 512 bits count as 256: nobody outside can check that generator.
    add(&b, n * 32);
}
/// Once at start, before the first program.
pub fn init() {
    test();
    from_processor();
    if !STATE.lock().ready {
        // No generator and no start value from the machine. What is left is how
        // unevenly the processor runs. A sixteenth of a bit for each sample.
        println!("random numbers: no source in this machine, measuring its clock instead");
        let mut n = 0u64;
        for _ in 0..ENOUGH * 16 {
            let t = arch::cycles();
            for i in 0..t % 61 + 20 {
                n = core::hint::black_box(n.rotate_left(7) ^ i);
            }
            let d = arch::cycles().wrapping_sub(t) ^ n;
            STATE.lock().pool.add(&d.to_le_bytes());
        }
        add(&[], ENOUGH);
    }
}
/// A key for one answer. The stored one is replaced at once.
fn take_key() -> [u32; 8] {
    let old = {
        let s = STATE.lock();
        assert!(s.ready, "random numbers before there is any chance");
        arch::now().saturating_sub(s.renewed) > RENEW
    };
    if old {
        from_processor();
    }
    let mut s = STATE.lock();
    // The copy of a virtual machine starts with the same key. Time, and the
    // processor's generator where there is one, set them apart at once.
    let own = arch::hardware_random().unwrap_or(0) ^ arch::cycles();
    let b = block(&s.key, 0, [own as u32, (own >> 32) as u32, time::real() as u32]);
    s.key.copy_from_slice(&b[..8]);
    core::array::from_fn(|i| b[8 + i])
}
pub fn fill(out: &mut [u8]) {
    let mut key = take_key();
    for (n, c) in out.chunks_mut(64).enumerate() {
        let b = block(&key, n as u32, [0; 3]);
        for (o, w) in c.chunks_mut(4).zip(b) {
            o.copy_from_slice(&w.to_le_bytes()[..o.len()]);
        }
    }
    wipe(&mut key);
}
pub fn number() -> u64 {
    let mut b = [0; 8];
    fill(&mut b);
    u64::from_le_bytes(b)
}
/// For programs. A long answer comes in pieces, so that others get their turn.
pub fn read(buf: &mut Buf) -> Res {
    let mut done = 0;
    let mut piece = [0u8; 4096];
    while buf.left() > 0 {
        let n = buf.left().min(piece.len());
        fill(&mut piece[..n]);
        match buf.put(&piece[..n]) {
            Ok(k) => done += k,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
        if buf.left() > 0 && sched::breathe() {
            break;
        }
    }
    wipe(&mut piece);
    Ok(done)
}
/// The compiler would leave out an ordinary write to memory nobody reads again.
fn wipe<T: Copy + Default>(m: &mut [T]) {
    m.iter_mut().for_each(|x| unsafe { core::ptr::write_volatile(x, T::default()) });
}

/// ChaCha20's block function, RFC 8439 section 2.3.
fn block(key: &[u32; 8], n: u32, nonce: [u32; 3]) -> [u32; 16] {
    let mut s = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574, 0, 0, 0, 0, 0, 0, 0, 0, n, nonce[0], nonce[1], nonce[2]];
    s[4..12].copy_from_slice(key);
    let start = s;
    let mut quarter = |a: usize, b: usize, c: usize, d: usize| {
        for (x, y, z, r) in [(a, b, d, 16), (c, d, b, 12), (a, b, d, 8), (c, d, b, 7)] {
            s[x] = s[x].wrapping_add(s[y]);
            s[z] = (s[z] ^ s[x]).rotate_left(r);
        }
    };
    for _ in 0..10 {
        quarter(0, 4, 8, 12);
        quarter(1, 5, 9, 13);
        quarter(2, 6, 10, 14);
        quarter(3, 7, 11, 15);
        quarter(0, 5, 10, 15);
        quarter(1, 6, 11, 12);
        quarter(2, 7, 8, 13);
        quarter(3, 4, 9, 14);
    }
    core::array::from_fn(|i| s[i].wrapping_add(start[i]))
}

/// BLAKE2s, RFC 7693, with 32 bytes of result and an optional key.
#[derive(Clone)]
pub struct Blake {
    h: [u32; 8],
    b: [u8; 64],
    n: usize, // bytes in b
    total: u64,
}
const IV: [u32; 8] = [0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19];
const SIGMA: [[u8; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];
impl Blake {
    const fn new(key_len: u32) -> Blake {
        let mut h = IV;
        h[0] ^= 0x0101_0020 ^ key_len << 8;
        Blake { h, b: [0; 64], n: 0, total: 0 }
    }
    /// With a secret of up to 32 bytes: only who knows it can compute the result.
    #[allow(dead_code)] // the network will need it
    pub fn keyed(key: &[u8]) -> Blake {
        let mut s = Blake::new(key.len() as u32);
        s.b[..key.len()].copy_from_slice(key);
        s.n = 64;
        s
    }
    pub fn add(&mut self, mut d: &[u8]) {
        while !d.is_empty() {
            if self.n == 64 {
                self.total += 64;
                self.mix(false);
                self.n = 0;
            }
            let k = d.len().min(64 - self.n);
            self.b[self.n..self.n + k].copy_from_slice(&d[..k]);
            self.n += k;
            d = &d[k..];
        }
    }
    pub fn end(mut self) -> [u8; 32] {
        self.total += self.n as u64;
        self.b[self.n..].fill(0);
        self.mix(true);
        let mut out = [0; 32];
        out.chunks_mut(4).zip(self.h).for_each(|(o, w)| o.copy_from_slice(&w.to_le_bytes()));
        out
    }
    fn mix(&mut self, last: bool) {
        let m: [u32; 16] = core::array::from_fn(|i| u32::from_le_bytes(self.b[4 * i..4 * i + 4].try_into().unwrap()));
        let mut v = [0u32; 16];
        v[..8].copy_from_slice(&self.h);
        v[8..].copy_from_slice(&IV);
        v[12] ^= self.total as u32;
        v[13] ^= (self.total >> 32) as u32;
        if last {
            v[14] = !v[14];
        }
        for s in SIGMA {
            let mut g = |a: usize, b: usize, c: usize, d: usize, i: usize| {
                for (x, r, q) in [(m[s[i] as usize], 16, 12), (m[s[i + 1] as usize], 8, 7)] {
                    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
                    v[d] = (v[d] ^ v[a]).rotate_right(r);
                    v[c] = v[c].wrapping_add(v[d]);
                    v[b] = (v[b] ^ v[c]).rotate_right(q);
                }
            };
            g(0, 4, 8, 12, 0);
            g(1, 5, 9, 13, 2);
            g(2, 6, 10, 14, 4);
            g(3, 7, 11, 15, 6);
            g(0, 5, 10, 15, 8);
            g(1, 6, 11, 12, 10);
            g(2, 7, 8, 13, 12);
            g(3, 4, 9, 14, 14);
        }
        for i in 0..8 {
            self.h[i] ^= v[i] ^ v[i + 8];
        }
    }
}
/// The examples from the two standards. A mistake here would not show in any
/// other way: wrong random numbers look like right ones.
fn test() {
    let key = core::array::from_fn(|i| u32::from_le_bytes(core::array::from_fn(|j| (4 * i + j) as u8)));
    let b = block(&key, 1, [0x0900_0000, 0x4a00_0000, 0]);
    assert!(b[0] == 0xe4e7_f110 && b[7] == 0x4e6c_d4c3 && b[15] == 0x4e3c_50a2, "ChaCha20 is wrong");
    let mut h = Blake::new(0);
    h.add(b"abc");
    let d = h.end();
    assert!(d[..8] == [0x50, 0x8c, 0x5e, 0x8c, 0x32, 0x7c, 0x14, 0xe2] && d[28..] == [0x86, 0x67, 0x59, 0x82], "BLAKE2s is wrong");
}
