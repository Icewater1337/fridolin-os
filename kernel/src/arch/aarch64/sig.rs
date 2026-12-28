//! The stack frame a signal handler sees, as the ARM ABI fixes it.
use super::*;
use crate::mm::user;
use crate::signal::{Action, Alt, Info};

/// Programs may not use anything below their stack pointer.
pub const RED_ZONE: usize = 0;
const RESTORER: u64 = 0x0400_0000;
// siginfo, then the context: its head, the registers, 4096 bytes for more.
const CONTEXT: usize = 128;
const REGS: usize = CONTEXT + 176;
const MORE: usize = REGS + 288;
const FRAME: usize = MORE + 4096;
const FP_MAGIC: u32 = 0x4650_8001;

pub fn push_signal(f: &mut TrapFrame, t: &Thread, i: &Info, a: &Action, mask: u64, sp: usize, alt: &Alt) -> Res<()> {
    let fp = t.fpu.ptr();
    unsafe { arm_fpu_save(fp) };
    // The program's place in the call chain, for debuggers, then the frame.
    let link = sp.checked_sub(16).ok_or(EFAULT)? & !15;
    let at = link.checked_sub(FRAME).ok_or(EFAULT)?;
    user::put(link, [f.x[29], f.x[30]])?;
    user::write(at, &i.bytes())?;
    user::put(at + CONTEXT, [0, 0, alt.sp, alt.flags as u32 as usize, alt.size, mask as usize])?;
    user::put(at + REGS, i.addr)?;
    user::put(at + REGS + 8, f.x)?;
    user::put(at + REGS + 256, [f.sp, f.pc, f.pstate])?;
    let b = unsafe { core::slice::from_raw_parts(fp, 520) };
    user::put(at + MORE, [FP_MAGIC, 528])?;
    user::write(at + MORE + 8, &b[512..520])?;
    user::write(at + MORE + 16, &b[..512])?;
    user::put(at + MORE + 528, [0u32, 0])?;
    f.x[0] = i.signo as usize;
    f.x[1] = at;
    f.x[2] = at + CONTEXT;
    f.x[29] = link;
    f.x[30] = if a.flags & RESTORER != 0 { a.restorer } else { RETURN_PAGE };
    f.sp = at;
    f.pc = a.handler;
    f.pstate &= !0xc00; // no branch or step state
    Ok(())
}
pub fn pop_signal(f: &mut TrapFrame, t: &Thread) -> Res<u64> {
    let at = f.sp;
    if at % 16 != 0 {
        return Err(EFAULT);
    }
    let [_, _, sp, flags, size, mask] = user::get::<[usize; 6]>(at.wrapping_add(CONTEXT))?;
    f.x = user::get(at.wrapping_add(REGS + 8))?;
    let [s, pc, state] = user::get::<[usize; 3]>(at.wrapping_add(REGS + 256))?;
    (f.sp, f.pc) = (s, pc);
    f.pstate = state & 0xf000_0000; // only the conditions are the program's
    let p = t.fpu.ptr();
    let mut o = MORE;
    unsafe { core::ptr::write_bytes(p, 0, 528) };
    while o + 8 <= FRAME {
        let [magic, len] = user::get::<[u32; 2]>(at.wrapping_add(o))?;
        if magic == 0 {
            break;
        }
        if !(16..=4096).contains(&len) {
            return Err(EFAULT);
        }
        if magic == FP_MAGIC {
            let b = unsafe { core::slice::from_raw_parts_mut(p, 520) };
            user::read(at.wrapping_add(o + 16), &mut b[..512])?;
            user::read(at.wrapping_add(o + 8), &mut b[512..520])?;
        }
        o += len as usize;
    }
    unsafe { arm_fpu_load(p) };
    t.sig.lock().alt = Alt { sp, flags: flags as i32 & !1, size };
    Ok(mask as u64)
}
