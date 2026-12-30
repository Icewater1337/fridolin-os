//! The devices of QEMU's "virt" machine: serial port, clocks, interrupt
//! controller (version 3), power.
use super::*;

const UART: usize = 0x0900_0000;
const RTC: usize = 0x0901_0000;
const GICD: usize = 0x0800_0000;
const GICR: usize = 0x080a_0000;
const TIMER_IRQ: u32 = 27;
const UART_IRQ: u32 = 33;

fn reg(a: usize) -> *mut u32 {
    phys_to_virt(a) as *mut u32
}
fn rd(a: usize) -> u32 {
    let v: u32;
    unsafe { asm!("ldr {:w}, [{}]", out(reg) v, in(reg) reg(a), options(nostack, preserves_flags)) };
    v
}
fn rd64(a: usize) -> usize {
    let v;
    unsafe { asm!("ldr {}, [{}]", out(reg) v, in(reg) reg(a), options(nostack, preserves_flags)) };
    v
}
fn wr(a: usize, v: u32) {
    unsafe { asm!("str {:w}, [{}]", in(reg) v, in(reg) reg(a), options(nostack, preserves_flags)) };
}

pub fn serial_init() {
    wr(UART + 0x30, 0);
    wr(UART + 0x44, 0x7ff);
    wr(UART + 0x2c, 0x70); // 8 bits, buffered
    wr(UART + 0x30, 0x301);
    wr(UART + 0x38, 0x50); // interrupt on input
}
pub fn console_put(b: u8) {
    for _ in 0..1_000_000 {
        if rd(UART + 0x18) & 0x20 == 0 {
            break;
        }
    }
    wr(UART, b as u32);
}
pub fn console_flush() {}
pub fn has_serial() -> bool {
    true
}
fn serial_interrupt() {
    // Clear first: a byte that comes after the loop must interrupt again.
    wr(UART + 0x44, 0x50);
    while rd(UART + 0x18) & 0x10 == 0 {
        crate::tty::serial_input(rd(UART) as u8);
    }
}
/// Serves what is there. True if that took the lock around the kernel.
pub fn interrupt() -> bool {
    let mut entered = false;
    loop {
        let n = sysreg!("S3_0_C12_C12_0") as u32 & 0xff_ffff;
        if n >= 1020 {
            return entered;
        }
        if n == ASK as u32 {
            smp::answer();
        } else if !core::mem::replace(&mut entered, true) {
            smp::enter();
        }
        if n == TIMER_IRQ {
            unsafe { asm!("msr cntv_ctl_el0, {}", "isb", in(reg) 2usize) };
        }
        if n == UART_IRQ {
            serial_interrupt();
        } else if n >= 32 {
            crate::dev::pci::interrupt(n as usize);
        }
        unsafe { asm!("msr S3_0_C12_C12_1, {}", "isb", in(reg) n as usize) };
        if n == TIMER_IRQ {
            crate::time::tick();
        }
    }
}

static BASE: Var<u64> = Var::new(0);
static MULT: Var<u64> = Var::new(0); // nanoseconds per tick, 32 fraction bits
static HZ: Var<u64> = Var::new(0);

