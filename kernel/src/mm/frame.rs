//! Physical memory: a buddy allocator, and counted references to frames.
use super::PAGE;
use crate::arch::{phys_to_virt, PhysAddr};
use crate::sync::Global;
use core::ptr;

const MAX_ORDER: usize = 19; // 1 GB blocks
const HOT: usize = 256;
/// References to what is not the allocator's to give: the kernel, the program
/// image, holes.
const NEVER: u32 = 1 << 31;

#[derive(Clone, Copy)]
struct Info {
    refs: u32,
    free_order: u8, // order + 1 when this frame heads a free block
}
#[repr(C)]
struct Link {
    next: usize,
    prev: usize,
}
struct Alloc {
    info: &'static mut [Info],
    heads: [usize; MAX_ORDER], // physical address of the first free block, 0 = none
    free: usize,
    total: usize,
    hot: [usize; HOT], // recently freed single frames
    nhot: usize,
}
static A: Global<Alloc> = Global::new(Alloc { info: &mut [], heads: [0; MAX_ORDER], free: 0, total: 0, hot: [0; HOT], nhot: 0 });

fn link(pa: usize) -> &'static mut Link {
    unsafe { &mut *(phys_to_virt(pa) as *mut Link) }
}
impl Alloc {
    fn push(&mut self, pa: usize, order: usize) {
        let head = self.heads[order];
        *link(pa) = Link { next: head, prev: 0 };
        if head != 0 {
            link(head).prev = pa;
        }
        self.heads[order] = pa;
        self.info[pa / PAGE].free_order = order as u8 + 1;
    }
    fn unlink(&mut self, pa: usize, order: usize) {
        let Link { next, prev } = *link(pa);
        if prev != 0 {
            link(prev).next = next;
        } else {
            self.heads[order] = next;
        }
        if next != 0 {
            link(next).prev = prev;
        }
        self.info[pa / PAGE].free_order = 0;
    }
    fn alloc(&mut self, order: usize) -> Option<usize> {
        let mut o = order;
        while o < MAX_ORDER && self.heads[o] == 0 {
            o += 1;
        }
        if o >= MAX_ORDER {
            return None;
        }
        let pa = self.heads[o];
        self.unlink(pa, o);
        while o > order {
            o -= 1;
            self.push(pa + (PAGE << o), o);
        }
        self.free -= 1 << order;
        Some(pa)
    }
    fn release(&mut self, mut pa: usize, mut order: usize) {
        self.free += 1 << order;
        while order + 1 < MAX_ORDER {
            let buddy = pa ^ (PAGE << order);
            if buddy / PAGE >= self.info.len() || self.info[buddy / PAGE].free_order != order as u8 + 1 {
                break;
            }
            self.unlink(buddy, order);
            pa = pa.min(buddy);
            order += 1;
        }
        self.push(pa, order);
    }
}

