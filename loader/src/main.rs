//! The loader: the first program of ours that runs. The firmware starts it from the
//! disk or the stick. It looks which of the two systems counts, loads that one's
//! kernel, and starts it. How a disk is divided, and what a system looks like, is
//! in parts/.
//!
//! An update never touches the loader, so it does as little as possible.
#![no_std]
#![no_main]
#![allow(static_mut_refs)]
#[macro_use]
mod efi;
mod start;
#[cfg(target_arch = "aarch64")]
mod tree;

use core::fmt::Write;
use efi::{at, Disk, Guid};

const PAGE: usize = 4096;
const STATE: Guid = efi::guid(0x343960c9, 0x3335, 0x40e9, [0x89, 0x67, 0x21, 0xad, 0x76, 0x85, 0xd7, 0xb8]);
const SYSTEM: Guid = efi::guid(0x6ad27269, 0x9b7c, 0x4dc2, [0x9b, 0x11, 0x87, 0x13, 0x65, 0x8a, 0x58, 0xf0]);

/// The checksum CRC-32C.
fn crc(b: &[u8]) -> u32 {
    static mut TABLE: [u32; 256] = [0; 256];
    let t = unsafe { &mut TABLE };
    if t[1] == 0 {
        for i in 0..256u32 {
            t[i as usize] = (0..8).fold(i, |c, _| if c & 1 != 0 { c >> 1 ^ 0x82f6_3b78 } else { c >> 1 });
        }
    }
    !b.iter().fold(!0, |c, x| c >> 8 ^ t[(c as u8 ^ x) as usize])
}
/// The one that tables of partitions use, CRC-32.
fn other_crc(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, x| (0..8).fold(c ^ *x as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
}
fn bytes(at: usize, len: usize) -> &'static mut [u8] {
    unsafe { core::slice::from_raw_parts_mut(at as *mut u8, len) }
}
fn up(n: usize) -> usize {
    n.next_multiple_of(PAGE)
}

/// The disk we were started from, and what of it matters here.
struct Home {
    disk: Disk,
    id: Guid,
    state: Option<u64>, // where it starts, in bytes
    slots: [(u64, u64); 2], // start and length, 0 if missing
}
/// The number of the partition that the firmware has read this program from.
fn origin() -> Option<Guid> {
    unsafe {
        let device: efi::Handle = at(efi::interface(efi::image(), &efi::LOADED_IMAGE)?, 24);
        let mut p = efi::interface(device, &efi::DEVICE_PATH)?;
        // A row of pieces, each with kind and length. A partition is kind 4, 1.
        while at::<u8>(p, 0) & 0x7f != 0x7f {
            if (at::<u8>(p, 0), at::<u8>(p, 1), at::<u8>(p, 41)) == (4, 1, 2) {
                return Some(at(p, 24));
            }
            p += (at::<u16>(p, 2) as usize).max(4);
        }
    }
    None
}
/// Reads the table of partitions: the disk's number and how many entries are in `buf`
/// now. It is there twice, in the second sector and in the last.
fn table(disk: &Disk, buf: usize) -> Option<(Guid, usize)> {
    [1, disk.last].into_iter().find_map(|place| unsafe {
        if !disk.read(place * disk.sector as u64, buf, disk.sector) || at::<[u8; 8]>(buf, 0) != *b"EFI PART" {
            return None;
        }
        let (want, sum, id) = (at::<u32>(buf, 16), at::<u32>(buf, 88), at(buf, 56));
        let (list, n, size) = (at::<u64>(buf, 72), at::<u32>(buf, 80) as usize, at::<u32>(buf, 84));
        bytes(buf + 16, 4).fill(0);
        let good = other_crc(bytes(buf, 92)) == want && size == 128 && n <= 128 && list <= disk.last;
        (good && disk.read(list * disk.sector as u64, buf, up(n * 128)) && other_crc(bytes(buf, n * 128)) == sum).then_some((id, n))
    })
}
fn look(disk: Disk, buf: usize, from: Option<Guid>) -> Option<Home> {
    unsafe {
        let (id, n) = table(&disk, buf)?;
        let mut h = Home { disk, id, state: None, slots: [(0, 0); 2] };
        let mut ours = from.is_none();
        for e in (0..n).map(|i| buf + i * 128) {
            let (kind, own): (Guid, Guid) = (at(e, 0), at(e, 16));
            let (start, end) = (at::<u64>(e, 32), at::<u64>(e, 40));
            ours |= Some(own) == from && kind != [0; 16];
            let place = (start * disk.sector as u64, end.saturating_sub(start).saturating_add(1) * disk.sector as u64);
            if kind == STATE {
                h.state = Some(place.0);
            } else if kind == SYSTEM {
                if let Some(s) = h.slots.iter_mut().find(|s| s.1 == 0) {
                    *s = place;
                }
            }
        }
        (ours && h.slots[0].1 != 0).then_some(h)
    }
}

