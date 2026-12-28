//! The bits of a page table entry.
use super::PhysAddr;
use crate::mm::space::X;

const VALID: u64 = 1;
const PAGE: u64 = 3; // also: pointer to the next table
const DEVICE: u64 = 1 << 2;
const EL0: u64 = 1 << 6;
const RO: u64 = 1 << 7;
const SHARED: u64 = 3 << 8;
const USED: u64 = 1 << 10;
const NG: u64 = 1 << 11; // belongs to one address space
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;
const HIDDEN: u64 = 1 << 55; // in use, but the program may not touch it
const ADDR: u64 = 0x0000_ffff_ffff_f000;

#[derive(Clone, Copy, PartialEq)]
pub enum Kernel {
    Code,
    Const,
    Data,
    Device,
}
#[inline]
pub fn present(e: u64) -> bool {
    e & (VALID | HIDDEN) != 0
}
#[inline]
pub fn addr(e: u64) -> PhysAddr {
    (e & ADDR) as usize
}
#[inline]
pub fn writable(e: u64) -> bool {
    e & VALID != 0 && e & RO == 0
}
#[inline]
pub fn user(pa: PhysAddr, prot: u8, write: bool) -> u64 {
    let pa = pa as u64;
    if prot == 0 {
        return pa | HIDDEN;
    }
    pa | PAGE | EL0 | SHARED | USED | NG | PXN | if write && prot & 2 != 0 { 0 } else { RO } | if prot & X == 0 { UXN } else { 0 }
}
/// The table itself must be seen empty before anything points to it.
#[inline]
pub fn table(pa: PhysAddr) -> u64 {
    super::barrier();
    pa as u64 | PAGE
}
#[inline]
pub fn is_table(e: u64) -> bool {
    e & 3 == PAGE
}
pub fn kernel(pa: PhysAddr, k: Kernel, big: bool) -> u64 {
    pa as u64
        | if big { VALID } else { PAGE }
        | SHARED
        | USED
        | UXN
        | match k {
            Kernel::Code => RO,
            Kernel::Const => RO | PXN,
            Kernel::Data => PXN,
            Kernel::Device => PXN | DEVICE,
        }
}
