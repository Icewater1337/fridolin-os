//! Everything that depends on the processor lives in one folder each. Both
//! provide the same names, which the rest of the kernel uses through here.
#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use x86_64::*;
#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "aarch64")]
pub use aarch64::*;

pub type PhysAddr = usize;
/// End of the part of the address space that belongs to programs.
pub const USER_TOP: usize = 0x7fff_ffff_f000;
