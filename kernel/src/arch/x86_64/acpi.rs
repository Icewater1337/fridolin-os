//! What the firmware's tables say about the machine. The layouts are from the
//! public ACPI specification.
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
