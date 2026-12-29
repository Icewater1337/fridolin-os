//! Memory for the kernel in a row, put together from single frames. After a
//! long time free memory is full of holes: plenty of it, but no large piece.
//! Then this gives one at an address of its own, by the kernel's page tables.
//!
//! Addresses are given out one after the other and used again only when the end
//! is reached. So what a processor still remembers of an old piece does no harm
//! until then, and it has to forget only once in a while.
use super::{frame, pagetable, PAGE};
use crate::arch::{self, pte};
use crate::sync::Var;

const START: usize = 0xffff_c000_0000_0000;
const SIZE: usize = 4 << 30;
static NEXT: Var<usize> = Var::new(0);
/// Pages in use here.
pub static USED: Var<usize> = Var::new(0);

/// Before the first program: its tables share only what is there by then.
pub fn init() {
    entry(START).expect("memory for page tables");
}
fn entry(va: usize) -> Option<&'static mut u64> {
    pagetable::entry_in(arch::kernel_tables(), va)
}
pub fn holds(va: usize) -> bool {
    (START..START + SIZE).contains(&va)
}
pub fn alloc(order: usize) -> Option<usize> {
    let len = PAGE << order;
    // With so little left, the kernel needs single frames more urgently.
    if arch::kernel_tables() == 0 || len > SIZE / 4 || frame::free_pages() < (1 << order) + 64 {
        return None;
    }
    let mut at = NEXT.get();
    let mut tried = 0;
    'place: loop {
        at = at.next_multiple_of(len);
        if at >= SIZE {
            at = 0;
            arch::forget_all();
        }
        if tried > 2 * SIZE {
            return None;
        }
        for va in (START + at..START + at + len).step_by(PAGE) {
            if *entry(va)? != 0 {
                at += len;
                tried += len;
                continue 'place;
            }
        }
        break;
    }
    NEXT.set(at + len);
    for va in (START + at..START + at + len).step_by(PAGE) {
        let pa = frame::alloc_block(0).expect("counted before");
        *entry(va)? = pte::kernel(pa, pte::Kernel::Data, false);
    }
    arch::tlb_added();
    USED.set(USED.get() + (1 << order));
    Some(START + at)
}
pub fn free(va: usize, order: usize) {
    for va in (va..va + (PAGE << order)).step_by(PAGE) {
        let e = entry(va).expect("a piece in use has its tables");
        let pa = pte::addr(core::mem::take(e));
        frame::free_block(pa, 0);
    }
    USED.set(USED.get() - (1 << order));
}