/// Hands all usable memory to the allocator. `ranges` are free physical
/// ranges, already without the kernel and the program image.
pub fn init(ranges: &[(usize, usize)], top: usize) {
    let a = A.get();
    let frames = top.div_ceil(PAGE);
    let need = super::page_up(frames * core::mem::size_of::<Info>());
    // The table of all frames goes into the largest range.
    let big = ranges.iter().copied().max_by_key(|r| r.1.saturating_sub(r.0)).expect("no memory");
    let table = super::page_up(big.0);
    unsafe {
        ptr::write_bytes(phys_to_virt(table) as *mut u8, 0, need);
        a.info = core::slice::from_raw_parts_mut(phys_to_virt(table) as *mut Info, frames);
    }
    for i in a.info.iter_mut() {
        i.refs = NEVER;
    }
    for &(s, e) in ranges {
        add(if s == big.0 { table + need } else { s }, e);
    }
}
/// Gives a further free range to the allocator.
pub fn add(s: usize, e: usize) {
    let a = A.get();
    let mut s = super::page_up(s);
    let e = super::page_down(e);
    while s < e {
        let mut o = (s / PAGE).trailing_zeros().min(MAX_ORDER as u32 - 1) as usize;
        while s + (PAGE << o) > e {
            o -= 1;
        }
        for f in s / PAGE..s / PAGE + (1 << o) {
            a.info[f].refs = 0;
        }
        a.total += 1 << o;
        a.release(s, o);
        s += PAGE << o;
    }
}
/// These pages of the program image belong to a file, and come to the allocator
/// when it is gone.
pub fn lend(pa: PhysAddr, pages: usize) {
    for i in &mut A.get().info[pa / PAGE..pa / PAGE + pages] {
        i.refs = 1;
    }
}
pub fn free_pages() -> usize {
    A.get().free + A.get().nhot
}
pub fn total_pages() -> usize {
    A.get().total
}
/// 2^order frames in a row; not counted.
pub fn alloc_block(order: usize) -> Option<PhysAddr> {
    let a = A.get();
    if order == 0 && a.nhot > 0 {
        a.nhot -= 1;
        return Some(a.hot[a.nhot]);
    }
    let r = a.alloc(order);
    if r.is_none() && a.nhot > 0 {
        while a.nhot > 0 {
            a.nhot -= 1;
            a.release(a.hot[a.nhot], 0);
        }
        return a.alloc(order);
    }
    r
}
pub fn free_block(pa: PhysAddr, order: usize) {
    let a = A.get();
    let i = a.info[pa / PAGE];
    assert!(i.refs == 0 && i.free_order == 0, "frame {:#x} given back wrongly: {:#x} references, order {}", pa, i.refs, i.free_order);
    if order == 0 {
        if a.nhot == HOT {
            for _ in 0..HOT / 2 {
                a.nhot -= 1;
                a.release(a.hot[a.nhot], 0);
            }
        }
        a.hot[a.nhot] = pa;
        a.nhot += 1;
    } else {
        a.release(pa, order);
    }
}

/// One frame of memory with a reference count.
pub struct Frame(PhysAddr);
impl Frame {
    pub fn new() -> Option<Frame> {
        // Keep a reserve so that the kernel's own heap does not run dry.
        if free_pages() < (total_pages() / 256).clamp(1024, 65536) {
            return None;
        }
        let pa = alloc_block(0)?;
        A.get().info[pa / PAGE].refs = 1;
        Some(Frame(pa))
    }
    /// From the reserve, for work that frees memory in the end or must not stop
    /// half way. The caller limits how many there are at a time.
    pub fn spare() -> Frame {
        let pa = alloc_block(0).expect("memory for the kernel");
        A.get().info[pa / PAGE].refs = 1;
        Frame(pa)
    }
    pub fn zeroed() -> Option<Frame> {
        let f = Frame::new()?;
        unsafe { ptr::write_bytes(f.ptr(), 0, PAGE) };
        Some(f)
    }
    pub fn copy_of(pa: PhysAddr) -> Option<Frame> {
        let f = Frame::new()?;
        unsafe { ptr::copy_nonoverlapping(phys_to_virt(pa) as *const u8, f.ptr(), PAGE) };
        Some(f)
    }
    /// A further reference to a frame somebody else holds.
    pub fn share(pa: PhysAddr) -> Frame {
        if let Some(i) = A.get().info.get_mut(pa / PAGE) {
            i.refs += 1;
        }
        Frame(pa)
    }
    #[inline]
    pub fn pa(&self) -> PhysAddr {
        self.0
    }
    #[inline]
    pub fn ptr(&self) -> *mut u8 {
        phys_to_virt(self.0) as *mut u8
    }
    pub fn into_raw(self) -> PhysAddr {
        let pa = self.0;
        core::mem::forget(self);
        pa
    }
    pub unsafe fn from_raw(pa: PhysAddr) -> Frame {
        Frame(pa)
    }
}
/// How many references a frame has.
pub fn refs(pa: PhysAddr) -> u32 {
    A.get().info.get(pa / PAGE).map_or(2, |i| i.refs)
}
impl Clone for Frame {
    fn clone(&self) -> Frame {
        Frame::share(self.0)
    }
}
impl Drop for Frame {
    #[inline]
    fn drop(&mut self) {
        let Some(i) = A.get().info.get_mut(self.0 / PAGE) else { return };
        i.refs -= 1;
        assert!(i.refs != NEVER - 1, "frame {:#x} was not ours to give back", self.0);
        if i.refs == 0 {
            free_block(self.0, 0);
        }
    }
}
