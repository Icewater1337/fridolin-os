//! This kernel in a bucket: a virtual machine that the same kernel, one floor
//! below, makes (`bucket.rs`). There is no hardware to imitate here. What a
//! machine has to have is asked for by calls, with numbers in registers:
//!
//!   rax what, rbx rcx rdx for what; the answer comes in rax.
//!
//! The kernel below answers the first few itself. The others go to the program
//! that keeps the bucket (`init/machine.go`).
use super::*;
use crate::time::Alarm;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Its name, where processors tell whose machine it is.
pub const NAME: [u32; 3] = [u32::from_le_bytes(*b"frid"), u32::from_le_bytes(*b"olin"), u32::from_le_bytes(*b"OS b")];
pub const GIVE_BACK: u64 = 1; // address, length: this memory is not needed now
pub const YIELD: u64 = 2; // others may go first
pub const READ: u64 = 16; // address, size: a register of a device
pub const WRITE: u64 = 17; // address, size, value
pub const SAY: u64 = 18; // address, length: for the console
pub const TIME: u64 = 19; // nanoseconds since 1970
pub const OFF: u64 = 20; // the result; the end of this machine

static IN: Var<bool> = Var::new(false);
#[inline]
pub fn inside() -> bool {
    IN.get()
}
pub fn find() {
    IN.set(cpuid(0x4000_0000, 0)[1..] == NAME);
}
/// The speed of the processor's clock, and how many processors there are.
pub fn facts() -> (u64, u32) {
    let [_, low, high, n] = cpuid(0x4000_0001, 0);
    ((high as u64) << 32 | low as u64, n)
}
pub fn call(what: u64, a: u64, b: u64, c: u64) -> u64 {
    let answer;
    unsafe {
        // rbx belongs to the compiler.
        asm!("xchg {a}, rbx", "vmmcall", "xchg {a}, rbx", a = inout(reg) a => _, inout("rax") what => answer, in("rcx") b, in("rdx") c, options(nostack));
    }
    answer
}

/// This processor waits for another one, which may not be running at all. So it lets
/// others go first now and then, but stays four times as long as going costs: where
/// several hypervisors are below each other that is a fifth of a millisecond, and who
/// is always away gets no lock. `since` is when it began to wait, or 0.
pub fn give_way(since: &mut u64) {
    static COST: AtomicU64 = AtomicU64::new(250_000); // the least so far
    if !inside() {
        return;
    }
    let t = now();
    if *since == 0 {
        *since = t;
    } else if t.saturating_sub(*since) > (4 * COST.load(Relaxed)).max(20_000) {
        call(YIELD, 0, 0, 0);
        *since = now();
        COST.fetch_min(since.saturating_sub(t), Relaxed);
    }
}

/// What is said, line by line.
static LINE: Global<([u8; 256], usize)> = Global::new(([0; 256], 0));
pub fn put(b: u8) {
    let l = LINE.get();
    l.0[l.1] = b;
    l.1 += 1;
    if b == b'\n' || l.1 == l.0.len() {
        flush();
    }
}
pub fn flush() {
    let l = LINE.get();
    if l.1 > 0 {
        call(SAY, virt_to_phys(l.0.as_ptr() as usize) as u64, l.1 as u64, 0);
        l.1 = 0;
    }
}

/// Looks now and then for memory that is of no use here.
struct Thrift;
impl Alarm for Thrift {
    fn ring(self: Arc<Self>) {
        let next = crate::mm::frame::give_back(|a, n| {
            call(GIVE_BACK, a as u64, n as u64, 0);
        });
        crate::time::add(crate::time::now() + next, crate::time::What::Ring(self));
    }
}
pub fn be_thrifty() {
    if inside() {
        Arc::new(Thrift).ring();
    }
}