fn ticks() -> u64 {
    let v: u64;
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack)) };
    v
}
pub fn now() -> u64 {
    ((ticks() - BASE.get()) as u128 * MULT.get() as u128 >> 32) as u64
}
pub fn clocks_init() {
    let hz = sysreg!("cntfrq_el0") as u64;
    HZ.set(hz);
    MULT.set(((1_000_000_000u128 << 32) / hz as u128) as u64);
    BASE.set(ticks());
    unsafe {
        // Distributor: group 1, routing by processor. Whoever ran here before, the
        // firmware or a kernel that broke, may have left lines open, or a line that
        // still counts as being served: that one would never interrupt again.
        for i in 1..(rd(GICD + 4) as usize & 31) + 1 {
            for what in [0x180, 0x380, 0x280] {
                wr(GICD + what + 4 * i, u32::MAX);
            }
        }
        wr(GICD, 0x12);
        enable_line(UART_IRQ as usize);
        own_part();
    }
}
/// Lets a device's interrupt through, to the first processor.
pub fn enable_line(n: usize) {
    let bit = 1 << (n % 32);
    let word = n / 32 * 4;
    wr(GICD + 0x80 + word, rd(GICD + 0x80 + word) | bit);
    unsafe { device_write(phys_to_virt(GICD + 0x400 + n), 1, 0xa0) };
    wr(GICD + 0x6000 + 8 * n, 0);
    wr(GICD + 0x6004 + 8 * n, 0);
    wr(GICD + 0x100 + word, bit);
}
/// This processor's part of the interrupt controller: wake it, its timer and
/// the messages in group 1. And its own timer.
pub unsafe fn own_part() {
    let c = smp::me();
    let n = c.arch.number.get();
    let name = n & 0xff_ffff | (n >> 32 & 0xff) << 24;
    let mut g = GICR;
    while rd64(g + 8) >> 32 != name {
        assert!(rd64(g + 8) & 1 << 4 == 0, "processor {:#x} is unknown to the interrupt controller", n);
        g += 0x2_0000;
    }
    c.arch.part.set(g);
    wr(g + 0x14, rd(g + 0x14) & !2);
    while rd(g + 0x14) & 4 != 0 {}
    for what in [0x10180, 0x10380, 0x10280] {
        wr(g + what, u32::MAX);
    }
    wr(g + 0x10080, u32::MAX);
    for i in [KICK, ASK, TIMER_IRQ as usize] {
        let p = phys_to_virt(g + 0x10400 + i) as *mut u8;
        asm!("strb {:w}, [{}]", in(reg) 0xa0u32, in(reg) p);
    }
    wr(g + 0x10100, 1 << TIMER_IRQ | 1 << KICK | 1 << ASK);
    asm!("msr S3_0_C12_C12_5, {}", "isb", in(reg) 7usize);
    asm!("msr S3_0_C4_C6_0, {}", in(reg) 0xffusize);
    asm!("msr S3_0_C12_C12_7, {}", "isb", in(reg) 1usize);
    asm!("msr cntv_ctl_el0, {}", "msr cntkctl_el1, {}", "isb", in(reg) 2usize, in(reg) 2usize); // programs may read the clock
}
/// Interrupts another processor. Its name has four parts of 8 bits.
pub fn send(to: usize, what: usize) {
    let part = |s: usize| to >> s & 0xff;
    let v = part(32) << 48 | part(16) << 32 | part(8) << 16 | (part(0) >> 4) << 44 | what << 24 | 1 << (part(0) & 15);
    unsafe { asm!("dsb ishst", "msr S3_0_C12_C11_5, {}", "isb", in(reg) v, options(nostack)) };
}
/// Asks the firmware to start a processor at a physical address.
pub fn start(number: usize, entry: usize, id: usize) -> bool {
    let r: isize;
    unsafe {
        asm!("hvc #0", inout("x0") 0xc400_0003usize as isize => r, inout("x1") number => _, inout("x2") entry => _, inout("x3") id => _, clobber_abi("C"))
    };
    r == 0
}
/// After a panic. The others cannot take the lock any more, so there is
/// nothing they could do.
pub fn stop_others() {}
pub fn set_timer(at: u64) {
    let delta = at.saturating_sub(now()).clamp(1000, 1_000_000_000);
    let t = ticks() + delta * HZ.get() / 1_000_000_000 + 1;
    unsafe { asm!("msr cntv_cval_el0, {}", "msr cntv_ctl_el0, {}", "isb", in(reg) t, in(reg) 1usize) };
}
pub fn idle() {
    // Waiting ends with a pending interrupt, also while they are held back.
    unsafe { asm!("dsb sy", "wfi", "msr daifclr, #2", "isb", "msr daifset, #2", "isb") };
}
pub fn irq_off() {
    unsafe { asm!("msr daifset, #15") };
}
/// Seconds since 1970.
pub fn wall_clock() -> i64 {
    rd(RTC) as i64
}
fn firmware(call: usize) {
    unsafe { asm!("hvc #0", inout("x0") call => _, lateout("x1") _, lateout("x2") _, lateout("x3") _, clobber_abi("C")) };
}
/// Ends the virtual machine. A test reads the code from the last line.
pub fn power_off(code: u8) -> ! {
    println!("power off ({})", code);
    firmware(0x8400_0008);
    loop {
        unsafe { asm!("wfi") };
    }
}
pub fn restart() -> ! {
    firmware(0x8400_0009);
    loop {
        unsafe { asm!("wfi") };
    }
}
/// The fastest counter there is.
pub fn cycles() -> u64 {
    ticks()
}
/// 64 bits from the processor's own generator, if it has one.
pub fn hardware_random() -> Option<u64> {
    if sysreg!("id_aa64isar0_el1") >> 60 == 0 {
        return None;
    }
    (0..64).find_map(|_| {
        let (r, ok): (u64, u64);
        unsafe { asm!("mrs {}, S3_3_C2_C4_1", "cset {}, ne", out(reg) r, out(reg) ok, options(nomem, nostack)) };
        (ok != 0 && r != 0).then_some(r)
    })
}
/// What this processor can do: (bit in AT_HWCAP, name).
fn abilities() -> alloc::vec::Vec<(u32, &'static str)> {
    let (i0, i1, p0, m2) = (sysreg!("id_aa64isar0_el1"), sysreg!("id_aa64isar1_el1"), sysreg!("id_aa64pfr0_el1"), sysreg!("id_aa64mmfr2_el1"));
    let at = |r: usize, s: u32| r >> s & 15;
    let mut v = alloc::vec![(0, "fp"), (1, "asimd")];
    for (r, shift, least, bit, name) in [
        (i0, 4, 1, 3, "aes"),
        (i0, 4, 2, 4, "pmull"),
        (i0, 8, 1, 5, "sha1"),
        (i0, 12, 1, 6, "sha2"),
        (i0, 16, 1, 7, "crc32"),
        (i0, 20, 2, 8, "atomics"),
        (i0, 28, 1, 12, "asimdrdm"),
        (i1, 12, 1, 13, "jscvt"),
        (i1, 16, 1, 14, "fcma"),
        (i1, 20, 1, 15, "lrcpc"),
        (i1, 0, 1, 16, "dcpop"),
        (i0, 32, 1, 17, "sha3"),
        (i0, 44, 1, 20, "asimddp"),
        (i0, 12, 2, 21, "sha512"),
        (i0, 48, 1, 23, "asimdfhm"),
        (p0, 48, 1, 24, "dit"),
        (m2, 32, 1, 25, "uscat"),
        (i1, 20, 2, 26, "ilrcpc"),
        (i0, 52, 1, 27, "flagm"),
        (i1, 36, 1, 29, "sb"),
    ] {
        if at(r, shift) >= least {
            v.push((bit, name));
        }
    }
    if at(p0, 16) == 1 {
        v.push((9, "fphp"));
        v.push((10, "asimdhp"));
    }
    v
}
pub fn hwcaps() -> (usize, usize) {
    (abilities().iter().fold(0, |a, (b, _)| a | 1 << b), 0)
}
pub fn cpuinfo() -> alloc::string::String {
    let id = sysreg!("midr_el1");
    let names: alloc::vec::Vec<&str> = abilities().iter().map(|a| a.1).collect();
    (0..smp::count())
        .map(|i| {
            format!(
                "processor\t: {}\nBogoMIPS\t: {}.00\nFeatures\t: {}\nCPU implementer\t: {:#04x}\nCPU architecture: 8\nCPU variant\t: {:#x}\nCPU part\t: {:#05x}\nCPU revision\t: {}\n\n",
                i, HZ.get() / 500_000, names.join(" "), id >> 24 & 255, id >> 20 & 15, id >> 4 & 0xfff, id & 15
            )
        })
        .collect()
}
