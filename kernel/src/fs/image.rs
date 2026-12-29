//! Reads the program image that `tools/mkimage` writes. Layout, all numbers
//! little-endian: "FOSIMG1\0", count u64, then per entry
//!   kind u8, pad u8, path length u16, mode u32, uid u32, gid u32,
//!   mtime i64 (seconds), size u64, offset u64, device u64, path bytes, and
//!   for links their target (size bytes); padded to 8 bytes.
//! File contents start on page borders and are padded with zeros.
use super::file::{File, Ops};
use super::ram::Ram;
use super::*;
use crate::arch::virt_to_phys;
use crate::mm::{frame::Frame, PAGE};
use crate::sync::Var;

/// Where it is: address and length.
static AT: Var<(usize, usize)> = Var::new((0, 0));

pub fn load(root: &Arc<Ram>, img: &'static [u8]) -> Result<(), alloc::string::String> {
    if img.len() < 16 || &img[..8] != b"FOSIMG1\0" {
        return Err(format!("not found ({} bytes)", img.len()));
    }
    AT.set((virt_to_phys(img.as_ptr() as usize), img.len()));
    let u16at = |o: usize| u16::from_le_bytes(img[o..o + 2].try_into().unwrap());
    let u32at = |o: usize| u32::from_le_bytes(img[o..o + 4].try_into().unwrap());
    let u64at = |o: usize| u64::from_le_bytes(img[o..o + 8].try_into().unwrap());
    let count = u64at(8);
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
            last = (dir.to_vec(), find(dir).ok_or_else(|| format!("no folder for {}", alloc::string::String::from_utf8_lossy(path)))?);
        }
        let d = &last.1;
        let bad = |e: Errno| format!("{}: error {}", alloc::string::String::from_utf8_lossy(path), e.0);
        let node = match kind {
            b'd' => d.create(name, New::Dir, mode, uid, gid).map_err(bad)?,
            b'l' => d.create(name, New::Link(target), mode, uid, gid).map_err(bad)?,
            b'n' => d.create(name, New::Node(mode & S_IFMT, rdev), mode & 0o7777, uid, gid).map_err(bad)?,
            b'h' => {
                let t = find(target).ok_or_else(|| format!("no link target for {}", alloc::string::String::from_utf8_lossy(path)))?;
                d.link(name, &t).map_err(bad)?;
                continue;
            }
            _ => {
                let pa = virt_to_phys(img.as_ptr() as usize + off);
                d.ram().unwrap().add_image_file(name, mode, (uid, gid), mtime, pa, size);
                continue;
            }
        };
        let _ = node.set_attr(Attr { mtime: Some(mtime), ..Default::default() });
    }
    println!("program image: {} entries", count);
    Ok(())
}

/// /dev/image: all of it as one file, to be mapped. Buckets see it that way.
pub struct Whole;
impl Ops for Whole {
    fn size(&self) -> Option<u64> {
        Some(AT.get().1 as u64)
    }
    fn seekable(&self) -> bool {
        true
    }
    fn map(&self, _: &File) -> Res<Option<Spot>> {
        static SPOT: crate::sync::Global<Option<Spot>> = crate::sync::Global::new(None);
        Ok(Some(SPOT.get().get_or_insert_with(|| label(Arc::new(Pages), alloc::string::String::from("/dev/image"))).clone()))
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
struct Pages;
impl Inode for Pages {
    fn stat(&self) -> Stat {
        Stat { mode: S_IFREG | 0o444, nlink: 1, size: AT.get().1 as u64, ..Default::default() }
    }
    fn page(&self, idx: u64, _write: bool) -> Res<Frame> {
        self.cached_page(idx).ok_or(EINVAL)
    }
    fn cached_page(&self, idx: u64) -> Option<Frame> {
        let (at, len) = AT.get();
        (idx < len.div_ceil(PAGE) as u64).then(|| Frame::share(at + idx as usize * PAGE))
    }
}
