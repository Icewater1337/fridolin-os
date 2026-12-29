//! The kernel's heap: fixed sizes up to 2 KB from shared pages, larger pieces
//! as whole blocks of frames.
use super::{frame, patch, PAGE};
use crate::arch::{phys_to_virt, virt_to_phys};
use crate::sync::Global;
use core::alloc::{GlobalAlloc, Layout};

const CLASSES: [usize; 11] = [16, 32, 48, 64, 96, 128, 192, 256, 512, 1024, 2048];
struct Heap;
static FREE: Global<[usize; CLASSES.len()]> = Global::new([0; CLASSES.len()]);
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
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if let Some(c) = class(&l) {
            let head = &mut FREE.get()[c];
            if *head == 0 {
                let Some(pa) = frame::alloc_block(0) else { return core::ptr::null_mut() };
                let size = CLASSES[c];
                let base = phys_to_virt(pa);
                for i in (0..PAGE / size).rev() {
                    *((base + i * size) as *mut usize) = *head;
                    *head = base + i * size;
                }
            }
            let p = *head;
            *head = *(p as *const usize);
            *USED.get() += CLASSES[c];
            p as *mut u8
        } else {
            let o = order(&l);
            let Some(va) = block(o) else { return core::ptr::null_mut() };
            *USED.get() += PAGE << o;
            va as *mut u8
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if let Some(c) = class(&l) {
            let head = &mut FREE.get()[c];
            *(p as *mut usize) = *head;
            *head = p as usize;
            *USED.get() -= CLASSES[c];
        } else {
            let o = order(&l);
            *USED.get() -= PAGE << o;
            free_block(p as usize, o);
        }
    }
}
