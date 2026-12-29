//! The kernel's heap: fixed sizes up to 2 KB, many to a page, larger pieces as
//! whole blocks of frames.
//!
//! A page holds pieces of one size and of one cell only. So what the kernel
//! keeps for a cell can be counted by its pages, and small pieces need no word
//! about whose they are. What a page is used for stands in the table of frames
//! (`frame::Shelf`); the free pieces themselves hold the rest.
use super::{frame, patch, PAGE};
use crate::arch::{phys_to_virt, virt_to_phys};
use crate::cell::MOST;
use crate::sync::Global;
use alloc::{format, string::String};
use core::alloc::{GlobalAlloc, Layout};

const CLASSES: [usize; 11] = [16, 32, 48, 64, 96, 128, 192, 256, 512, 1024, 2048];
struct Heap;
/// The first page with a free piece, by its frame's number; 0 is none.
static FIRST: Global<[[u32; CLASSES.len()]; MOST]> = Global::new([[0; CLASSES.len()]; MOST]);
/// Bytes of all pages the heap has, also of what is free in them.
pub static USED: Global<usize> = Global::new(0);

#[global_allocator]
static HEAP: Heap = Heap;

fn class(l: &Layout) -> Option<usize> {
    let need = l.size().max(l.align());
    CLASSES.iter().position(|&c| c >= need && c % l.align() == 0)
}
fn order(l: &Layout) -> usize {
    l.size().max(l.align()).div_ceil(PAGE).next_power_of_two().trailing_zeros() as usize
}
/// 2^order pages in a row for the kernel, if need be put together.
pub fn block(order: usize) -> Option<usize> {
    frame::alloc_block(order).map(phys_to_virt).or_else(|| patch::alloc(order))
}
pub fn free_block(va: usize, order: usize) {
    if patch::holds(va) {
        patch::free(va, order);
    } else {
        frame::free_block(virt_to_phys(va), order);
    }
}

