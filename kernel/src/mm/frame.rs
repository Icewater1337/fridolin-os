//! Physical memory: a buddy allocator, counted references to frames, and whose
//! they are: what a cell takes up counts for it, wherever in the kernel that is.
use super::PAGE;
use crate::arch::{phys_to_virt, PhysAddr};
use crate::cell::MOST;
use crate::proc::Thread;
use crate::sched;
use crate::sync::Global;
use core::ptr;

const MAX_ORDER: usize = 19; // 1 GB blocks
const HOT: usize = 256;
/// References to what is not the allocator's to give: the kernel, the program
/// image, holes.
const NEVER: u32 = 1 << 31;
/// In a bucket: the machine below has the memory of this free block, all but its
/// first page, where the links are.
const GIVEN: u8 = 1;

#[derive(Clone, Copy)]
struct Info {
    refs: u32,
    owner: u16,     // the cell that pays for this frame, 0 if none does
    free_order: u8, // order + 1 when this frame heads a free block
    class: u8,      // of a page the heap hands out in pieces, plus 1; GIVEN of a free block
}
/// The same for a page of the heap. Nobody counts references to those.
#[repr(C)]
pub struct Shelf {
    pub pieces: u32,
    pub owner: u16,
    free_order: u8,
    pub class: u8,
}
impl Shelf {
    /// How many pieces are in use, and the first that is not (from 1, 0 is none).
    pub fn used(&self) -> u16 {
        (self.pieces >> 16) as u16
    }
    pub fn first(&self) -> u16 {
        self.pieces as u16
    }
    pub fn set(&mut self, used: u16, first: u16) {
        self.pieces = (used as u32) << 16 | first as u32;
    }
}
pub fn shelf(page: u32) -> &'static mut Shelf {
    unsafe { &mut *(&raw mut A.get().info[page as usize] as *mut Shelf) }
}
/// How many pages the table knows, of whatever kind.
pub fn pages() -> usize {
    A.get().info.len()
}
#[repr(C)]
struct Link {
    next: usize,
    prev: usize,
}
struct Alloc {
    info: &'static mut [Info],
    // Physical address of the first free block, 0 = none. In a bucket there are two
    // lists: what we have, and what the machine below has got back.
    heads: [[usize; MAX_ORDER]; 2],
    had: usize, // free pages in the first list
    free: usize,
    total: usize,
    hot: [usize; HOT], // recently freed single frames
    nhot: usize,
    giving: (usize, usize, usize), // a block that is being given back: where, order, how far
}
static A: Global<Alloc> = Global::new(Alloc { info: &mut [], heads: [[0; MAX_ORDER]; 2], had: 0, free: 0, total: 0, hot: [0; HOT], nhot: 0, giving: (0, 0, 0) });

