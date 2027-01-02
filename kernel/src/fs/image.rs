//! The program image that `tools/mkimage` writes. Layout, all numbers
//! little-endian: "FOSIMG1\0", count u32, a number u32 that no other image has (from a
//! checksum over everything), then per entry
//!   kind u8, pad u8, path length u16, mode u32, uid u32, gid u32,
//!   mtime i64 (seconds), size u64, offset u64, device u64, path bytes, and
//!   for links their target (size bytes); padded to 8 bytes.
//! File contents start on page borders and are padded with zeros.
//!
//! A virtual machine or the loader puts all of it into memory, or the loader only
//! its table of files. Then contents come from the disk when somebody needs them,
//! are compared with their checksums, and go again when memory gets short. How the
//! loader's file looks is in parts/system.go.
use super::file::{File, Ops};
use super::ram::Ram;
use super::*;
use crate::arch::virt_to_phys;
use crate::dev::disk::{self, Disk, Group, Op};
use crate::mm::{frame, frame::Frame, PAGE};
use crate::sync::{Global, Var};
use crate::wait::{self, WaitQueue};
use alloc::string::String;

struct Image {
    memory: usize, // address of what is in memory from its first page on
    loaded: u64,   // so many pages
    pages: u64,    // of so many
    disk: Option<(Arc<dyn Disk>, u64)>, // where the others are: the block of the first page
    sums: &'static [u8],
    // The pages that came from the disk, as frame numbers. 0 is not here, RECENT is
    // set when one is used.
    here: Global<Vec<u32>>,
    count: Var<usize>,
    hand: Var<usize>, // where `shrink` goes on
    coming: Mutex<Vec<(u64, u64)>>,
    came: WaitQueue,
    // Where the last few readers would go on, and how much they got at once.
    readers: Global<[(u64, u64); 16]>,
    turn: Var<usize>,
}
const RECENT: u32 = 1 << 31;
static IMAGE: Global<Option<Image>> = Global::new(None);
static ID: Var<u32> = Var::new(0);

/// Which image this is.
pub fn id() -> u32 {
    ID.get()
}

fn image() -> Option<&'static Image> {
    IMAGE.get().as_ref()
}
/// A page of the image if it is in memory.
pub fn page(n: u64) -> Option<Frame> {
    let i = image()?;
    if n < i.loaded {
        return Some(Frame::share(i.memory + n as usize * PAGE));
    }
    let p = i.here.get().get_mut(n as usize)?;
    (*p != 0).then(|| {
        *p |= RECENT;
        Frame::share((*p & !RECENT) as usize * PAGE)
    })
}
/// Is this the disk or the slot that the system comes from?
pub fn uses(d: &Arc<dyn Disk>) -> bool {
    image().and_then(|i| i.disk.as_ref()).is_some_and(|s| disk::touch(&s.0, d))
}
/// Pages that came from the disk and are in memory.
pub fn pages() -> usize {
    image().map_or(0, |i| i.count.get())
}
/// Gets a page from the disk, and some of those behind it.
pub fn bring(n: u64) -> Res<()> {
    let i = image().ok_or(EIO)?;
    let (disk, first) = i.disk.as_ref().filter(|_| n < i.pages).ok_or(EIO)?;
    let moving = |n: u64| i.coming.lock().iter().any(|c| (c.0..c.1).contains(&n));
    // Somebody else may be at it.
    wait::surely(&i.came, || !moving(n));
    if page(n).is_some() {
        return Ok(());
    }
    // Who reads in order gets more each time.
    let readers = i.readers.get();
    let slot = readers.iter().position(|r| r.0 == n && r.1 != 0);
    let len = slot.map_or(32, |s| (readers[s].1 * 2).min(512));
    let slot = slot.unwrap_or_else(|| {
        i.turn.set(i.turn.get() + 1);
        i.turn.get() % readers.len()
    });
    if frame::free_pages() < store::low() {
        shrink(1024);
    }
    let _all = frame::no_charge();
    let mut got: Vec<Frame> = Vec::new();
    while (got.len() as u64) < len.min(i.pages - n) {
        let m = n + got.len() as u64;
        if m > n && (page(m).is_some() || moving(m)) {
            break;
        }
        match Frame::new() {
            Some(f) => got.push(f),
            None if m == n => return Err(ENOMEM),
            None => break,
        }
    }
    let end = n + got.len() as u64;
    readers[slot] = (end, len);
    i.coming.lock().push((n, end));
    let g = Group::new();
    for (k, c) in got.chunks(disk.longest()).enumerate() {
        g.send(&**disk, Op::Read, first + n + (k * disk.longest()) as u64, c.to_vec());
    }
    let r = g.wait(0);
    i.coming.lock().retain(|c| c.0 != n);
    i.came.wake();
    r?;
    for (k, f) in got.into_iter().enumerate() {
        let m = n as usize + k;
        let sum = crate::arch::crc32c(0, unsafe { core::slice::from_raw_parts(f.ptr(), PAGE) });
        if i.sums[4 * m..4 * m + 4] != sum.to_le_bytes() {
            println!("disk: page {} of the system is damaged", m);
            if k == 0 {
                return Err(EIO);
            }
        } else {
            i.here.get()[m] = (f.into_raw() / PAGE) as u32;
            i.count.set(i.count.get() + 1);
        }
    }
    Ok(())
}
/// Lets go of about `want` pages that nobody has mapped and that can be read again.
pub fn shrink(want: usize) -> usize {
    let Some(i) = image().filter(|i| i.count.get() > 0) else { return 0 };
    let l = i.here.get();
    let (mut n, mut at) = (0, i.hand.get());
    // Twice round: the first time only says who was not used lately.
    for _ in 0..2 * l.len() {
        if n >= want {
            break;
        }
        at = if at + 1 >= l.len() { 0 } else { at + 1 };
        let p = l[at];
        if p & RECENT != 0 {
            l[at] = p & !RECENT;
        } else if p != 0 && frame::refs(p as usize * PAGE) == 1 {
            l[at] = 0;
            drop(unsafe { Frame::from_raw(p as usize * PAGE) });
            n += 1;
        }
    }
    i.hand.set(at);
    i.count.set(i.count.get() - n);
    n
}

