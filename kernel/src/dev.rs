//! Devices, and /dev with the small ones.
pub mod disk;
mod intel;
mod keys;
pub mod net;
mod nvme;
mod parts;
pub mod pci;
mod sealed;
mod usb;
pub mod virtio;
pub mod wire;

use crate::errno::*;
use crate::fs::file::*;
use crate::fs::{self, Dentry, Inode, New, Spot};
use crate::mm::user::Buf;
use crate::random;
use crate::tty;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The small devices, those that are nobody's first: a cell gets only them.
const SMALL: [(&str, u64, u64); 16] = [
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
    ("system", 10, 205),
    ("keys", 10, 206),
];
const NOBODYS: usize = 7;
/// Makes the names in a /dev.
pub fn fill(dir: &Arc<dyn Inode>, all: bool) -> Res<()> {
    let node = |name: &str, what: New, mode: u32| dir.create(name.as_bytes(), what, mode, 0, 0).map(drop);
    for (name, major, minor) in &SMALL[..if all { SMALL.len() } else { NOBODYS }] {
        // Whoever can use the console could type for its shell, which is root's.
        let mode = if matches!(*name, "console" | "kmsg") { 0o600 } else { 0o666 };
        node(name, New::Node(fs::S_IFCHR, major << 8 | minor), mode)?;
    }
    node("shm", New::Dir, 0o1777)?;
    node("pts", New::Dir, 0o755)?;
    for (name, to) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2")] {
        node(name, New::Link(to.as_bytes()), 0o777)?;
    }
    Ok(())
}
/// The disks and their partitions in /dev. In /dev/ours are links to those of the disk
/// that we were started from, by what they are: loader, state, system-a, system-b, data.
pub fn name_disks() -> Res<()> {
    let place = fs::folder("/dev");
    let dev = place.inode.clone();
    if dev.lookup(b"ours").is_err() {
        dev.create(b"ours", New::Dir, 0o755, 0, 0)?;
    }
    let ours = dev.lookup(b"ours")?;
    for (dir, kind) in [(&dev, fs::S_IFBLK), (&ours, fs::S_IFLNK)] {
        for e in dir.list()?.iter().filter(|e| e.mode & fs::S_IFMT == kind && dir.lookup(&e.name).is_ok_and(|i| kind == fs::S_IFLNK || i.stat().rdev >> 8 == disk::MAJOR)) {
            dir.unlink(&e.name, false)?;
            if kind == fs::S_IFBLK { place.d.forget(&e.name) } else { fs::folder("/dev/ours").d.forget(&e.name) }
        }
    }
    for k in disk::all() {
        dev.create(k.name.as_bytes(), New::Node(fs::S_IFBLK, disk::MAJOR << 8 | k.minor), 0o600, 0, 0)?;
        if !k.ours.is_empty() {
            ours.create(k.ours.as_bytes(), New::Link(format!("../{}", k.name).as_bytes()), 0o777, 0, 0)?;
        }
    }
    Ok(())
}
pub fn populate(dev: &Spot) {
    fill(&dev.inode, true).expect("/dev");
    name_disks().expect("the disks in /dev");
    fs::mount(&dev.child(b"pts").expect("/dev/pts"), Dentry::new(Arc::new(tty::PtsFolder), None, Vec::new()));
}
/// Finds the machine's devices. Before the other processors start: they get to
/// know the devices' memory by then.
pub fn start() {
    keys::start();
    let (mut virtual_ones, mut others) = (virtio::in_buckets(), Vec::new());
    for d in if crate::arch::inside() { Vec::new() } else { pci::find() } {
        match virtio::on_pci(d) {
            Ok(v) => virtual_ones.push(v),
            Err(d) => others.push(*d),
        }
    }
    for d in others {
        let r = match d.class >> 8 {
            0x0108 if d.class & 0xff == 2 => nvme::start(&d),
            0x0c03 => usb::start(&d),
            0x0200 if intel::known(&d) => intel::start(&d),
            0x0200 => Err("no driver for this network card"),
            _ => Ok(()),
        };
        if let Err(e) = r {
            println!("device {:04x}:{:04x} is of no use: {}", d.kind.0, d.kind.1, e);
        }
    }
    for d in virtual_ones {
        match d.kind {
            1 => net::start_virtual(&d),
            2 => disk::start_virtual(&d),
            3 if crate::arch::inside() => wire::start(&d),
            4 => virtio::ask_for_chance(&d),
            _ => {}
        }
    }
}
pub use usb::watch;
pub fn open(rdev: u64, flags: u32) -> Res<Arc<dyn Ops>> {
    if crate::cell::here() != 0 && !SMALL[..NOBODYS].iter().any(|(_, major, minor)| rdev == major << 8 | minor) {
        return Err(EACCES);
    }
    Ok(match (rdev >> 8, rdev & 0xff) {
        (1, 11) if crate::cell::here() == 0 => Arc::new(Messages),
        (1, n @ (3 | 5 | 7 | 8 | 9 | 11)) => Arc::new(Mem(n as u8)),
        (disk::MAJOR, n) => Arc::new(disk::Raw(disk::get(n).ok_or(ENXIO)?.disk, n)),
        (5, 0) => return tty::open_own(flags),
        (5, 1) => return tty::open_console(flags),
        (5, 2) => return tty::open_ptmx(),
        (10, 200) => Arc::new(fs::store::control::Control),
        (10, 201) => Arc::new(crate::net::wire::Control),
        (10, 202) => return crate::arch::bucket::open(),
        (10, 203) => Arc::new(fs::image::Whole),
        (10, 205) => return fs::image::system(),
        (10, 206) => Arc::new(keys::Choice),
        (10, 204) => return wire::open(),
        _ => return Err(ENXIO),
    })
}
struct Mem(u8);
fn say(buf: &mut Buf) -> Res {
    let b = buf.take_all()?;
    print!("{}", alloc::string::String::from_utf8_lossy(&b));
    Ok(b.len())
}
/// /dev/kmsg outside of cells: reads what the kernel has said, up to now.
struct Messages;
impl Ops for Messages {
    fn read(&self, _: &File, buf: &mut Buf, off: u64) -> Res {
        crate::proc::right(crate::proc::cap::SYS_ADMIN)?;
        buf.put(crate::print::kept(usize::MAX).get(off as usize..).unwrap_or(&[]))
    }
    fn write(&self, _: &File, buf: &mut Buf, _: u64) -> Res {
        say(buf)
    }
    fn seekable(&self) -> bool {
        true
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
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
            11 => say(buf),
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
