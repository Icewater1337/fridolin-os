//! Page tables. Both processors use four levels of 512 entries with 4 KB
//! pages, so the walk is shared; `arch::pte` knows the bits of an entry.
use super::{frame, PAGE};
use crate::arch::{phys_to_virt, pte, PhysAddr};

pub struct PageTable {
    pub root: PhysAddr,
}
fn table(pa: PhysAddr) -> &'static mut [u64; 512] {
    unsafe { &mut *(phys_to_virt(pa) as *mut [u64; 512]) }
}
fn new_table() -> Option<PhysAddr> {
    let pa = frame::alloc_block(0)?;
    table(pa).fill(0);
    Some(pa)
}
#[inline]
fn index(va: usize, level: usize) -> usize {
    (va >> (12 + 9 * level)) & 511
}
pub fn entry_in(root: PhysAddr, va: usize) -> Option<&'static mut u64> {
    let mut t = root;
    for level in (1..4).rev() {
        let e = &mut table(t)[index(va, level)];
        if !pte::is_table(*e) {
            *e = pte::table(new_table()?);
        }
        t = pte::addr(*e);
    }
    Some(&mut table(t)[index(va, 0)])
}
impl PageTable {
    /// An empty table for a program; the kernel's half is shared.
    pub fn new() -> Option<PageTable> {
        let root = new_table()?;
        crate::arch::share_kernel_half(table(root));
        Some(PageTable { root })
    }
    /// One without the kernel, for a virtual machine. Its entries own nothing.
    #[cfg(target_arch = "x86_64")]
    pub fn empty() -> Option<PageTable> {
        new_table().map(|root| PageTable { root })
    }
    /// The entry for `va`, if the tables down to it exist.
    pub fn find(&self, va: usize) -> Option<&'static mut u64> {
        let mut t = self.root;
        for level in (1..4).rev() {
            let e = table(t)[index(va, level)];
            if !pte::is_table(e) {
                return None;
            }
            t = pte::addr(e);
        }
        Some(&mut table(t)[index(va, 0)])
    }
    /// The entry for `va`; builds missing tables.
    pub fn entry(&self, va: usize) -> Option<&'static mut u64> {
        entry_in(self.root, va)
    }
    /// The entry for the 2 MB around `va`: a table, one large page, or nothing yet.
    pub fn large(&self, va: usize) -> Option<&'static mut u64> {
        let mut t = self.root;
        for level in [3, 2] {
            let e = &mut table(t)[index(va, level)];
            if !pte::is_table(*e) {
                *e = pte::table(new_table()?);
            }
            t = pte::addr(*e);
        }
        Some(&mut table(t)[index(va, 1)])
    }
    /// Calls `f` for every used entry in the range, skipping empty tables. A large page
    /// that lies in it only in part counts too.
    pub fn each(&self, start: usize, end: usize, mut f: impl FnMut(usize, &mut u64)) {
        self.walk(start, end, |va, e| {
            f(va, e);
            true
        });
    }
    /// How far one gets from `start` with so many used entries.
    pub fn reach(&self, start: usize, end: usize, most: usize) -> usize {
        let mut n = 0;
        self.walk(start, end, |_, _| {
            n += 1;
            n <= most
        })
    }
    /// The same while `f` says true. Returns where it stopped.
    fn walk(&self, start: usize, end: usize, mut f: impl FnMut(usize, &mut u64) -> bool) -> usize {
        let mut va = start;
        'next: while va < end {
            let mut t = self.root;
            for level in (1..4).rev() {
                let e = &mut table(t)[index(va, level)];
                if !pte::is_table(*e) {
                    let span = PAGE << (9 * level);
                    va &= !(span - 1);
                    if *e != 0 && !f(va, e) {
                        return va;
                    }
                    va += span;
                    continue 'next;
                }
                t = pte::addr(*e);
            }
            let t = table(t);
            let mut i = index(va, 0);
            while i < 512 && va < end {
                if t[i] != 0 && !f(va, &mut t[i]) {
                    return va;
                }
                i += 1;
                va += PAGE;
            }
        }
        end
    }
    /// Maps kernel memory with 2 MB pages where possible.
    pub fn map_kernel(&self, mut va: usize, mut pa: PhysAddr, mut len: usize, prot: pte::Kernel) {
        const BIG: usize = PAGE << 9;
        while len > 0 {
            if va % BIG == 0 && pa % BIG == 0 && len >= BIG {
                *self.large(va).expect("memory for page tables") = pte::kernel(pa, prot, true);
                va += BIG;
                pa += BIG;
                len -= BIG;
            } else {
                *self.entry(va).expect("memory for page tables") = pte::kernel(pa, prot, false);
                va += PAGE;
                pa += PAGE;
                len -= len.min(PAGE);
            }
        }
    }
}
impl Drop for PageTable {
    /// Frees the tables of the program's half. The pages themselves are gone
    /// already: the address space unmaps them first.
    fn drop(&mut self) {
        fn free(t: PhysAddr, level: usize, entries: usize) {
            if level > 0 {
                for i in 0..entries {
                    let e = table(t)[i];
                    if pte::is_table(e) {
                        free(pte::addr(e), level - 1, 512);
                    }
                }
            }
            frame::free_block(t, 0);
        }
        free(self.root, 3, crate::arch::USER_ROOT_ENTRIES);
    }
}
