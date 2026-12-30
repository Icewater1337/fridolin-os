//! Copies between the kernel and programs. A bad address is an EFAULT, never
//! a crash: the processor's fault leads back here.
use crate::arch::{self, USER_TOP};
use crate::errno::*;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

pub fn check(addr: usize, len: usize) -> Res<()> {
    if len <= USER_TOP && addr <= USER_TOP - len {
        Ok(())
    } else {
        Err(EFAULT)
    }
}
/// A checked address, also for a processor that does not wait for the check: it would
/// fetch the kernel's memory for a program, and that leaves traces.
fn really(addr: usize) -> usize {
    arch::below(addr, USER_TOP)
}
pub fn read(addr: usize, buf: &mut [u8]) -> Res<()> {
    check(addr, buf.len())?;
    if arch::copy_user(buf.as_mut_ptr() as usize, really(addr), buf.len()) == 0 {
        Ok(())
    } else {
        Err(failed())
    }
}
pub fn write(addr: usize, buf: &[u8]) -> Res<()> {
    check(addr, buf.len())?;
    if arch::copy_user(really(addr), buf.as_ptr() as usize, buf.len()) == 0 {
        Ok(())
    } else {
        Err(failed())
    }
}
/// Why a copy ended early.
fn failed() -> Errno {
    if crate::sched::current().absent.get().is_some() {
        EABSENT
    } else {
        EFAULT
    }
}
/// After EABSENT and with no lock held: gets the memory, for a second try.
pub fn bring() -> Res<()> {
    let (va, want) = crate::sched::current().absent.replace(None).ok_or(EFAULT)?;
    super::space::serve(va, want).map_err(|e| {
        if matches!(e, super::space::Fault::NoMemory) {
            crate::proc::out_of_memory();
        }
        EFAULT
    })
}
/// Plain data that may cross the border in both directions.
pub trait Plain: Copy {}
macro_rules! plain { ($($t:ty),*) => { $(impl Plain for $t {} impl<const N: usize> Plain for [$t; N] {})* } }
plain!(u8, u16, u32, u64, i8, i16, i32, i64, usize, isize);

pub fn get<T: Plain>(addr: usize) -> Res<T> {
    let mut v = core::mem::MaybeUninit::<T>::uninit();
    let b = unsafe { core::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, core::mem::size_of::<T>()) };
    read(addr, b)?;
    Ok(unsafe { v.assume_init() })
}
pub fn put<T: Plain>(addr: usize, v: T) -> Res<()> {
    write(addr, unsafe { core::slice::from_raw_parts(&v as *const T as *const u8, core::mem::size_of::<T>()) })
}
pub fn zero(addr: usize, len: usize) -> Res<()> {
    check(addr, len)?;
    if arch::zero_user(really(addr), len) == 0 {
        Ok(())
    } else {
        Err(failed())
    }
}
/// A zero-terminated string.
pub fn string(addr: usize, max: usize) -> Res<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = addr;
    let mut buf = [0u8; 256];
    loop {
        // Never read past the page the string may end in.
        let n = (256 - at % 256).min(256);
        read(at, &mut buf[..n])?;
        if let Some(z) = buf[..n].iter().position(|&b| b == 0) {
            out.extend_from_slice(&buf[..z]);
            return if out.len() < max { Ok(out) } else { Err(ENAMETOOLONG) };
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() >= max {
            return Err(ENAMETOOLONG);
        }
        at += n;
    }
}
pub fn path(addr: usize) -> Res<Vec<u8>> {
    string(addr, 4096)
}

