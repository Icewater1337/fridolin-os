//! The bits of a page table entry.
use super::PhysAddr;
use crate::mm::space::X;

const P: u64 = 1;
const RW: u64 = 2;
const US: u64 = 4;
const AD: u64 = 0x60;
const BIG: u64 = 0x80;
const UNCACHED: u64 = 0x18;
const G: u64 = 0x100;
const HIDDEN: u64 = 0x200; // in use, but the program may not touch it
pub const NX: u64 = 1 << 63;
const ADDR: u64 = 0x000f_ffff_ffff_f000;

#[derive(Clone, Copy, PartialEq)]
pub enum Kernel {
    Code,
    Const,
    Data,
    Device,
    Picture,
}
#[inline]
pub fn present(e: u64) -> bool {
    e & (P | HIDDEN) != 0
}
#[inline]
pub fn addr(e: u64) -> PhysAddr {
    (e & ADDR) as usize
}
#[inline]
pub fn writable(e: u64) -> bool {
    e & RW != 0
}
#[inline]
pub fn user(pa: PhysAddr, prot: u8, write: bool) -> u64 {
    let pa = pa as u64;
    if prot == 0 {
        return pa | HIDDEN;
    }
    pa | P | US | AD | if write && prot & 2 != 0 { RW } else { 0 } | if prot & X == 0 { NX } else { 0 }
}
#[inline]
pub fn table(pa: PhysAddr) -> u64 {
    pa as u64 | P | RW | US | 0x20
}
#[inline]
pub fn is_table(e: u64) -> bool {
    e & P != 0 && e & BIG == 0
}
/// The same entry for 2 MB.
pub fn large(e: u64) -> u64 {
    e | BIG
}
pub fn is_large(e: u64) -> bool {
    e & (P | BIG) == P | BIG
}
pub fn kernel(pa: PhysAddr, k: Kernel, big: bool) -> u64 {
    pa as u64
        | P
        | AD
        | G
        | if big { BIG } else { 0 }
        | match k {
            Kernel::Code => 0,
            Kernel::Const => NX,
            Kernel::Data => NX | RW,
            Kernel::Device => NX | RW | UNCACHED,
            // The fifth kind of memory in the table that features() sets: writes are
            // collected. Only in large pages, where the bit for that is this one.
            Kernel::Picture => NX | RW | 1 << 12,
        }
}