/// Which slot counts: see parts/state.go.
#[derive(Clone, Copy)]
struct State {
    number: u64,
    current: u8,
    trial: u8,
    tries: u8,
    starts: u8,
    failed: u8,
}
impl State {
    fn read(h: &Home, buf: usize) -> Option<State> {
        let mut best: Option<State> = None;
        for i in 0..2 {
            if !h.disk.read(h.state? + i * PAGE as u64, buf, PAGE) {
                continue;
            }
            let b = bytes(buf, PAGE);
            let s = unsafe { State { number: at(buf, 8), current: b[16] & 1, trial: b[17], tries: b[18], starts: b[19], failed: b[20] } };
            if b[..8] == *b"FOSBOOT1" && crc(&b[..508]) == unsafe { at(buf, 508) } && best.is_none_or(|x| x.number < s.number) {
                best = Some(s);
            }
        }
        best
    }
    fn write(&mut self, h: &Home, buf: usize) -> bool {
        let Some(place) = h.state else { return false };
        self.number += 1;
        let place = place + self.number % 2 * PAGE as u64;
        let b = bytes(buf, PAGE);
        // Only over a state, or where nothing is.
        if !h.disk.read(place, buf, PAGE) || b[..8] != *b"FOSBOOT1" && b.iter().any(|x| *x != 0) {
            return false;
        }
        b.fill(0);
        b[..8].copy_from_slice(b"FOSBOOT1");
        b[8..16].copy_from_slice(&self.number.to_le_bytes());
        b[16..21].copy_from_slice(&[self.current, self.trial, self.tries, self.starts, self.failed]);
        let sum = crc(&b[..508]);
        b[508..512].copy_from_slice(&sum.to_le_bytes());
        h.disk.write(place, buf, PAGE)
    }
}

/// A system in memory: all of it, or what the kernel needs to find the rest.
pub struct Loaded {
    pub at: usize,
    pub len: usize,
}
impl Loaded {
    fn num(&self, o: usize) -> usize {
        unsafe { at::<u64>(self.at, o) as usize }
    }
    pub fn kernel(&self) -> &'static [u8] {
        bytes(self.at + self.num(88), self.num(96))
    }
    /// Length in memory, address to load it at, address to start it at.
    pub fn place(&self) -> (usize, usize, usize) {
        (self.num(104), self.num(112), self.num(120))
    }
    pub fn options(&self) -> &'static str {
        text(bytes(self.at + 184, 512))
    }
}
fn text(b: &'static [u8]) -> &'static str {
    let n = b.iter().position(|b| *b == 0).unwrap_or(b.len());
    core::str::from_utf8(&b[..n]).unwrap_or("")
}
/// Loads the system from a slot, all of it or only up to the image's table of files.
/// The order of its parts is in parts/system.go.
fn load(h: &Home, slot: usize, whole: bool) -> Result<Loaded, &'static str> {
    const ARCH: u32 = if cfg!(target_arch = "x86_64") { 62 } else { 183 };
    let (start, room) = h.slots[slot];
    if room == 0 {
        return Err("is not there");
    }
    let head = efi::pages(PAGE, usize::MAX).ok_or("finds no memory")?;
    if !h.disk.read(start, head, PAGE) {
        return Err("cannot be read");
    }
    let b = bytes(head, PAGE);
    let sum = u32::from_le_bytes(b[20..24].try_into().unwrap());
    b[20..24].fill(0);
    let good = b[..8] == *b"FOSSYS1\0" && crc(b) == sum;
    b[20..24].copy_from_slice(&sum.to_le_bytes());
    let l = Loaded { at: head, len: PAGE };
    if !good {
        return Err("is empty or damaged");
    }
    if unsafe { at::<u32>(head, 16) } != ARCH {
        return Err("is for another kind of processor");
    }
    let (total, sums, image, table) = (l.num(8), l.num(136), l.num(160), l.num(176));
    if total as u64 > room || l.num(88) != PAGE || sums != PAGE + up(l.num(96)) || image != sums + up(l.num(144)) || image.saturating_add(table) > total || l.num(144) < table / PAGE * 4 {
        return Err("is not possible");
    }
    let len = if whole { total } else { image + table };
    let all = efi::pages(len, usize::MAX).ok_or("does not fit into memory")?;
    if whole {
        say!("loading {} MB, this may take a minute", total >> 20);
    }
    if !h.disk.read(start, all, len) {
        return Err("cannot be read");
    }
    bytes(all, PAGE).copy_from_slice(b); // the one that was looked at
    efi::free(head, PAGE);
    let l = Loaded { at: all, len };
    let is = |b: &[u8], at: usize| crc(b) == u32::from_le_bytes(bytes(l.at + at, 4).try_into().unwrap());
    if !is(l.kernel(), 128) || !is(bytes(all + sums, l.num(144)), 152) || (0..table / PAGE).any(|i| !is(bytes(all + image + i * PAGE, PAGE), sums + 4 * i)) {
        return Err("is damaged");
    }
    Ok(l)
}

