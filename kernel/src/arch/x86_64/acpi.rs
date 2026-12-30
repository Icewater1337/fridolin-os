//! What the firmware's tables say about the machine. The layouts are from the
//! public ACPI specification.
use super::machine::{inw, outb, outw};
use super::*;

/// Physical address of the first table, as the loader found it.
pub static FIRST: Var<usize> = Var::new(0);

unsafe fn num(at: usize, bytes: usize) -> usize {
    (0..bytes).rev().fold(0, |v, i| v << 8 | *((phys_to_virt(at) + i) as *const u8) as usize)
}
/// Some loaders leave the search to us: the first table then begins at a
/// multiple of 16 in the BIOS's area.
pub fn find() {
    let there = |a: usize| unsafe { num(a, 8) } == u64::from_le_bytes(*b"RSD PTR ") as usize;
    if !there(FIRST.get()) {
        FIRST.set((0xe_0000..0x10_0000).step_by(16).find(|a| there(*a)).unwrap_or(0));
    }
}
/// Address and length of the table with this name.
pub fn table(name: &[u8; 4]) -> Option<(usize, usize)> {
    let first = FIRST.get();
    if first == 0 {
        return None;
    }
    unsafe {
        // The newer list has entries of 8 bytes, the older one of 4.
        let (list, size) = match num(first + 15, 1) >= 2 && num(first + 24, 8) != 0 {
            true => (num(first + 24, 8), 8),
            false => (num(first + 16, 4), 4),
        };
        for at in (list + 36..list + num(list + 4, 4)).step_by(size) {
            let t = num(at, size);
            if num(t, 4) == u32::from_le_bytes(*name) as usize {
                return Some((t, num(t + 4, 4)));
            }
        }
    }
    None
}
/// The port of a clock with 3579545 ticks a second, of which 24 bits count.
pub fn clock() -> Option<u16> {
    find();
    let (t, _) = table(b"FACP")?;
    match unsafe { num(t + 76, 4) } {
        0 => None,
        p => Some(p as u16),
    }
}
/// How the firmware wants to be told: to switch off, and to start anew.
pub struct Power {
    control: [u16; 2], // ports
    events: u16,       // the port where the power button shows
    kind: u16,         // what "off" is called here
    enter: (u16, u8),  // hands these ports from the firmware to us
    reset: Option<(u8, usize, u8)>, // kind of address, address, value
}
/// From the table "FACP", and from the one piece of the firmware's program that is
/// needed: a package named _S5_ whose first number is the kind.
pub fn power() -> Option<Power> {
    let (t, len) = table(b"FACP")?;
    unsafe {
        let port = |old: usize, new: usize| match num(t + old, 4) {
            0 if len >= new + 12 => num(t + new + 4, 8) as u16,
            p => p as u16,
        };
        let dsdt = if len >= 148 && num(t + 140, 8) != 0 { num(t + 140, 8) } else { num(t + 40, 4) };
        let end = dsdt + num(dsdt + 4, 4).min(16 << 20);
        let at = (dsdt + 36..end.saturating_sub(12)).find(|a| num(*a, 4) == u32::from_le_bytes(*b"_S5_") as usize && num(*a + 4, 1) == 0x12)?;
        // After the name: "package", its length in one to four bytes, the count, then
        // the numbers, small ones with a sign before them.
        let first = at + 6 + (num(at + 5, 1) >> 6) + 1;
        let kind = if num(first, 1) == 0x0a { num(first + 1, 1) } else { num(first, 1) & 1 } as u16;
        let reset = (len >= 129 && num(t + 112, 4) & 1 << 10 != 0).then(|| (num(t + 116, 1) as u8, num(t + 120, 8), num(t + 128, 1) as u8));
        Some(Power { control: [port(64, 172), port(68, 184)], events: port(56, 148), kind, enter: (num(t + 48, 4) as u16, num(t + 52, 1) as u8), reset })
    }
}
impl Power {
    /// From now on the power button is ours.
    pub fn take(&self) {
        unsafe {
            if self.control[0] != 0 && self.enter != (0, 0) && inw(self.control[0]) & 1 == 0 {
                outb(self.enter.0, self.enter.1);
                let end = now() + 1_000_000_000;
                while inw(self.control[0]) & 1 == 0 && now() < end {
                    core::hint::spin_loop();
                }
            }
            self.pressed();
        }
    }
    /// Has somebody pressed the power button since the last time?
    pub fn pressed(&self) -> bool {
        const BUTTON: u16 = 1 << 8;
        unsafe {
            let yes = self.events != 0 && inw(self.events) & BUTTON != 0;
            if yes {
                outw(self.events, BUTTON);
            }
            yes
        }
    }
    pub fn off(&self) {
        self.take();
        for p in self.control.into_iter().filter(|p| *p != 0) {
            unsafe { outw(p, inw(p) & !(7 << 10) | (self.kind & 7) << 10 | 1 << 13) };
        }
    }
    pub fn restart(&self) {
        unsafe {
            match self.reset {
                Some((1, port, v)) => outb(port as u16, v),
                Some((0, at, v)) if at < 1 << 32 => (phys_to_virt(at) as *mut u8).write_volatile(v),
                _ => {}
            }
        }
    }
}
/// Calls `f` with the number of every processor that can be used.
pub fn processors(mut f: impl FnMut(u32)) {
    let Some((t, len)) = table(b"APIC") else { return };
    unsafe {
        let mut at = t + 44;
        while at + 2 <= t + len {
            let (kind, size) = (num(at, 1), num(at + 1, 1));
            if size < 2 {
                return;
            }
            match kind {
                0 if num(at + 4, 4) & 1 != 0 => f(num(at + 3, 1) as u32),
                9 if num(at + 8, 4) & 1 != 0 => f(num(at + 4, 4) as u32),
                _ => {}
            }
            at += size;
        }
    }
}
