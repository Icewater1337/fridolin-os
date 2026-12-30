//! The devices every PC has: serial port, clocks, interrupt controller.
use super::*;

pub const TIMER_VECTOR: usize = 0x40;
pub const SERIAL_VECTOR: usize = 0x41;
const COM1: u16 = 0x3f8;
const LAPIC: usize = 0xfee0_0000;
const IOAPIC: usize = 0xfec0_0000;

pub unsafe fn outb(p: u16, v: u8) {
    asm!("out dx, al", in("dx") p, in("al") v, options(nomem, nostack));
}
pub unsafe fn outw(p: u16, v: u16) {
    asm!("out dx, ax", in("dx") p, in("ax") v, options(nomem, nostack));
}
pub unsafe fn inw(p: u16) -> u16 {
    let v: u16;
    asm!("in ax, dx", in("dx") p, out("ax") v, options(nomem, nostack));
    v
}
unsafe fn ind(p: u16) -> u32 {
    let v: u32;
    asm!("in eax, dx", in("dx") p, out("eax") v, options(nomem, nostack));
    v
}
unsafe fn inb(p: u16) -> u8 {
    let v: u8;
    asm!("in al, dx", in("dx") p, out("al") v, options(nomem, nostack));
    v
}

/// Many computers have no serial port.
static SERIAL: Var<bool> = Var::new(false);
pub fn has_serial() -> bool {
    inside() || SERIAL.get()
}
pub fn serial_init() {
    if inside() {
        return;
    }
    unsafe {
        // One register is there only to be written and read.
        SERIAL.set([0x5a, 0xa5].iter().all(|v| {
            outb(COM1 + 7, *v);
            inb(COM1 + 7) == *v
        }));
        if !SERIAL.get() {
            return;
        }
        outb(COM1 + 1, 0);
        outb(COM1 + 3, 0x80);
        outb(COM1, 1);
        outb(COM1 + 1, 0);
        outb(COM1 + 3, 3);
        outb(COM1 + 2, 0xc7);
        outb(COM1 + 4, 0x0b);
        outb(COM1 + 1, 1); // interrupt on input
    }
}
pub fn console_put(b: u8) {
    if inside() {
        return inside::put(b);
    }
    if !SERIAL.get() {
        return;
    }
    unsafe {
        for _ in 0..1_000_000 {
            if inb(COM1 + 5) & 0x20 != 0 {
                break;
            }
        }
        outb(COM1, b);
    }
}
/// That was all for now.
pub fn console_flush() {
    if inside() {
        inside::flush();
    }
}
pub fn serial_interrupt() {
    unsafe {
        while SERIAL.get() && inb(COM1 + 5) & 1 != 0 {
            crate::tty::serial_input(inb(COM1));
        }
    }
}

/// The registers of this processor's interrupt controller. In a bucket, and where
/// the firmware has chosen that, they are registers of the processor, which the
/// same manual calls "x2APIC".
fn by_number() -> bool {
    static CHOSEN: Var<u8> = Var::new(0);
    if CHOSEN.get() == 0 {
        CHOSEN.set(if inside() || unsafe { rdmsr(0x1b) } & 1 << 10 != 0 { 2 } else { 1 });
    }
    CHOSEN.get() == 2
}
fn lapic(reg: usize) -> u32 {
    unsafe {
        if by_number() {
            rdmsr(0x800 + reg as u32 / 16) as u32
        } else {
            (phys_to_virt(LAPIC + reg) as *const u32).read_volatile()
        }
    }
}
fn set_lapic(reg: usize, v: u32) {
    unsafe {
        if by_number() {
            wrmsr(0x800 + reg as u32 / 16, v as u64)
        } else {
            (phys_to_virt(LAPIC + reg) as *mut u32).write_volatile(v)
        }
    }
}
pub fn eoi() {
    set_lapic(0xb0, 0);
}
static TSC_BASE: Var<u64> = Var::new(0);
static TSC_MULT: Var<u64> = Var::new(0); // nanoseconds per tick, 32 fraction bits
static LAPIC_MULT: Var<u64> = Var::new(0); // ticks per nanosecond, 32 fraction bits
pub static TSC_HZ: Var<u64> = Var::new(0);

