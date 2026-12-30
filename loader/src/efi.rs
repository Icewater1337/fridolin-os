//! The part of the firmware's interface that the loader needs, from the public
//! UEFI specification. Tables are read by offset: each function has a fixed place.
use core::ffi::c_void;
use core::fmt;

pub type Status = usize;
pub type Handle = *mut c_void;
pub type Guid = [u8; 16];

pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}
pub const BLOCK_IO: Guid = guid(0x964e5b21, 0x6459, 0x11d2, [0x8e, 0x39, 0, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
pub const LOADED_IMAGE: Guid = guid(0x5b1b31a1, 0x9562, 0x11d2, [0x8e, 0x3f, 0, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
pub const DEVICE_PATH: Guid = guid(0x09576e91, 0x6d3f, 0x11d2, [0x8e, 0x39, 0, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
pub const GRAPHICS: Guid = guid(0x9042a9de, 0x23dc, 0x4a38, [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a]);
#[cfg(target_arch = "x86_64")]
pub const ACPI_2: Guid = guid(0x8868e871, 0xe4f1, 0x11d3, [0xbc, 0x22, 0, 0x80, 0xc7, 0x3c, 0x88, 0x81]);
#[cfg(target_arch = "aarch64")]
pub const DEVICE_TREE: Guid = guid(0xb1b621d5, 0xf19c, 0x41a5, [0x83, 0x0b, 0xd9, 0x15, 0x2c, 0x69, 0xaa, 0xe0]);

static mut SYSTEM: usize = 0;
static mut IMAGE: Handle = core::ptr::null_mut();
pub unsafe fn init(image: Handle, system: usize) {
    (SYSTEM, IMAGE) = (system, image);
}
pub fn image() -> Handle {
    unsafe { IMAGE }
}
/// A field of a table of the firmware.
pub unsafe fn at<T: Copy>(base: usize, offset: usize) -> T {
    ((base + offset) as *const T).read_unaligned()
}
/// A function of the boot services, by its place in their table.
macro_rules! boot {
    ($offset:expr, fn($($t:ty),*) $(, $a:expr)*) => {{
        let f: extern "efiapi" fn($($t),*) -> Status = at(at(SYSTEM, 96), $offset);
        f($($a),*)
    }};
}

/// Memory of whole pages. `below`: its end is not above this address.
pub fn pages(bytes: usize, below: usize) -> Option<usize> {
    let mut a = below as u64;
    unsafe { boot!(40, fn(u32, u32, usize, *mut u64), 1, 2, bytes.div_ceil(4096), &mut a) == 0 }.then_some(a as usize)
}
/// Exactly this memory.
#[cfg(target_arch = "x86_64")]
pub fn pages_at(address: usize, bytes: usize) -> bool {
    let mut a = address as u64;
    unsafe { boot!(40, fn(u32, u32, usize, *mut u64), 2, 2, bytes.div_ceil(4096), &mut a) == 0 }
}
pub fn free(address: usize, bytes: usize) {
    unsafe { boot!(48, fn(u64, usize), address as u64, bytes.div_ceil(4096)) };
}
pub fn interface(h: Handle, what: &Guid) -> Option<usize> {
    let mut p = 0usize;
    (unsafe { boot!(152, fn(Handle, *const Guid, *mut usize), h, what, &mut p) } == 0 && p != 0).then_some(p)
}
pub fn first(what: &Guid) -> Option<usize> {
    let mut p = 0usize;
    (unsafe { boot!(320, fn(*const Guid, usize, *mut usize), what, 0, &mut p) } == 0 && p != 0).then_some(p)
}
/// Everything that has this interface.
pub fn all(what: &Guid) -> &'static [Handle] {
    let (mut n, mut list) = (0usize, core::ptr::null::<Handle>());
    match unsafe { boot!(312, fn(u32, *const Guid, usize, *mut usize, *mut *const Handle), 2, what, 0, &mut n, &mut list) } {
        0 if !list.is_null() => unsafe { core::slice::from_raw_parts(list, n) },
        _ => &[],
    }
}
/// A table that the firmware has for the system, such as ACPI's.
pub fn table(what: &Guid) -> usize {
    unsafe {
        let (n, list): (usize, usize) = (at(SYSTEM, 104), at(SYSTEM, 112));
        (0..n).map(|i| list + 24 * i).find(|e| at::<Guid>(*e, 0) == *what).map_or(0, |e| at(e, 16))
    }
}
pub fn pause(ms: usize) {
    unsafe { boot!(248, fn(usize), ms * 1000) };
}
/// The firmware restarts the machine if the loader takes longer than this.
pub fn watchdog(seconds: usize) {
    unsafe { boot!(256, fn(usize, u64, usize, usize), seconds, 0x10000, 0, 0) };
}
pub fn key() -> bool {
    unsafe {
        let input: usize = at(SYSTEM, 48);
        let mut k = [0u16; 2];
        input != 0 && at::<extern "efiapi" fn(usize, *mut [u16; 2]) -> Status>(input, 8)(input, &mut k) == 0
    }
}
/// Is all of this ordinary memory that nobody keeps after `leave`?
#[cfg(target_arch = "x86_64")]
pub fn ordinary(start: usize, end: usize) -> bool {
    const ROOM: usize = 256 << 10;
    let Some(map) = pages(ROOM, u32::MAX as usize) else { return false };
    let (mut len, mut key, mut size, mut version) = (ROOM, 0usize, 0usize, 0u32);
    let there = unsafe { boot!(56, fn(*mut usize, usize, *mut usize, *mut usize, *mut u32), &mut len, map, &mut key, &mut size, &mut version) == 0 };
    let mut found = 0;
    for e in (map..map + if there { len } else { 0 }).step_by(size.max(40)) {
        let (kind, from, n): (u32, u64, u64) = unsafe { (at(e, 0), at(e, 8), at(e, 24)) };
        if matches!(kind, 1..=4 | 7) {
            let (from, to) = (from as usize, from as usize + n as usize * 4096);
            found += to.min(end).saturating_sub(from.max(start));
        }
    }
    free(map, ROOM);
    found == end - start
}
/// Ends the firmware's part. Gives the memory map: where, its length, and the size of
/// an entry.
pub fn leave() -> Option<(usize, usize, usize)> {
    const ROOM: usize = 256 << 10;
    let map = pages(ROOM, u32::MAX as usize)?;
    for _ in 0..8 {
        let (mut len, mut key, mut size, mut version) = (ROOM, 0usize, 0usize, 0u32);
        unsafe {
            if boot!(56, fn(*mut usize, usize, *mut usize, *mut usize, *mut u32), &mut len, map, &mut key, &mut size, &mut version) != 0 {
                return None;
            }
            // Refused if the map has changed since.
            if boot!(232, fn(Handle, usize), IMAGE, key) == 0 {
                return Some((map, len, size));
            }
        }
    }
    None
}
pub fn restart() -> ! {
    unsafe {
        let runtime: usize = at(SYSTEM, 88);
        at::<extern "efiapi" fn(u32, usize, usize, usize)>(runtime, 104)(0, 0, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}

pub struct Out;
impl fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            let t = [if c == '\n' { 13 } else { c as u16 }, if c == '\n' { 10 } else { 0 }, 0];
            unsafe {
                let out: usize = at(SYSTEM, 64);
                at::<extern "efiapi" fn(usize, *const u16) -> Status>(out, 8)(out, t.as_ptr());
            }
        }
        Ok(())
    }
}
#[macro_export]
macro_rules! say { ($($a:tt)*) => {{ use core::fmt::Write; let _ = $crate::efi::Out.write_fmt(format_args!("{}\n", format_args!($($a)*))); }} }

/// A disk, as the firmware shows it.
#[derive(Clone, Copy)]
pub struct Disk {
    io: usize,
    media: u32,
    pub sector: usize,
    pub last: u64, // the last sector
}
impl Disk {
    /// All that are whole, not a part of another.
    pub fn all() -> impl Iterator<Item = Disk> {
        all(&BLOCK_IO).iter().filter_map(|h| {
            let io = interface(*h, &BLOCK_IO)?;
            unsafe {
                let m: usize = at(io, 8);
                let (there, part) = (at::<u8>(m, 5) != 0, at::<u8>(m, 6) != 0);
                let d = Disk { io, media: at(m, 0), sector: at::<u32>(m, 12) as usize, last: at(m, 24) };
                (there && !part && [512, 1024, 2048, 4096].contains(&d.sector)).then_some(d)
            }
        })
    }
    /// Place and length in bytes, whole sectors. The memory begins at a page.
    pub fn read(&self, from: u64, to: usize, bytes: usize) -> bool {
        // Not every firmware can do more than this at once.
        const MOST: usize = 1 << 20;
        let read: extern "efiapi" fn(usize, u32, u64, usize, usize) -> Status = unsafe { at(self.io, 24) };
        (0..bytes).step_by(MOST).all(|n| {
            let len = MOST.min(bytes - n);
            read(self.io, self.media, (from + n as u64) / self.sector as u64, len.next_multiple_of(self.sector), to + n) == 0
        })
    }
    /// Writes and makes it safe.
    pub fn write(&self, to: u64, from: usize, bytes: usize) -> bool {
        unsafe {
            let write: extern "efiapi" fn(usize, u32, u64, usize, usize) -> Status = at(self.io, 32);
            let flush: extern "efiapi" fn(usize) -> Status = at(self.io, 40);
            write(self.io, self.media, to / self.sector as u64, bytes, from) == 0 && flush(self.io) == 0
        }
    }
}
