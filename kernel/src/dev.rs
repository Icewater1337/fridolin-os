//! /dev: the small character devices.
use crate::errno::*;
use crate::fs::file::*;
use crate::fs::{self, Dentry, New};
use crate::mm::user::Buf;
use crate::random;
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
            8 | 9 => random::read(buf),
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
            8 | 9 => {
                // Welcome, but who writes it may know it: it counts for nothing.
                let mut b = [0; 512];
                let n = buf.take(&mut b)?;
                random::add(&b[..n], 0);
                Ok(n)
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
