//! The last step: out of the firmware and into the kernel.
#[cfg(target_arch = "x86_64")]
use efi::at;
use crate::{bytes, efi, Line, Loaded, PAGE};

#[cfg(target_arch = "x86_64")]
/// Memory below 4 GB for what the kernel reads before it has its own page tables.
fn low(size: usize) -> Result<usize, &'static str> {
    let a = efi::pages(size, u32::MAX as usize).ok_or("no memory below 4 GB")?;
    bytes(a, size.next_multiple_of(PAGE)).fill(0);
    Ok(a)
}

/// On a PC the kernel starts as in a virtual machine: 32 bits, with the start
/// information of the PVH protocol. Never returns if all goes well.
#[cfg(target_arch = "x86_64")]
pub fn kernel(l: &Loaded, line: &Line) -> Result<(), &'static str> {
    const MOST: usize = 128; // pieces of memory
    let k = l.kernel();
    let (memory, place, entry) = l.place();
    // Its place is usually free. If not, it goes there once the firmware is gone.
    let direct = efi::pages_at(place, memory);
    if !direct {
        say!("the kernel's place is still in use");
        if !efi::ordinary(place, place + memory.next_multiple_of(PAGE)) {
            return Err("and not only for now: it cannot start on this computer");
        }
    }
    let put = |b: &[u8]| {
        bytes(place, b.len()).copy_from_slice(b);
        bytes(place + b.len(), memory - b.len()).fill(0);
    };
    if direct {
        put(k);
    }
    let info = low(PAGE)?;
    let map = low(MOST * 24)?;
    let text = info + 1024;
    bytes(text, line.get().len()).copy_from_slice(line.get());
    let w32 = |o: usize, v: u32| unsafe { ((info + o) as *mut u32).write(v) };
    let w64 = |o: usize, v: usize| unsafe { ((info + o) as *mut u64).write(v as u64) };
    w32(0, 0x336e_c578);
    w32(4, 1);
    w32(12, 1); // one module, described behind this
    w64(16, info + 128);
    w64(24, text);
    w64(32, efi::table(&efi::ACPI_2));
    w64(40, map);
    w64(128, l.at);
    w64(136, l.len);
    if efi::table(&efi::ACPI_2) == 0 {
        return Err("the firmware has no ACPI tables");
    }

    let (list, len, size) = efi::leave().ok_or("the firmware does not let go")?;
    // From here on nothing can be said any more.
    let mut n = 0;
    let mut last = (0usize, 0usize, 0u32);
    let mut add = |(start, end, kind): (usize, usize, u32)| {
        if start < end && n < MOST {
            let e = (map + 24 * n) as *mut u64;
            unsafe { (e.write(start as u64), e.add(1).write((end - start) as u64), e.add(2).write(kind as u64)) };
            n += 1;
        }
    };
    for e in (list..list + len).step_by(size) {
        let (kind, start, pages): (u32, u64, u64) = unsafe { (at(e, 0), at(e, 8), at(e, 24)) };
        // 1 to 4 are the loader's and the firmware's while it starts, 7 is free. The
        // numbers for the kernel are those that BIOSes used: 1 free, 3 and 4 ACPI's.
        let kind = match kind {
            1..=4 | 7 => 1,
            9 => 3,
            10 => 4,
            _ => 2,
        };
        let (start, end) = (start as usize, start as usize + pages as usize * PAGE);
        if (last.1, last.2) == (start, kind) {
            last.1 = end;
        } else {
            add(last);
            last = (start, end, kind);
        }
    }
    add(last);
    w32(48, n as u32);
    if !direct {
        put(k);
    }
    unsafe {
        let go: extern "sysv64" fn(usize) -> ! = core::mem::transmute(entry);
        go(info)
    }
}

/// On ARM it gets the firmware's device tree, with our own words added, and may lie
/// anywhere. The memory is as the kernel finds it: nothing of it only in a cache.
#[cfg(target_arch = "aarch64")]
pub fn kernel(l: &Loaded, line: &Line) -> Result<(), &'static str> {
    const BORDER: usize = 2 << 20;
    let level: usize;
    unsafe { core::arch::asm!("mrs {}, CurrentEL", out(reg) level) };
    if level >> 2 != 1 {
        return Err("the firmware runs with more rights than the kernel can start with");
    }
    let (k, (memory, ..)) = (l.kernel(), l.place());
    let memory = memory.next_multiple_of(PAGE);
    let place = efi::pages(memory + BORDER, usize::MAX).ok_or("no memory for the kernel")?.next_multiple_of(BORDER);
    bytes(place, k.len()).copy_from_slice(k);
    bytes(place + k.len(), memory - k.len()).fill(0);
    let (from, to) = ((l.at as u64).to_be_bytes(), ((l.at + l.len) as u64).to_be_bytes());
    let new: [(&[u8], &[u8]); 3] = [(b"bootargs", line.get()), (b"linux,initrd-start", &from), (b"linux,initrd-end", &to)];
    let (tree, len) = crate::tree::with(efi::table(&efi::DEVICE_TREE), &new)?;
    efi::leave().ok_or("the firmware does not let go")?;
    // From here on nothing can be said any more.
    unsafe {
        let kind: usize;
        core::arch::asm!("msr daifset, #15", "mrs {}, ctr_el0", out(reg) kind);
        let step = 4 << (kind >> 16 & 15);
        for (from, len) in [(place, memory), (l.at, l.len), (tree, len)] {
            for a in (from & !(step - 1)..from + len).step_by(step) {
                core::arch::asm!("dc civac, {}", in(reg) a);
            }
        }
        core::arch::asm!(
            "dsb sy",
            "mrs {t}, sctlr_el1",
            "bic {t}, {t}, #1", // memory management
            "bic {t}, {t}, #4", // caches for data
            "bic {t}, {t}, #0x1000", // and for instructions
            "msr sctlr_el1, {t}",
            "isb",
            "ic iallu",
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            "mov x1, xzr",
            "mov x2, xzr",
            "mov x3, xzr",
            "br {go}",
            t = in(reg) 0usize, go = in(reg) place, in("x0") tree, options(noreturn)
        )
    }
}