// ---- who pays ----
/// Pages of each cell, and how many it may have.
static USED: Global<[usize; MOST]> = Global::new([0; MOST]);
static LIMIT: Global<[usize; MOST]> = Global::new([usize::MAX; MOST]);
/// The cell that pays for what the running thread takes now.
#[inline]
pub fn payer() -> u16 {
    sched::try_current().map_or(0, |t| t.pays.get())
}
pub fn used(cell: u16) -> usize {
    USED.get()[cell as usize]
}
pub fn limit(cell: u16) -> usize {
    LIMIT.get()[cell as usize]
}
pub fn set_limit(cell: u16, pages: usize) {
    LIMIT.get()[cell as usize] = pages;
}
/// While this lives the machine pays, not the cell: for what others have use of
/// as well and what goes when memory gets short, and in an interrupt, which only
/// happens to meet the thread that runs.
pub struct NoCharge(Option<(&'static Thread, u16)>);
pub fn no_charge() -> NoCharge {
    NoCharge(sched::try_current().map(|t| (t, t.pays.replace(0))))
}
impl Drop for NoCharge {
    fn drop(&mut self) {
        if let Some((t, cell)) = self.0 {
            t.pays.set(cell);
        }
    }
}
/// So much stays free of what cells may take. Those outside have it for
/// themselves, down to their own reserve, which is for the kernel's heap.
fn floor() -> usize {
    (total_pages() / 32).clamp(2048, 65536)
}
fn reserve() -> usize {
    (total_pages() / 256).clamp(1024, 65536)
}
/// Must something end before the caller may go on? The heap never says no, so
/// this is asked on the way into the kernel and out of it.
#[inline]
pub fn too_much() -> bool {
    let cell = payer();
    if cell == 0 { free_pages() < 2 * reserve() && used(0) < total_pages() / 2 } else { used(cell) > limit(cell) || free_pages() < floor() / 2 }
}
/// Is a cell at its own limit, whatever the machine has?
pub fn full(cell: u16) -> bool {
    used(cell) >= limit(cell)
}
/// Is there memory for a further page?
pub fn enough(cell: u16) -> bool {
    !full(cell) && free_pages() >= if cell == 0 { reserve() } else { floor() }
}
/// 2 MB in one piece, wiped. Each page counts by itself from now on.
#[cfg(target_arch = "x86_64")]
pub fn large() -> Option<PhysAddr> {
    const N: usize = 512;
    let cell = payer();
    if used(cell) + N > limit(cell) || free_pages() < N + if cell == 0 { reserve() } else { floor() } {
        return None;
    }
    let pa = alloc_block(9)?;
    A.get().info[pa / PAGE..][..N].iter_mut().for_each(|i| i.refs = 1);
    unsafe { ptr::write_bytes(phys_to_virt(pa) as *mut u8, 0, N * PAGE) };
    Some(pa)
}
/// The machine as the caller sees it: all of its memory, and what is free.
pub fn seen() -> (usize, usize) {
    match crate::cell::here() {
        0 => (total_pages(), free_pages()),
        c => (limit(c).min(total_pages()), limit(c).saturating_sub(used(c)).min(free_pages())),
    }
}
/// Files in memory leave a part of a cell's share to its programs. How much
/// they may take, and how much of that is left.
pub fn for_files() -> (usize, usize) {
    let (all, free) = seen();
    let keep = if crate::cell::here() == 0 { 0 } else { all / 8 };
    (all - keep, free.saturating_sub(keep))
}
/// This frame is of use to all now, no matter who got it.
pub fn disown(pa: PhysAddr) {
    let i = &mut A.get().info[pa / PAGE];
    if i.owner != 0 {
        USED.get()[i.owner as usize] -= 1;
        USED.get()[0] += 1;
        i.owner = 0;
    }
}
/// What cells that are gone left behind belongs to nobody. Slow: looks at all of
/// the memory.
pub fn sweep(gone: impl Fn(u16) -> bool) {
    let a = A.get();
    for page in 1..a.info.len() {
        let i = a.info[page];
        if i.owner == 0 || !gone(i.owner) {
            continue;
        }
        if i.class != 0 {
            disown_shelf(page as u32);
        } else {
            disown(page * PAGE);
        }
    }
}
/// The same for a page the heap hands out in pieces.
pub fn disown_shelf(page: u32) {
    super::heap::disown(page, || disown(page as usize * PAGE));
}

fn link(pa: usize) -> &'static mut Link {
    unsafe { &mut *(phys_to_virt(pa) as *mut Link) }
}
impl Alloc {
    fn push(&mut self, pa: usize, order: usize, given: u8) {
        let first = &mut self.heads[given as usize][order];
        let head = core::mem::replace(first, pa);
        *link(pa) = Link { next: head, prev: 0 };
        if head != 0 {
            link(head).prev = pa;
        }
        if given == 0 {
            self.had += 1 << order;
        }
        let i = &mut self.info[pa / PAGE];
        (i.free_order, i.class) = (order as u8 + 1, given);
    }
    /// Says whether it was given back.
    fn unlink(&mut self, pa: usize, order: usize) -> u8 {
        let i = &mut self.info[pa / PAGE];
        i.free_order = 0;
        let given = core::mem::take(&mut i.class);
        let Link { next, prev } = *link(pa);
        if prev != 0 {
            link(prev).next = next;
        } else {
            self.heads[given as usize][order] = next;
        }
        if next != 0 {
            link(next).prev = prev;
        }
        if given == 0 {
            self.had -= 1 << order;
        }
        if self.giving.0 == pa {
            self.giving.0 = 0;
        }
        given
    }
    fn alloc(&mut self, order: usize) -> Option<usize> {
        let (pa, mut o) = self.heads.iter().find_map(|l| (order..MAX_ORDER).find(|o| l[*o] != 0).map(|o| (l[o], o)))?;
        let given = self.unlink(pa, o);
        while o > order {
            o -= 1;
            self.push(pa + (PAGE << o), o, given);
        }
        self.free -= 1 << order;
        Some(pa)
    }
    fn release(&mut self, mut pa: usize, mut order: usize, mut given: u8) {
        self.free += 1 << order;
        while order + 1 < MAX_ORDER {
            let buddy = pa ^ (PAGE << order);
            if buddy / PAGE >= self.info.len() || self.info[buddy / PAGE].free_order != order as u8 + 1 {
                break;
            }
            given &= self.unlink(buddy, order);
            pa = pa.min(buddy);
            order += 1;
        }
        self.push(pa, order, given);
    }
}
/// In a bucket: memory that nobody here needs goes back to the machine below, but
/// for some that will be wanted soon. In steps, so that nobody waits long for the
/// lock. Says when to come again.
#[cfg(target_arch = "x86_64")]
pub fn give_back(give: impl Fn(PhysAddr, usize)) -> u64 {
    const LEAST: usize = 4;
    const STEP: usize = 64 << 20;
    let a = A.get();
    while a.nhot > HOT / 4 {
        a.nhot -= 1;
        a.release(a.hot[a.nhot], 0, 0);
    }
    let mut left = STEP;
    for _ in 0..512 {
        if left == 0 {
            break;
        }
        if a.giving.0 == 0 {
            let Some(o) = (LEAST..MAX_ORDER).rev().find(|o| a.heads[0][*o] != 0) else { return 1_000_000_000 };
            if a.had < a.total / 32 {
                return 1_000_000_000;
            }
            a.giving = (a.heads[0][o], o, PAGE);
        }
        let (b, o, at) = a.giving;
        let n = left.min((PAGE << o) - at);
        give(b + at, n);
        left -= n;
        a.giving.2 = at + n;
        if at + n == PAGE << o {
            a.unlink(b, o);
            a.push(b, o, GIVEN);
        }
    }
    20_000_000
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
        a.release(s, o, if crate::arch::inside() { GIVEN } else { 0 });
        s += PAGE << o;
    }
}
pub fn free_pages() -> usize {
    A.get().free + A.get().nhot
}
pub fn total_pages() -> usize {
    A.get().total
}
/// 2^order frames in a row, without counted references.
pub fn alloc_block(order: usize) -> Option<PhysAddr> {
    let pa = take(order)?;
    let cell = payer();
    USED.get()[cell as usize] += 1 << order;
    if cell != 0 {
        A.get().info[pa / PAGE..][..1 << order].iter_mut().for_each(|i| i.owner = cell);
    }
    Some(pa)
}
fn take(order: usize) -> Option<PhysAddr> {
    let a = A.get();
    if order == 0 && a.nhot > 0 {
        a.nhot -= 1;
        return Some(a.hot[a.nhot]);
    }
    let r = a.alloc(order);
    if r.is_none() && a.nhot > 0 {
        while a.nhot > 0 {
            a.nhot -= 1;
            a.release(a.hot[a.nhot], 0, 0);
        }
        return a.alloc(order);
    }
    r
}
pub fn free_block(pa: PhysAddr, order: usize) {
    let a = A.get();
    let i = a.info[pa / PAGE];
    assert!(i.refs == 0 && i.free_order == 0, "frame {:#x} given back wrongly: {:#x} references, order {}", pa, i.refs, i.free_order);
    USED.get()[i.owner as usize] -= 1 << order;
    if i.owner != 0 {
        a.info[pa / PAGE..][..1 << order].iter_mut().for_each(|i| i.owner = 0);
    }
    if order == 0 {
        if a.nhot == HOT {
            for _ in 0..HOT / 2 {
                a.nhot -= 1;
                a.release(a.hot[a.nhot], 0, 0);
            }
        }
        a.hot[a.nhot] = pa;
        a.nhot += 1;
    } else {
        a.release(pa, order, 0);
    }
}

/// One frame of memory with a reference count.
pub struct Frame(PhysAddr);
impl Frame {
    pub fn new() -> Option<Frame> {
        // Keep a reserve so that the kernel's own heap does not run dry, and for
        // those outside of cells a larger one.
        if !enough(payer()) {
            return None;
        }
        let pa = alloc_block(0)?;
        A.get().info[pa / PAGE].refs = 1;
        Some(Frame(pa))
    }
    /// From the reserve, for work that frees memory in the end or must not stop
    /// half way. The caller limits how many there are at a time.
    pub fn spare() -> Frame {
        Frame::if_spare().expect("memory for the kernel")
    }
    pub fn if_spare() -> Option<Frame> {
        let _all = no_charge();
        let pa = alloc_block(0)?;
        A.get().info[pa / PAGE].refs = 1;
        Some(Frame(pa))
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
