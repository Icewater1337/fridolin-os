//! `svm=try` on the command line: is this processor's support for virtual
//! machines, real or emulated, good enough? Runs small machines and says what
//! happened. Before other processors start.
use super::svm::*;
use super::*;
use crate::mm::frame::Frame;

global_asm!(
    r#"
.section .rodata
.code32
.global x86_try_first
.balign 16
x86_try_first:
    // 1: cpuid, 2: a call with numbers, 3: ports, 4: msr
    movl $0x40000000, %eax
    cpuid
    movl %ebx, %esi
    movl $0x1234, %eax
    movl $0x77, %ecx
    vmmcall
    outb %al, $0x99
    movl $0xc0010117, %ecx
    rdmsr
    // 5: memory that is not there, then comes; 6: may only be read
    movl 0x5000, %edi
    movl $1, 0x6000
    hlt
.global x86_try_loop
x86_try_loop:
    jmp x86_try_loop
.global x86_try_calls
x86_try_calls:
    vmmcall
    jmp x86_try_calls
.global x86_try_long
x86_try_long:
    // To 64 bits, with page tables of its own at 0x3000.
    movl $0x3000, %eax
    movl %eax, %cr3
    movl $0xa0, %eax
    movl %eax, %cr4
    movl $0xc0000080, %ecx
    rdmsr
    orl $0x900, %eax
    wrmsr
    movl $0x80000011, %eax
    movl %eax, %cr0
    vmmcall
    hlt
.global x86_try_end
x86_try_end:
.code64
.text
"#,
    options(att_syntax)
);
extern "C" {
    static x86_try_first: u8;
    static x86_try_loop: u8;
    static x86_try_calls: u8;
    static x86_try_long: u8;
    static x86_try_end: u8;
}

