//! /dev: the small character devices, and random numbers.
use crate::arch;
use crate::errno::*;
use crate::fs::file::*;
use crate::fs::{self, Dentry, New};
use crate::mm::user::Buf;
use crate::sync::Mutex;
use crate::tty;
use alloc::sync::Arc;

pub fn populate() {
    for (name, major, minor) in [
        ("null", 1u64, 3u64),
        ("zero", 1, 5),
        ("full", 1, 7),
        ("random", 1, 8),
        ("urandom", 1, 9),
        ("kmsg", 1, 11),
        ("tty", 5, 0),
        ("console", 5, 1),
        ("ptmx", 5, 2),
    ] {
        fs::make_node(&format!("/dev/{}", name), New::Node(fs::S_IFCHR, major << 8 | minor), 0o666);
    }
    fs::make_node("/dev/shm", New::Dir, 0o1777);
    fs::make_node("/dev/pts", New::Dir, 0o755);
    fs::mount(&fs::at("/dev/pts").unwrap(), Dentry::new(Arc::new(tty::PtsFolder), None, alloc::vec::Vec::new()));
    for (name, to) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2")] {
        fs::make_node(&format!("/dev/{}", name), New::Link(to.as_bytes()), 0o777);
    }
}
pub fn open(rdev: u64, flags: u32) -> Res<Arc<dyn Ops>> {
    Ok(match (rdev >> 8, rdev & 0xff) {
        (1, n @ (3 | 5 | 7 | 8 | 9 | 11)) => Arc::new(Mem(n as u8)),
        (5, 0) => return tty::open_own(flags),
        (5, 1) => return tty::open_console(flags),
        (5, 2) => return tty::open_ptmx(),
        _ => return Err(ENXIO),
    })
}
struct Mem(u8);
impl Ops for Mem {
    fn read(&self, _: &File, buf: &mut Buf, _: u64) -> Res {
        match self.0 {
            3 | 11 => Ok(0),
            8 | 9 => fill_random(buf),
            _ => {
                let n = buf.left();
                buf.put_zeros(n)
            }
        }
    }
    fn write(&self, _: &File, buf: &mut Buf, _: u64) -> Res {
        match self.0 {
            7 => Err(ENOSPC),
            11 => {
                let b = buf.take_all()?;
                print!("{}", alloc::string::String::from_utf8_lossy(&b));
                Ok(b.len())
            }
            _ => {
                let n = buf.left();
                buf.skip(n);
                Ok(n)
            }
        }
    }
    fn seekable(&self) -> bool {
        self.0 != 11
    }
    fn map(&self, _: &File) -> Res<Option<Arc<Dentry>>> {
        if self.0 == 5 {
            Ok(None)
        } else {
            Err(ENODEV)
        }
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}

// Random numbers come from ChaCha20 (RFC 8439), keyed from the processor's
// generator and the clock, and keyed anew from its own output every time.
static KEY: Mutex<([u32; 8], bool)> = Mutex::new(([0; 8], false));
fn block(key: &[u32; 8], n: u64) -> [u32; 16] {
    let mut s = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574, 0, 0, 0, 0, 0, 0, 0, 0, n as u32, (n >> 32) as u32, 0, 0];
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
    for i in 0..16 {
        s[i] = s[i].wrapping_add(start[i]);
    }
    s
}
pub fn fill_random(buf: &mut Buf) -> Res {
    let mut key = {
        let mut k = KEY.lock();
        for i in 0..4 {
            let r = arch::random();
            k.0[2 * i] ^= r as u32;
            k.0[2 * i + 1] ^= (r >> 32) as u32;
        }
        k.1 = true;
        k.0
    };
    let mut done = 0;
    let mut n = 1;
    let next = block(&key, 0);
    while buf.left() > 0 {
        let b = block(&key, n);
        let b = unsafe { core::slice::from_raw_parts(b.as_ptr() as *const u8, 64) };
        match buf.put(&b[..buf.left().min(64)]) {
            Ok(k) => done += k,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        }
        n += 1;
    }
    KEY.lock().0.copy_from_slice(&next[..8]);
    key.fill(0);
    Ok(done)
}
