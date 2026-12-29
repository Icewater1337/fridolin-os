//! Devices, and /dev with the small ones.
pub mod disk;
pub mod net;
pub mod pci;
pub mod virtio;
pub mod wire;

use crate::errno::*;
use crate::fs::file::*;
use crate::fs::{self, Dentry, Inode, New, Spot};
use crate::mm::user::Buf;
use crate::random;
use crate::tty;
use alloc::sync::Arc;

/// The small devices, those that are nobody's first: a cell gets only them.
const SMALL: [(&str, u64, u64); 14] = [
    ("null", 1, 3),
    ("zero", 1, 5),
    ("full", 1, 7),
    ("random", 1, 8),
    ("urandom", 1, 9),
    ("tty", 5, 0),
    ("ptmx", 5, 2),
    ("kmsg", 1, 11),
    ("console", 5, 1),
    ("store", 10, 200),
    ("net", 10, 201),
    ("bucket", 10, 202),
    ("image", 10, 203),
    ("wire", 10, 204),
];
const NOBODYS: usize = 7;
/// Makes the names in a /dev.
pub fn fill(dir: &Arc<dyn Inode>, all: bool) -> Res<()> {
    let node = |name: &str, what: New, mode: u32| dir.create(name.as_bytes(), what, mode, 0, 0).map(drop);
    for (name, major, minor) in &SMALL[..if all { SMALL.len() } else { NOBODYS }] {
        node(name, New::Node(fs::S_IFCHR, major << 8 | minor), 0o666)?;
    }
    node("shm", New::Dir, 0o1777)?;
    node("pts", New::Dir, 0o755)?;
    for (name, to) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2")] {
        node(name, New::Link(to.as_bytes()), 0o777)?;
    }
    for (i, (name, _)) in disk::all().iter().enumerate().filter(|_| all) {
        node(name, New::Node(fs::S_IFBLK, disk::MAJOR << 8 | 16 * i as u64), 0o600)?;
    }
    Ok(())
}
pub fn populate(dev: &Spot) {
    fill(&dev.inode, true).expect("/dev");
    fs::mount(&dev.child(b"pts").expect("/dev/pts"), Dentry::new(Arc::new(tty::PtsFolder), None, alloc::vec::Vec::new()));
}
/// Finds the machine's devices. Before the other processors start: they get to
/// know the devices' memory by then.
pub fn start() {
    for d in virtio::find() {
        match d.kind {
            1 => net::start_virtual(&d),
            2 => disk::start_virtual(&d),
            3 if crate::arch::inside() => wire::start(&d),
            4 => virtio::ask_for_chance(&d),
            _ => {}
        }
    }
}
pub fn open(rdev: u64, flags: u32) -> Res<Arc<dyn Ops>> {
    if crate::cell::here() != 0 && !SMALL[..NOBODYS].iter().any(|(_, major, minor)| rdev == major << 8 | minor) {
        return Err(EACCES);
    }
    Ok(match (rdev >> 8, rdev & 0xff) {
        (1, n @ (3 | 5 | 7 | 8 | 9 | 11)) => Arc::new(Mem(n as u8)),
        (disk::MAJOR, n) => Arc::new(disk::Raw(disk::get(n as usize / 16).ok_or(ENXIO)?)),
        (5, 0) => return tty::open_own(flags),
        (5, 1) => return tty::open_console(flags),
        (5, 2) => return tty::open_ptmx(),
        (10, 200) => Arc::new(fs::store::control::Control),
        (10, 201) => Arc::new(crate::net::wire::Control),
        (10, 202) => return crate::arch::bucket::open(),
        (10, 203) => Arc::new(fs::image::Whole),
        (10, 204) => return wire::open(),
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
    fn map(&self, _: &File) -> Res<Option<Spot>> {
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