/// The memory a read fills or a write takes from: a program's, possibly in
/// several pieces, or the kernel's own.
#[derive(Clone)]
pub struct Buf {
    kernel: bool,
    at: usize,
    left: usize,
    more: VecDeque<(usize, usize)>,
    total: usize,
    busy: usize, // bytes since others could enter the kernel
}
impl Buf {
    pub fn user(addr: usize, len: usize) -> Res<Buf> {
        let len = len.min(0x7fff_f000);
        check(addr, len)?;
        Ok(Buf { kernel: false, at: addr, left: len, more: VecDeque::new(), total: len, busy: 0 })
    }
    pub fn iov(addr: usize, count: usize) -> Res<Buf> {
        if count > 1024 {
            return Err(EINVAL);
        }
        let mut b = Buf { kernel: false, at: 0, left: 0, more: VecDeque::new(), total: 0, busy: 0 };
        for i in 0..count {
            let [base, len] = get::<[usize; 2]>(addr.wrapping_add(i * 16))?;
            if len > isize::MAX as usize {
                return Err(EINVAL);
            }
            check(base, len)?;
            let len = len.min(0x7fff_f000 - b.total);
            if len > 0 {
                b.more.push_back((base, len));
                b.total += len;
            }
        }
        b.next();
        Ok(b)
    }
    /// The kernel's own memory. Only for the length of the borrow in the caller.
    pub fn kernel(p: *mut u8, len: usize) -> Buf {
        Buf { kernel: true, at: p as usize, left: len, more: VecDeque::new(), total: len, busy: 0 }
    }
    fn next(&mut self) {
        while self.left == 0 {
            let Some((a, l)) = self.more.pop_front() else { return };
            self.at = a;
            self.left = l;
        }
    }
    pub fn left(&self) -> usize {
        self.total
    }
    fn step(&mut self, n: usize) {
        self.at += n;
        self.left -= n;
        self.total -= n;
        self.next();
        self.busy += n;
        if self.busy >= 1 << 18 {
            self.busy = 0;
            crate::smp::rest();
        }
    }
    /// A copy ended early: some of it counts, unless it will be tried again.
    fn broke(&mut self, start: Option<Buf>, done: usize) -> Res<usize> {
        let e = failed();
        if e == EABSENT {
            if let Some(s) = start {
                *self = s;
            }
            return Err(e);
        }
        if done > 0 {
            Ok(done)
        } else {
            Err(e)
        }
    }
    /// Kernel to buffer. Returns how much fitted.
    pub fn put(&mut self, mut data: &[u8]) -> Res<usize> {
        let start = (!self.more.is_empty()).then(|| self.clone());
        let mut done = 0;
        while !data.is_empty() && self.left > 0 {
            let n = data.len().min(self.left);
            if self.kernel {
                unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.at as *mut u8, n) };
            } else if arch::copy_user(really(self.at), data.as_ptr() as usize, n) != 0 {
                return self.broke(start, done);
            }
            self.step(n);
            done += n;
            data = &data[n..];
        }
        Ok(done)
    }
    /// Buffer to kernel. Returns how much there was.
    pub fn take(&mut self, mut out: &mut [u8]) -> Res<usize> {
        let start = (!self.more.is_empty()).then(|| self.clone());
        let mut done = 0;
        while !out.is_empty() && self.left > 0 {
            let n = out.len().min(self.left);
            if self.kernel {
                unsafe { core::ptr::copy_nonoverlapping(self.at as *const u8, out.as_mut_ptr(), n) };
            } else if arch::copy_user(out.as_mut_ptr() as usize, really(self.at), n) != 0 {
                return self.broke(start, done);
            }
            self.step(n);
            done += n;
            out = &mut out[n..];
        }
        Ok(done)
    }
    /// All of it, for what is taken in one piece. No such thing is large.
    pub fn take_all(&mut self) -> Res<Vec<u8>> {
        if self.total > 1 << 20 {
            return Err(EINVAL);
        }
        let mut v = vec![0u8; self.total];
        let n = self.take(&mut v)?;
        if n < v.len() {
            return Err(EFAULT);
        }
        Ok(v)
    }
    pub fn put_zeros(&mut self, mut n: usize) -> Res<usize> {
        let z = [0u8; 512];
        let mut done = 0;
        while n > 0 && self.left > 0 {
            let k = self.put(&z[..n.min(512)])?;
            done += k;
            n -= k;
        }
        Ok(done)
    }
    /// Only the first `n` bytes from here on.
    pub fn shorten(&mut self, n: usize) {
        self.total = self.total.min(n);
        self.left = self.left.min(n);
        let mut rest = self.total - self.left;
        self.more.retain_mut(|(_, l)| {
            *l = (*l).min(rest);
            rest -= *l;
            *l > 0
        });
    }
    pub fn skip(&mut self, mut n: usize) {
        while n > 0 && self.left > 0 {
            let k = n.min(self.left);
            self.step(k);
            n -= k;
        }
    }
}