fn tsc() -> u64 {
    unsafe {
        let (a, d): (u32, u32);
        asm!("lfence", "rdtsc", out("eax") a, out("edx") d, options(nomem, nostack));
        (d as u64) << 32 | a as u64
    }
}
pub fn now() -> u64 {
    ((tsc().wrapping_sub(TSC_BASE.get())) as u128 * TSC_MULT.get() as u128 >> 32) as u64
}
/// This processor's own interrupt controller and timer.
pub unsafe fn own_clock() {
    if !inside() {
        let first: u64 = if smp::me().id.get() == 0 { 0x100 } else { 0 };
        wrmsr(0x1b, rdmsr(0x1b) & 0x400 | 0xfee0_0800 | first);
        if by_number() {
            wrmsr(0x1b, 0xfee0_0c00 | first);
        }
    }
    set_lapic(0xf0, 0x1ff);
    set_lapic(0x80, 0);
    set_lapic(0x3e0, 0xb); // count undivided
    set_lapic(0x320, TIMER_VECTOR as u32); // once per setting
}
/// The number other processors reach this one by.
pub fn number() -> u32 {
    if by_number() { lapic(0x20) } else { lapic(0x20) >> 24 }
}
fn command(to: u32, what: u32) {
    if by_number() {
        return unsafe { wrmsr(0x830, (to as u64) << 32 | what as u64) };
    }
    while lapic(0x300) & 1 << 12 != 0 {
        core::hint::spin_loop();
    }
    set_lapic(0x310, to << 24);
    set_lapic(0x300, what);
}
pub fn send(to: u32, vector: u32) {
    command(to, 0x4000 | vector);
}
fn pause(ns: u64) {
    let t = now();
    while now().saturating_sub(t) < ns {
        core::hint::spin_loop();
    }
}
/// Starts a processor: "init", then twice "start at this page". Real ones want
/// the pauses from Intel's manual, virtual ones do not.
pub fn start(to: u32, page: usize) {
    let real = cpuid(1, 0)[2] >> 31 == 0;
    command(to, 0x4500);
    pause(if real { 10_000_000 } else { 10_000 });
    for _ in 0..2 {
        command(to, 0x4600 | (page >> 12) as u32);
        pause(200_000);
    }
}
/// After a panic elsewhere.
pub fn stop() -> ! {
    loop {
        unsafe { asm!("cli", "hlt") };
    }
}
pub fn stop_others() {
    for c in smp::all().iter().filter(|c| c.id.get() != smp::me().id.get()) {
        command(c.arch.number.get(), 0x4400);
    }
}
/// Measures the two fast clocks against the old timer chip, whose speed is
/// fixed at 1193182 Hz.
pub fn clocks_init() {
    unsafe {
        own_clock();
        if inside() {
            TSC_HZ.set(inside::facts().0);
            TSC_MULT.set(((1_000_000_000u128 << 32) / TSC_HZ.get() as u128) as u64);
            LAPIC_MULT.set(1 << 32); // it counts nanoseconds
            return TSC_BASE.set(tsc());
        }
        set_lapic(0x320, 1 << 16);
        let mut best = (u64::MAX, 0u64);
        const COUNT: u32 = 11932; // 10 ms
        // Some new computers have switched that chip off. ACPI's clock runs three times
        // as fast.
        let other = acpi::clock();
        for _ in 0..3 {
            if best.0 == 0 {
                let Some(port) = other else { panic!("no clock that we know") };
                let start = ind(port);
                set_lapic(0x380, u32::MAX);
                let (t0, l0) = (tsc(), lapic(0x390));
                while ind(port).wrapping_sub(start) & 0xff_ffff < 3 * COUNT {}
                let (t1, l1) = (tsc(), lapic(0x390));
                best = (t1 - t0, (l0 - l1) as u64);
                break;
            }
            outb(0x61, inb(0x61) & 0xfc | 1);
            outb(0x43, 0xb0);
            // Over before it has begun: nobody answers at that place.
            let over = inb(0x61) & 0x20 != 0;
            outb(0x42, COUNT as u8);
            set_lapic(0x380, u32::MAX);
            outb(0x42, (COUNT >> 8) as u8);
            let (t0, l0) = (tsc(), lapic(0x390));
            while inb(0x61) & 0x20 == 0 && tsc() - t0 < 1 << 31 {}
            let (t1, l1) = (tsc(), lapic(0x390));
            if over || inb(0x61) & 0x20 == 0 {
                best.0 = 0;
            } else if t1 - t0 < best.0 {
                best = (t1 - t0, (l0 - l1) as u64);
            }
        }
        let ns = COUNT as u128 * 1_000_000_000 / 1_193_182;
        TSC_HZ.set((best.0 as u128 * 1_000_000_000 / ns) as u64);
        TSC_MULT.set(((ns << 32) / best.0 as u128) as u64);
        LAPIC_MULT.set((((best.1 as u128) << 32) / ns) as u64);
        TSC_BASE.set(tsc());
        set_lapic(0x380, 0);
        set_lapic(0x320, TIMER_VECTOR as u32); // once per setting
        // Both old interrupt controllers off, serial port through the new one.
        outb(0x21, 0xff);
        outb(0xa1, 0xff);
        let io = phys_to_virt(IOAPIC) as *mut u32;
        let set = |reg: u32, v: u32| {
            io.write_volatile(reg);
            io.add(4).write_volatile(v);
        };
        set(0x10 + 2 * 4 + 1, 0);
        set(0x10 + 2 * 4, SERIAL_VECTOR as u32);
    }
}
pub fn set_timer(at: u64) {
    let delta = at.saturating_sub(now()).clamp(1000, 1_000_000_000);
    let ticks = (delta as u128 * LAPIC_MULT.get() as u128 >> 32).clamp(1, u32::MAX as u128) as u32;
    set_lapic(0x380, ticks);
}
/// Has the processor's interrupt controller this one in hand?
pub fn waiting(v: usize) -> bool {
    let bit = |r: usize| lapic(r + v / 32 * 16) >> (v % 32) & 1 != 0;
    bit(0x100) || bit(0x200)
}
pub fn idle() {
    unsafe { asm!("sti", "hlt", "cli", options(nostack)) };
}
pub fn irq_off() {
    unsafe { asm!("cli", options(nostack)) };
}
/// Seconds since 1970 from the battery clock.
pub fn wall_clock() -> i64 {
    if inside() {
        return (inside::call(inside::TIME, 0, 0, 0) / 1_000_000_000) as i64;
    }
    unsafe {
        let get = |r: u8| {
            outb(0x70, r);
            inb(0x71)
        };
        let read = || {
            for _ in 0..100_000 {
                if get(0xa) & 0x80 == 0 {
                    break;
                }
            }
            [get(0), get(2), get(4), get(7), get(8), get(9)]
        };
        let mut v = read();
        for _ in 0..100 {
            let w = read();
            if v == w {
                break;
            }
            v = w;
        }
        let bcd = get(0xb) & 4 == 0;
        let n = |x: u8| if bcd { (x >> 4) as i64 * 10 + (x & 15) as i64 } else { x as i64 };
        let (s, m, h, d, mo, y) = (n(v[0]), n(v[1]), n(v[2] & 0x7f), n(v[3]), n(v[4]), 2000 + n(v[5]));
        crate::arch::days(y, mo, d) * 86400 + h * 3600 + m * 60 + s
    }
}
/// Days from 1970 to a date.
pub fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}
/// Ends the virtual machine. A test sees the code as QEMU's exit status.
pub fn power_off(code: u8) -> ! {
    println!("power off ({})", code);
    if inside() {
        inside::call(inside::OFF, code as u64, 0, 0);
    }
    unsafe {
        if code != 0 {
            outb(0xf4, code);
        }
        if let Some(p) = acpi::power() {
            p.off();
            pause(2_000_000_000);
        }
        outw(0x604, 0x2000); // QEMU's machines, if their tables are missing
        outw(0xb004, 0x2000);
        println!("the computer can be switched off now");
        loop {
            asm!("cli", "hlt");
        }
    }
}
pub fn restart() -> ! {
    if inside() {
        inside::call(inside::OFF, 0x100, 0, 0);
    }
    unsafe {
        if let Some(p) = acpi::power() {
            p.restart();
            pause(100_000_000);
        }
        outb(0xcf9, 6);
        pause(100_000_000);
        outb(0x64, 0xfe); // by the old keyboard controller
        pause(100_000_000);
        // A fault that cannot be told to anybody.
        asm!("lidt [{}]", "int3", in(reg) &0u128);
        loop {
            asm!("cli", "hlt");
        }
    }
}
/// Looks twice a second whether somebody has pressed the power button.
struct Button(acpi::Power);
impl crate::time::Alarm for Button {
    fn ring(self: alloc::sync::Arc<Self>) {
        if self.0.pressed() {
            println!("the power button was pressed");
            crate::proc::ask_first(crate::signal::SIGTERM);
        }
        crate::time::add(now() + 500_000_000, crate::time::What::Ring(self));
    }
}
pub fn watch_button() {
    if inside() {
        return;
    }
    if let Some(p) = acpi::power() {
        p.take();
        crate::time::Alarm::ring(alloc::sync::Arc::new(Button(p)));
    }
}
/// A counter that runs as fast as the processor.
pub fn cycles() -> u64 {
    tsc()
}
/// 64 bits from the processor's own generator, if it has one. Always the
/// 64-bit instruction: AMD's Zen 5 processors have a fault in which the shorter
/// ones report success and deliver zero (AMD-SB-7055).
pub fn hardware_random() -> Option<u64> {
    static HAS: Var<(bool, bool, bool)> = Var::new((false, false, false));
    if !HAS.get().0 {
        HAS.set((true, cpuid(7, 0)[1] >> 18 & 1 != 0, cpuid(1, 0)[2] >> 30 & 1 != 0));
    }
    let (_, seed, rand) = HAS.get();
    for _ in 0..64 {
        let (mut r, mut ok) = (0u64, 0u8);
        unsafe {
            if seed {
                asm!("rdseed {}", "setc {}", out(reg) r, out(reg_byte) ok, options(nomem, nostack));
            }
            if ok == 0 && rand {
                asm!("rdrand {}", "setc {}", out(reg) r, out(reg_byte) ok, options(nomem, nostack));
            }
        }
        if ok != 0 && r != 0 && r != u64::MAX {
            return Some(r);
        }
        if !seed && !rand {
            return None;
        }
        core::hint::spin_loop();
    }
    None
}
pub fn cpuinfo() -> alloc::string::String {
    let mut name = alloc::vec::Vec::new();
    for l in 0x8000_0002..=0x8000_0004u32 {
        for r in cpuid(l, 0) {
            name.extend_from_slice(&r.to_le_bytes());
        }
    }
    let v = cpuid(0, 0);
    let vendor: alloc::vec::Vec<u8> = [v[1], v[3], v[2]].iter().flat_map(|r| r.to_le_bytes()).collect();
    let a = cpuid(1, 0);
    let b = cpuid(7, 0);
    let mut flags = alloc::string::String::new();
    let sets: [(u32, &[(u32, &str)]); 5] = [
        (a[3], &[(0, "fpu"), (4, "tsc"), (8, "cx8"), (15, "cmov"), (19, "clflush"), (23, "mmx"), (24, "fxsr"), (25, "sse"), (26, "sse2")]),
        (a[2], &[(0, "pni"), (1, "pclmulqdq"), (9, "ssse3"), (12, "fma"), (13, "cx16"), (19, "sse4_1"), (20, "sse4_2"), (22, "movbe"), (23, "popcnt"), (25, "aes"), (26, "xsave"), (28, "avx"), (29, "f16c"), (30, "rdrand"), (31, "hypervisor")]),
        (b[1], &[(3, "bmi1"), (5, "avx2"), (8, "bmi2"), (9, "erms"), (16, "avx512f"), (17, "avx512dq"), (18, "rdseed"), (19, "adx"), (29, "sha_ni"), (30, "avx512bw"), (31, "avx512vl")]),
        (b[2], &[(1, "avx512vbmi"), (8, "gfni"), (9, "vaes"), (10, "vpclmulqdq"), (11, "avx512_vnni")]),
        (cpuid(0x8000_0001, 0)[2], &[(0, "lahf_lm"), (5, "abm")]),
    ];
    for (r, l) in sets {
        for (bit, n) in l {
            if r >> bit & 1 != 0 {
                flags.push_str(n);
                flags.push(' ');
            }
        }
    }
    let fam = (a[0] >> 8 & 15) + if a[0] >> 8 & 15 == 15 { a[0] >> 20 & 255 } else { 0 };
    let model = (a[0] >> 4 & 15) | (a[0] >> 12 & 0xf0);
    let text = |b: &[u8]| alloc::string::String::from_utf8_lossy(b).trim_matches(|c| c == '\0' || c == ' ').into();
    let (vendor, name): (alloc::string::String, alloc::string::String) = (text(&vendor), text(&name));
    let n = smp::count();
    (0..n)
        .map(|i| {
            format!(
                "processor\t: {}\nvendor_id\t: {}\ncpu family\t: {}\nmodel\t\t: {}\nmodel name\t: {}\nstepping\t: {}\ncpu MHz\t\t: {}.000\ncache size\t: 1024 KB\nphysical id\t: 0\nsiblings\t: {}\ncore id\t\t: {}\ncpu cores\t: {}\nfpu\t\t: yes\nfpu_exception\t: yes\ncpuid level\t: {}\nwp\t\t: yes\nflags\t\t: {}\nbogomips\t: 4000.00\nclflush size\t: 64\ncache_alignment\t: 64\naddress sizes\t: 48 bits physical, 48 bits virtual\n\n",
                i, vendor, fam, model, name, a[0] & 15, TSC_HZ.get() / 1_000_000, n, i, n, v[0], flags.trim_end()
            )
        })
        .collect()
}