/// The options for the kernel, as one line of text.
pub struct Line([u8; 2048], usize);
impl Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.0.len() - 1 - self.1);
        self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
        self.1 += n;
        Ok(())
    }
}
impl Line {
    pub fn get(&self) -> &[u8] {
        &self.0[..self.1 + 1] // with a zero at its end
    }
}

/// The screen: address, width, height, pixels in a row in memory, and which color
/// comes first.
fn screen(line: &mut Line) {
    if cfg!(target_arch = "aarch64") {
        return; // there it can lie in memory that the kernel takes for free
    }
    let Some(g) = efi::first(&efi::GRAPHICS) else { return };
    unsafe {
        let mode: usize = at(g, 24);
        let info: usize = at(mode, 8);
        let kind: u32 = at(info, 12);
        let base: u64 = at(mode, 24);
        if kind < 2 && base != 0 {
            let _ = write!(line, " screen={:#x},{},{},{},{}", base, at::<u32>(info, 4), at::<u32>(info, 8), at::<u32>(info, 32), ["rgb", "bgr"][kind as usize]);
        }
    }
}

/// Decides what to start, and has it loaded.
fn choose(h: &Home, buf: usize) -> Result<(Loaded, usize), &'static str> {
    if h.state.is_none() {
        return load(h, 0, true).map(|l| (l, 0));
    }
    // Lost or never written: then the first slot that is whole.
    let mut s = State::read(h, buf).unwrap_or(State { number: 0, current: 0, trial: 0, tries: 0, starts: 0, failed: 0 });
    let old = s.current as usize;
    let try_it = |slot: usize| load(h, slot, false).map(|l| (l, slot)).inspect_err(|e| say!("system {} {}", ["a", "b"][slot], e));
    if s.trial != 0 {
        let new = (s.trial - 1 & 1) as usize;
        if s.tries > 0 {
            // Counted before it starts: whatever happens then, it is noted.
            s.tries -= 1;
            if s.write(h, buf) {
                say!("a new version is on trial");
                if let Ok(l) = try_it(new) {
                    return Ok(l);
                }
            }
        }
        say!("the new version did not work, back to the one before");
        (s.failed, s.trial, s.tries, s.starts) = (s.trial, 0, 0, 0);
    }
    s.starts = s.starts.saturating_add(1);
    let _ = s.write(h, buf); // started anyway: a disk that takes nothing may still be read
    if s.starts > 3 {
        // Breaks each time. Not for ever at full speed, and the other one may be better.
        say!("this system has not come up {} times in a row. It goes on in 5 minutes, or with any key", s.starts - 1);
        efi::watchdog(900);
        (0..3000).find(|_| {
            efi::pause(100);
            efi::key()
        });
        if s.starts % 2 == 0 {
            if let Ok(l) = try_it(old ^ 1) {
                return Ok(l);
            }
        }
    }
    try_it(old).or_else(|_| try_it(old ^ 1))
}

fn run() -> Result<(), &'static str> {
    efi::watchdog(600);
    let buf = efi::pages(16 * PAGE, u32::MAX as usize).ok_or("no memory")?;
    let from = origin();
    let h = Disk::all().find_map(|d| look(d, buf, from)).ok_or("there is no system on this disk")?;
    let (l, slot) = choose(&h, buf)?;
    static mut LINE: Line = Line([0; 2048], 0);
    let line = unsafe { &mut LINE };
    let _ = line.write_str(l.options());
    if let Some(s) = h.state {
        let _ = write!(line, " slot={} disk=", ["a", "b"][slot]);
        for b in h.id {
            let _ = write!(line, "{:02x}", b);
        }
        // Options that belong to this computer.
        if h.disk.read(s + 2 * PAGE as u64, buf, PAGE) {
            let b = bytes(buf, PAGE);
            if b[..8] == *b"FOSOPT1\0" && crc(&b[12..]) == u32::from_le_bytes(b[8..12].try_into().unwrap()) {
                let _ = write!(line, " {}", text(&b[12..]));
            }
        }
    } else {
        let _ = line.write_str(" stick");
    }
    screen(line);
    start::kernel(&l, line)
}

#[no_mangle]
extern "efiapi" fn start(image: efi::Handle, system: usize) -> efi::Status {
    unsafe { efi::init(image, system) };
    say!("fridolin-os loader {}", env!("CARGO_PKG_VERSION"));
    if let Err(e) = run() {
        say!("this does not start: {}", e);
        say!("the firmware goes on in 30 seconds, or with any key");
        (0..300).find(|_| {
            efi::pause(100);
            efi::key()
        });
    }
    1 << 63 | 1 // "load error": the firmware tries what is next in its list
}

#[panic_handler]
fn panic(i: &core::panic::PanicInfo) -> ! {
    say!("the loader broke: {}", i);
    efi::pause(30_000);
    efi::restart()
}