struct Machine {
    b: Block,
    own: Block,
    regs: [u64; 14],
    _maps: usize,
    pages: PageTable,
}
impl Machine {
    fn new(entry: usize) -> Machine {
        let first = &raw const x86_try_first as usize;
        let code = Frame::zeroed().unwrap();
        unsafe { core::ptr::copy_nonoverlapping(first as *const u8, code.ptr(), &raw const x86_try_end as usize - first) };
        let pages = PageTable::new().unwrap();
        let map = |va: usize, f: Frame, write: bool| *pages.entry(va).unwrap() = pte::user(f.into_raw(), 7, write);
        map(0x1000, code, true);
        map(0x2000, Frame::zeroed().unwrap(), true);
        // Its own tables: 0 to 2 MB as they are.
        let (l4, l3, l2) = (Frame::zeroed().unwrap(), Frame::zeroed().unwrap(), Frame::zeroed().unwrap());
        unsafe {
            *(l4.ptr() as *mut u64) = 0x4003;
            *(l3.ptr() as *mut u64) = 0x7003;
            *(l2.ptr() as *mut u64) = 0x83;
        }
        map(0x3000, l4, true);
        map(0x4000, l3, true);
        map(0x7000, l2, true);
        map(0x6000, Frame::zeroed().unwrap(), false);
        // Only the lower half is the machine's.
        let root = unsafe { &mut *(phys_to_virt(pages.root) as *mut [u64; 512]) };
        root[256..].fill(0);
        let maps = frame::alloc_block(3).unwrap();
        unsafe { core::ptr::write_bytes(phys_to_virt(maps) as *mut u8, 0xff, 8 * PAGE) };
        let b = Block::new().unwrap();
        b.set(at::INTERCEPT_1, 1u32 | 1 << 1 | 1 << 14 & 0 | 1 << 18 | 1 << 24 | 1 << 27 | 1 << 28 | 1 << 31);
        b.set(at::INTERCEPT_2, 3u32);
        b.set(at::IO_MAP, maps as u64);
        b.set(at::MSR_MAP, (maps + 4 * PAGE) as u64);
        b.set(at::ASID, 1u32);
        b.set(at::FLUSH, 1u8);
        b.set(at::VIRTUAL_INTERRUPT, 1u64 << 24);
        b.set(at::NESTED, 1u64);
        b.set(at::NESTED_ROOT, pages.root as u64);
        for s in [at::ES, at::SS, at::DS, at::FS, at::GS] {
            b.segment(s, 0x10, 0xc93, u32::MAX, 0);
        }
        b.segment(at::CS, 8, 0xc9b, u32::MAX, 0);
        b.segment(at::TR, 0, 0x8b, 0x67, 0);
        b.segment(at::LDTR, 0, 0x82, 0, 0);
        b.set(at::EFER, EFER_SVME);
        b.set(at::CR0, 0x11u64);
        b.set(at::RFLAGS, 2u64);
        b.set(at::DR6, 0xffff_0ff0u64);
        b.set(at::DR7, 0x400u64);
        b.set(at::PAT, 0x0007_0406_0007_0406u64);
        b.set(at::RIP, 0x1000 + (entry - first) as u64);
        Machine { b, own: Block::new().unwrap(), regs: [0; 14], _maps: maps, pages }
    }
    fn go(&mut self) -> u64 {
        smp::leave();
        unsafe { x86_enter_machine(self.b.pa(), &mut self.regs, self.own.pa()) };
        smp::enter();
        self.b.get(at::EXIT)
    }
    fn skip(&self, n: u64) {
        self.b.set(at::RIP, self.b.get::<u64>(at::RIP) + n);
    }
}
fn say(what: &str, ok: bool) {
    println!("svm: {} {}", if ok { "ok  " } else { "FAIL" }, what);
    assert!(ok, "virtual machines do not work on this processor");
}
pub fn run() {
    let Some((asids, features)) = able() else { return println!("svm: not here") };
    println!("svm: {} machines at a time, features {:#x}", asids, features);
    let save = Frame::zeroed().unwrap();
    unsafe { enable(save.pa()) };
    let mut m = Machine::new(&raw const x86_try_first as usize);
    let b = |m: &Machine, o: usize| m.b.get::<u64>(o);
    say("asks what the processor is", m.go() == exit::CPUID && b(&m, at::RAX) == 0x4000_0000);
    m.regs[0] = 0x55;
    m.skip(2);
    say("calls us", m.go() == exit::CALL && b(&m, at::RAX) == 0x1234 && m.regs[1] == 0x77 && m.regs[3] == 0x55);
    println!("svm:      next instruction {:#x} after {:#x}", b(&m, at::NEXT_RIP), b(&m, at::RIP)); // not every processor tells
    m.skip(3);
    say("uses a port", m.go() == exit::IO && b(&m, at::INFO_1) >> 16 == 0x99 && b(&m, at::INFO_2) == b(&m, at::RIP) + 2);
    m.b.set(at::RIP, b(&m, at::INFO_2));
    say("reads a register of the model", m.go() == exit::MSR && b(&m, at::INFO_1) == 0 && m.regs[1] == 0xc001_0117);
    m.skip(2);
    let e = m.go();
    say("reads memory that is not there", e == exit::PAGE && b(&m, at::INFO_2) == 0x5000 && b(&m, at::INFO_1) & 7 == 4);
    println!("svm:      ({:#x} {:#x} {:#x})", e, b(&m, at::INFO_1), b(&m, at::INFO_2));
    let f = Frame::zeroed().unwrap();
    unsafe { *(f.ptr() as *mut u32) = 0xabcd };
    *m.pages.entry(0x5000).unwrap() = pte::user(f.into_raw(), 7, true);
    let e = m.go();
    say("gets it, and may not write elsewhere", e == exit::PAGE && m.regs[4] == 0xabcd && b(&m, at::INFO_2) == 0x6000 && b(&m, at::INFO_1) & 7 == 7);
    println!("svm:      ({:#x} {:#x} {:#x})", e, b(&m, at::INFO_1), b(&m, at::INFO_2));
    let p = m.pages.entry(0x6000).unwrap();
    *p = pte::user(pte::addr(*p), 7, true);
    say("goes on after that without a flush", m.go() == exit::HLT);

    let mut m = Machine::new(&raw const x86_try_long as usize);
    m.b.set(at::ASID, 2u32);
    let mut e = m.go();
    while e == exit::MSR {
        let write = b(&m, at::INFO_1) == 1;
        if write {
            m.b.set(at::EFER, b(&m, at::RAX) & 0xffff_ffff | EFER_SVME);
        } else {
            m.b.set(at::RAX, b(&m, at::EFER) & !EFER_SVME);
            m.regs[2] = 0;
        }
        m.skip(2);
        e = m.go();
    }
    say("switches to 64 bits", e == exit::CALL && b(&m, at::EFER) & 0x500 == 0x500);
    println!("svm:      ({:#x} {:#x} {:#x} rip {:#x} cr0 {:#x} efer {:#x})", e, b(&m, at::INFO_1), b(&m, at::INFO_2), b(&m, at::RIP), b(&m, at::CR0), b(&m, at::EFER));

    // A machine that never stops: our clock has to get through.
    let mut m = Machine::new(&raw const x86_try_loop as usize);
    m.b.set(at::ASID, 3u32);
    crate::time::add(now() + 20_000_000, crate::time::What::Ring(alloc::sync::Arc::new(Nothing)));
    crate::time::arm(None);
    let t0 = now();
    let e = m.go();
    let t = now() - t0;
    say("is stopped by our clock", e == exit::INTERRUPT && t < 1_000_000_000);
    println!("svm:      (after {} us; asked for 20000)", t / 1000);

    let mut m = Machine::new(&raw const x86_try_calls as usize);
    m.b.set(at::ASID, 4u32);
    m.go();
    m.b.set(at::FLUSH, 0u8);
    let n = 20_000;
    let t0 = now();
    for _ in 0..n {
        m.skip(3);
        m.go();
    }
    println!("svm: a call and back takes {} ns", (now() - t0) / n);
    println!("svm: SVM DONE");
}
struct Nothing;
impl crate::time::Alarm for Nothing {
    fn ring(self: alloc::sync::Arc<Self>) {}
}
