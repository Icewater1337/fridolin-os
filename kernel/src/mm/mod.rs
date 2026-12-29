//! Memory: page frames, the kernel's heap, page tables, and the address
//! spaces of programs.
pub mod frame;
pub mod heap;
pub mod pagetable;
pub mod patch;
pub mod space;
pub mod user;

pub const PAGE: usize = 4096;
pub fn page_down(a: usize) -> usize {
    a & !(PAGE - 1)
}
/// Rounds up; saturates instead of wrapping.
pub fn page_up(a: usize) -> usize {
    a.checked_add(PAGE - 1).map(page_down).unwrap_or(usize::MAX & !(PAGE - 1))
}
