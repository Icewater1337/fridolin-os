//! The stack frame a signal handler sees, as the x86-64 ABI fixes it.
use super::*;
use crate::mm::user;
use crate::signal::{Action, Alt, Info, SA_SIGINFO};

/// Programs may use this much below their stack pointer.
pub const RED_ZONE: usize = 128;
const RESTORER: u64 = 0x0400_0000;
const FLAGS: usize = 0x240dd5; // flags a program may change

pub fn push_signal(f: &mut TrapFrame, t: &Thread, i: &Info, a: &Action, mask: u64, sp: usize, alt: &Alt) -> Res<()> {
    if a.flags & RESTORER == 0 {
        return Err(EFAULT);
    }
    // Vector registers first, on a 64-byte border.
    let size = XSIZE.get();
    let fp = sp.checked_sub(size + 4).ok_or(EFAULT)? & !63;
    let p = t.fpu.ptr();
    xsave(p);
    let b = unsafe { core::slice::from_raw_parts_mut(p, size) };
    b[464..512].fill(0);
    b[464..468].copy_from_slice(&0x4650_5853u32.to_le_bytes());
    b[468..472].copy_from_slice(&(size as u32 + 4).to_le_bytes());
    b[472..480].copy_from_slice(&XMASK.get().to_le_bytes());
    b[480..484].copy_from_slice(&(size as u32).to_le_bytes());
    user::write(fp, b)?;
    user::put(fp.wrapping_add(size), 0x4650_5845u32)?;
    b[464..512].fill(0);

    let at = (fp.checked_sub(440).ok_or(EFAULT)? & !15) - 8;
    let mut w = [0usize; 39];
    w[0] = a.restorer;
    w[1] = 7; // extended state present, stack segment valid
    w[3] = alt.sp;
    w[4] = alt.flags as u32 as usize;
    w[5] = alt.size;
    let regs = [
        f.r8, f.r9, f.r10, f.r11, f.r12, f.r13, f.r14, f.r15, f.rdi, f.rsi, f.rbp, f.rbx, f.rdx, f.rax, f.rcx, f.rsp, f.rip, f.rflags,
        0x33 | 0x2b << 48,
        if f.vec < 32 { f.err } else { 0 },
        if f.vec < 32 { f.vec } else { 0 },
        mask as usize,
        i.addr,
        fp,
    ];
    w[6..30].copy_from_slice(&regs);
    w[38] = mask as usize;
    user::write(at, unsafe { core::slice::from_raw_parts(w.as_ptr() as *const u8, 39 * 8) })?;
    user::write(at.wrapping_add(312), &i.bytes())?;
    let _ = SA_SIGINFO;
    f.rdi = i.signo as usize;
    f.rsi = at + 312;
    f.rdx = at + 8;
    f.rax = 0;
    f.rsp = at;
    f.rip = a.handler;
    f.rflags &= !0x40500; // direction, trap, alignment check
    Ok(())
}
pub fn pop_signal(f: &mut TrapFrame, t: &Thread) -> Res<u64> {
    let uc = f.rsp;
    let w = user::get::<[usize; 38]>(uc)?;
    let r = &w[5..];
    (f.r8, f.r9, f.r10, f.r11, f.r12, f.r13, f.r14, f.r15) = (r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]);
    (f.rdi, f.rsi, f.rbp, f.rbx, f.rdx, f.rax, f.rcx, f.rsp, f.rip) = (r[8], r[9], r[10], r[11], r[12], r[13], r[14], r[15], r[16]);
    f.rflags = r[17] & FLAGS | 0x202;
    (f.cs, f.ss) = (0x33, 0x2b);
    f.vec = 0x101; // not a system call any more
    let fp = r[23];
    let p = t.fpu.ptr();
    unsafe { core::ptr::write_bytes(p, 0, PAGE) };
    if fp == 0 {
        fpu_init(p);
    } else {
        let size = XSIZE.get();
        let whole = user::get::<u32>(fp.wrapping_add(464))? == 0x4650_5853;
        let n = if whole { size } else { 512 };
        let b = unsafe { core::slice::from_raw_parts_mut(p, size) };
        user::read(fp, &mut b[..n])?;
        b[464..512].fill(0);
        let bv = if whole { u64::from_le_bytes(b[512..520].try_into().unwrap()) & XMASK.get() } else { 3 };
        b[512..576].fill(0);
        b[512..520].copy_from_slice(&bv.to_le_bytes());
        b[26] = 0;
        b[27] = 0;
    }
    xrstor(p);
    let [sp, flags, size] = [w[2], w[3], w[4]];
    t.sig.lock().alt = Alt { sp, flags: flags as i32 & !1, size };
    Ok(w[37] as u64)
}