/// Finds the image in what was loaded, and the rest of it on the disk.
fn find(b: &'static [u8]) -> Result<&'static [u8], String> {
    let one = |memory: usize, loaded: usize, pages: usize, disk, sums| {
        let here = if loaded < pages { vec![0; pages] } else { Vec::new() };
        *IMAGE.get() = Some(Image {
            memory: virt_to_phys(memory),
            loaded: loaded as u64,
            pages: pages as u64,
            disk,
            sums,
            here: Global::new(here),
            count: Var::new(0),
            hand: Var::new(0),
            coming: Mutex::new(Vec::new()),
            came: WaitQueue::new(),
            readers: Global::new([(0, 0); 16]),
            turn: Var::new(0),
        })
    };
    if b.len() < PAGE || &b[..8] != b"FOSSYS1\0" {
        one(b.as_ptr() as usize, b.len().div_ceil(PAGE), b.len().div_ceil(PAGE), None, &[]);
        return Ok(b);
    }
    // The loader has looked whether these numbers can be right.
    let num = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) as usize;
    let (sums, image, len) = (&b[num(136)..num(136) + num(144)], num(160), num(168));
    let version = String::from_utf8_lossy(&b[24..88]);
    println!("system {}", version.trim_end_matches('\0'));
    WHOLE.set((virt_to_phys(b.as_ptr() as usize), if b.len() >= num(8) { num(8) } else { 0 }));
    let disk = match crate::option("slot") {
        _ if b.len() >= num(8) => None,
        Some(s) => Some((disk::ours(if s == "b" { "system-b" } else { "system-a" }).ok_or("the disk it was started from is not found")?, (image / PAGE) as u64)),
        None => return Err(String::from("only a part of it was loaded")),
    };
    one(b[image..].as_ptr() as usize, (b.len() - image) / PAGE, len / PAGE, disk, sums);
    Ok(&b[image..])
}
pub fn load(root: &Arc<Ram>, loaded: &'static [u8]) -> Result<(), String> {
    let img = find(loaded)?;
    if img.len() < 16 || &img[..8] != b"FOSIMG1\0" {
        return Err(format!("not found ({} bytes)", img.len()));
    }
    let u16at = |o: usize| u16::from_le_bytes(img[o..o + 2].try_into().unwrap());
    let u32at = |o: usize| u32::from_le_bytes(img[o..o + 4].try_into().unwrap());
    let u64at = |o: usize| u64::from_le_bytes(img[o..o + 8].try_into().unwrap());
    let count = u32at(8);
    // The option is for tests: what is on a disk from before is then of another one.
    ID.set(crate::option("image").and_then(|n| n.parse().ok()).unwrap_or(u32at(12)));
    let mut at = 16;
    let root: Arc<dyn Inode> = root.clone();
    let mut last: (Vec<u8>, Arc<dyn Inode>) = (Vec::new(), root.clone());
    let find = |path: &[u8]| -> Option<Arc<dyn Inode>> {
        let mut d = root.clone();
        for c in path.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
            d = d.lookup(c).ok()?;
        }
        Some(d)
    };
    for _ in 0..count {
        let (kind, plen) = (img[at], u16at(at + 2) as usize);
        let (mode, uid, gid) = (u32at(at + 4), u32at(at + 8), u32at(at + 12));
        let (mtime, size, off, rdev) = (u64at(at + 16) as i64 * 1_000_000_000, u64at(at + 24), u64at(at + 32) as usize, u64at(at + 40));
        let path = &img[at + 48..at + 48 + plen];
        let extra = if kind == b'l' || kind == b'h' { size as usize } else { 0 };
        let target = &img[at + 48 + plen..at + 48 + plen + extra];
        at += (48 + plen + extra + 7) & !7;
        let cut = path.iter().rposition(|&b| b == b'/');
        let (dir, name) = match cut {
            Some(c) => (&path[..c], &path[c + 1..]),
            None => (&path[..0], path),
        };
        if last.0 != dir || dir.is_empty() {
            last = (dir.to_vec(), find(dir).ok_or_else(|| format!("no folder for {}", String::from_utf8_lossy(path)))?);
        }
        let d = &last.1;
        let bad = |e: Errno| format!("{}: error {}", String::from_utf8_lossy(path), e.0);
        let node = match kind {
            b'd' => d.create(name, New::Dir, mode, uid, gid).map_err(bad)?,
            b'l' => d.create(name, New::Link(target), mode, uid, gid).map_err(bad)?,
            b'n' => d.create(name, New::Node(mode & S_IFMT, rdev), mode & 0o7777, uid, gid).map_err(bad)?,
            b'h' => {
                let t = find(target).ok_or_else(|| format!("no link target for {}", String::from_utf8_lossy(path)))?;
                d.link(name, &t).map_err(bad)?;
                continue;
            }
            _ => {
                d.ram().unwrap().add_image_file(name, mode, (uid, gid), mtime, (off / PAGE) as u64, size);
                continue;
            }
        };
        let _ = node.set_attr(Attr { mtime: Some(mtime), ..Default::default() });
    }
    let i = image().unwrap();
    println!("program image: {} entries, {} of {} MB in memory", count, i.loaded / 256, i.pages / 256);
    Ok(())
}