/// What stands in a free piece. That the page is the next one or the one before
/// in its list only the page's first free piece knows.
#[repr(C)]
struct Free {
    piece: u16, // the next free one in this page, counted from 1; 0 is none
    next: u32,
    prev: u32,
}
fn piece(page: u32, class: usize, n: u16) -> &'static mut Free {
    unsafe { &mut *((phys_to_virt(page as usize * PAGE) + (n as usize - 1) * CLASSES[class]) as *mut Free) }
}
/// The first free piece of a page that has one.
fn top(page: u32) -> &'static mut Free {
    let s = frame::shelf(page);
    piece(page, s.class as usize - 1, s.first())
}
/// Puts a page with free pieces at the front of its list.
fn push(page: u32) {
    let s = frame::shelf(page);
    let head = &mut FIRST.get()[s.owner as usize][s.class as usize - 1];
    let t = top(page);
    (t.next, t.prev) = (*head, 0);
    if *head != 0 {
        top(*head).prev = page;
    }
    *head = page;
}
fn unlink(page: u32) {
    let s = frame::shelf(page);
    let Free { next, prev, .. } = *top(page);
    if prev != 0 {
        top(prev).next = next;
    } else {
        FIRST.get()[s.owner as usize][s.class as usize - 1] = next;
    }
    if next != 0 {
        top(next).prev = prev;
    }
}
fn give_back(page: u32) {
    let s = frame::shelf(page);
    (s.class, s.pieces) = (0, 0);
    *USED.get() -= PAGE;
    frame::free_block(page as usize * PAGE, 0);
}
/// A cell is over. Things it made may outlive it, such as names of files: the
/// pages with room next to them go to those outside, who fill them again, or
/// they would stay for a few pieces each. Not more than some at a time, the rest
/// follow with `dealloc`. True if none is left.
pub fn pass_on(cell: u16) -> bool {
    let mut n = 0;
    for c in 0..CLASSES.len() {
        loop {
            let page = FIRST.get()[cell as usize][c];
            if page == 0 {
                break;
            }
            if n == 4096 {
                return false;
            }
            n += 1;
            if frame::shelf(page).used() == 0 {
                unlink(page);
                give_back(page);
            } else {
                frame::disown_shelf(page);
            }
        }
    }
    true
}
/// /proc/slabinfo, for those outside: what the heap holds, by size of the pieces.
/// Slow: looks at all of the memory.
pub fn table() -> String {
    let mut all = [[0usize; 3]; CLASSES.len()];
    for page in 1..frame::pages() as u32 {
        let s = frame::shelf(page);
        if s.class != 0 {
            let a = &mut all[s.class as usize - 1];
            a[0] += s.used() as usize;
            a[1] += 1;
            a[2] += (s.owner != 0) as usize;
        }
    }
    let mut s = String::from("size   in use    pages  of cells\n");
    let mut small = 0;
    for (c, [used, pages, cells]) in all.iter().enumerate() {
        s += &format!("{:>4} {:>8} {:>8} {:>9}\n", CLASSES[c], used, pages, cells);
        small += pages;
    }
    s + &format!("larger pieces: {} pages\n", (*USED.get() / PAGE).saturating_sub(small))
}
/// From now on a page of pieces belongs to nobody. The table of frames is told
/// by the caller, with `mark`, between the two lists.
pub fn disown(page: u32, mark: impl FnOnce()) {
    let s = frame::shelf(page);
    let listed = s.first() != 0;
    if listed {
        unlink(page);
    }
    mark();
    if listed {
        push(page);
    }
}

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let Some(c) = class(&l) else {
            let o = order(&l);
            let Some(va) = block(o) else { return core::ptr::null_mut() };
            *USED.get() += PAGE << o;
            return va as *mut u8;
        };
        let mut page = FIRST.get()[frame::payer() as usize][c];
        if page == 0 {
            let Some(pa) = frame::alloc_block(0) else { return core::ptr::null_mut() };
            page = (pa / PAGE) as u32;
            *USED.get() += PAGE;
            let n = (PAGE / CLASSES[c]) as u16;
            for i in 1..=n {
                *piece(page, c, i) = Free { piece: if i < n { i + 1 } else { 0 }, next: 0, prev: 0 };
            }
            let s = frame::shelf(page);
            s.class = c as u8 + 1;
            s.set(0, 1);
            push(page);
        }
        let s = frame::shelf(page);
        let n = s.first();
        let p = piece(page, c, n);
        if p.piece == 0 {
            unlink(page); // that was its last one
        } else {
            let t = piece(page, c, p.piece);
            (t.next, t.prev) = (p.next, p.prev);
        }
        s.set(s.used() + 1, p.piece);
        p as *mut Free as *mut u8
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let Some(c) = class(&l) else {
            let o = order(&l);
            *USED.get() -= PAGE << o;
            return free_block(p as usize, o);
        };
        let page = (virt_to_phys(p as usize & !(PAGE - 1)) / PAGE) as u32;
        let s = frame::shelf(page);
        if s.class as usize != c + 1 || s.used() == 0 {
            let near = unsafe { core::slice::from_raw_parts((p as usize & !15) as *const u64, 4) };
            panic!("a piece at {:p} of {} bytes given back wrongly: its page has size {}, {} in use, owner {}; in it {:x?}", p, l.size(), s.class, s.used(), s.owner, near);
        }
        if s.owner != 0 && !crate::cell::exists(s.owner) {
            frame::disown_shelf(page);
        }
        let n = ((p as usize % PAGE) / CLASSES[c]) as u16 + 1;
        let first = s.first();
        let (next, prev) = if first == 0 { (0, 0) } else { (top(page).next, top(page).prev) };
        *piece(page, c, n) = Free { piece: first, next, prev };
        s.set(s.used() - 1, n);
        if first == 0 {
            push(page);
        } else if s.used() == 0 && (next != 0 || prev != 0) {
            // Empty, and not the only one with room.
            unlink(page);
            give_back(page);
        }
    }
}