/// /dev/image: all of it as one file, to be mapped. Buckets see it that way.
pub struct Whole;
impl Ops for Whole {
    fn size(&self) -> Option<u64> {
        image().map(|i| i.pages * PAGE as u64)
    }
    fn seekable(&self) -> bool {
        true
    }
    fn map(&self, _: &File) -> Res<Option<Spot>> {
        static SPOT: Global<Option<Spot>> = Global::new(None);
        Ok(Some(SPOT.get().get_or_insert_with(|| label(Arc::new(Pages), String::from("/dev/image"))).clone()))
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
struct Pages;
impl Inode for Pages {
    fn stat(&self) -> Stat {
        Stat { mode: S_IFREG | 0o444, nlink: 1, size: Whole.size().unwrap_or(0), ..Default::default() }
    }
    fn page(&self, idx: u64, _write: bool) -> Res<Frame> {
        if idx >= image().map_or(0, |i| i.pages) {
            return Err(EINVAL);
        }
        page(idx).ok_or(EAGAIN)
    }
    fn bring(&self, idx: u64, _write: bool) -> Res<()> {
        bring(idx)
    }
    fn cached_page(&self, idx: u64) -> Option<Frame> {
        page(idx)
    }
}
/// /dev/system: the whole system as the loader's file has it, if all of it is in
/// memory. That is so when it came from a stick; installing means to write it to a disk.
static WHOLE: Var<(usize, usize)> = Var::new((0, 0));
pub struct System;
impl Ops for System {
    fn read(&self, _: &File, buf: &mut Buf, off: u64) -> Res {
        let (at, len) = WHOLE.get();
        let b = unsafe { core::slice::from_raw_parts(crate::arch::phys_to_virt(at) as *const u8, len) };
        buf.put(b.get(off as usize..).unwrap_or(&[]))
    }
    fn size(&self) -> Option<u64> {
        Some(WHOLE.get().1 as u64)
    }
    fn seekable(&self) -> bool {
        true
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
pub fn system() -> Res<Arc<dyn Ops>> {
    if WHOLE.get().1 == 0 { Err(ENXIO) } else { Ok(Arc::new(System)) }
}
