//! Finds the devices on the PCI bus. The layout of their description is from
//! the public PCI Express specification: every device has 4 KB of registers
//! in one large window of memory.
use crate::arch;
use crate::sync::Global;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// What the machine says about its bus.
pub struct Host {
    pub base: usize, // of the window with the descriptions
    pub buses: usize,
    pub free: (usize, usize), // addresses to give to devices, if nobody did so before us
}
pub struct Device {
    regs: usize,
    pub slot: usize,
    pub kind: (u16, u16), // maker and product
    pub sub: u16,
    pub class: u32, // what it does, in three steps
    pub bars: [(usize, usize); 6], // address in the kernel, length
}
pub trait Interrupt: Send + Sync {
    /// Something may have happened. Devices can share an interrupt.
    fn interrupt(&self);
}

pub fn r8(a: usize) -> u8 {
    unsafe { arch::device_read(a, 1) as u8 }
}
pub fn r16(a: usize) -> u16 {
    unsafe { arch::device_read(a, 2) as u16 }
}
pub fn r32(a: usize) -> u32 {
    unsafe { arch::device_read(a, 4) }
}
pub fn w8(a: usize, v: u8) {
    unsafe { arch::device_write(a, 1, v as u32) }
}
pub fn w16(a: usize, v: u16) {
    unsafe { arch::device_write(a, 2, v as u32) }
}
pub fn w32(a: usize, v: u32) {
    unsafe { arch::device_write(a, 4, v) }
}

/// All devices, with addresses assigned.
pub fn find() -> Vec<Device> {
    let mut out = Vec::new();
    if let Some(mut h) = arch::pci_host() {
        let regs = arch::map_device(h.base, h.buses << 20);
        scan(regs, 0, &mut h, &mut out);
    }
    out
}
fn scan(base: usize, bus: usize, h: &mut Host, out: &mut Vec<Device>) {
    for n in 0..256 {
        let regs = base + (bus << 20 | n << 12);
        // Only a device with several functions has any besides the first.
        if n % 8 != 0 && (r16(regs - (n % 8 << 12)) == 0xffff || r8(regs - (n % 8 << 12) + 14) & 0x80 == 0) {
            continue;
        }
        if r16(regs) == 0xffff {
            continue;
        }
        let class = r32(regs + 8) >> 8;
        // Virtual ones, fast disks, wired network, USB.
        let wanted = r16(regs) == 0x1af4 || [0x0108, 0x0200].contains(&(class >> 8)) || class == 0x0c0330;
        match r8(regs + 14) & 0x7f {
            0 if !wanted => {
                // Nobody here talks to it, so it leaves our memory alone, whatever the
                // firmware did with it. Only the screen stays as it is.
                if class >> 16 != 3 && class >> 16 != 6 {
                    w16(regs + 4, r16(regs + 4) & !4);
                }
            }
            0 => out.push(Device {
                regs,
                slot: n >> 3,
                kind: (r16(regs), r16(regs + 2)),
                sub: r16(regs + 0x2e),
                class,
                bars: bars(regs, h),
            }),
            1 => {
                // A bridge to a further bus, numbered by the firmware.
                let next = r8(regs + 0x19) as usize;
                if next > bus && next < h.buses {
                    scan(base, next, h, out);
                }
            }
            _ => {}
        }
    }
}
fn bars(regs: usize, h: &mut Host) -> [(usize, usize); 6] {
    let mut bars = [(0, 0); 6];
    let command = r16(regs + 4);
    w16(regs + 4, command & !3); // silent while its addresses are changed
    let mut i = 0;
    while i < 6 {
        let at = regs + 0x10 + 4 * i;
        let low = r32(at);
        if low & 1 != 0 {
            i += 1; // ports of old PCs are not used here
            continue;
        }
        let wide = low >> 1 & 3 == 2 && i < 5;
        let high = if wide { r32(at + 4) } else { 0 };
        w32(at, u32::MAX);
        let mut mask = (r32(at) & !15) as usize | 0xffff_ffff << 32;
        if wide {
            w32(at + 4, u32::MAX);
            mask = mask & 0xffff_ffff | (r32(at + 4) as usize) << 32;
        }
        let len = (!mask).wrapping_add(1);
        let mut pa = (low & !15) as usize | (high as usize) << 32;
        if mask as u32 != 0 && len != 0 {
            if pa == 0 {
                pa = h.free.0.next_multiple_of(len);
                if pa + len <= h.free.1 {
                    h.free.0 = pa + len;
                } else {
                    pa = 0;
                }
            }
            if pa != 0 {
                bars[i] = (arch::map_device(pa, len), len);
            }
        }
        w32(at, pa as u32 | low & 15);
        if wide {
            w32(at + 4, (pa >> 32) as u32);
        }
        i += 1 + wide as usize;
    }
    w16(regs + 4, command | 6); // its memory answers, and it may use ours
    bars
}
impl Device {
    /// The places of its extra descriptions with this number.
    pub fn caps(&self, id: u8) -> Vec<usize> {
        let mut out = Vec::new();
        if r16(self.regs + 6) & 0x10 != 0 {
            let mut at = r8(self.regs + 0x34) as usize & !3;
            for _ in 0..48 {
                if at < 0x40 {
                    break;
                }
                if r8(self.regs + at) == id {
                    out.push(self.regs + at);
                }
                at = r8(self.regs + at + 1) as usize & !3;
            }
        }
        out
    }
    /// Lets the device interrupt us. Its interrupts are signs that something
    /// may have happened, whichever way they come.
    pub fn start(&self, who: Arc<dyn Interrupt>) {
        let mut command = r16(self.regs + 4);
        // Where its table is: in one of its pieces of memory, says the device.
        let place = |c: &usize| self.bars.get(r32(c + 4) as usize & 7).filter(|b| b.0 != 0).map(|b| (*c, b.0));
        let line = match (arch::message_line(), self.caps(17).first().and_then(place)) {
            // Written to memory, all of them to the same place.
            (Some(line), Some((c, bar))) => {
                let (at, n) = (r32(c + 4), (r16(c + 2) & 0x7ff) as usize + 1);
                let table = bar + (at & !7) as usize;
                let (address, data) = arch::message(line);
                for i in 0..n {
                    let e = table + 16 * i;
                    w32(e, address as u32);
                    w32(e + 4, (address >> 32) as u32);
                    w32(e + 8, data);
                    w32(e + 12, 0);
                }
                command |= 1 << 10; // not over the old lines as well
                w16(self.regs + 4, command);
                w16(c + 2, 0x8000);
                line
            }
            // The older way for the same, with one message.
            (Some(line), None) if !self.caps(5).is_empty() => {
                let c = self.caps(5)[0];
                let (address, data) = arch::message(line);
                let wide = r16(c + 2) & 0x80 != 0;
                w32(c + 4, address as u32);
                if wide {
                    w32(c + 8, (address >> 32) as u32);
                }
                w16(c + if wide { 12 } else { 8 }, data as u16);
                command |= 1 << 10;
                w16(self.regs + 4, command);
                w16(c + 2, r16(c + 2) & !0x70 | 1);
                line
            }
            // Or over one of four lines that devices share.
            _ => arch::pci_line(self.slot, r8(self.regs + 0x3d) as usize),
        };
        w16(self.regs + 4, command);
        listen(line, who);
        arch::enable_line(line);
    }
}
pub fn listen(line: usize, who: Arc<dyn Interrupt>) {
    LINES.get().push((line, who));
}
static LINES: Global<Vec<(usize, Arc<dyn Interrupt>)>> = Global::new(Vec::new());
pub fn interrupt(line: usize) {
    let _all = crate::mm::frame::no_charge();
    for (l, who) in LINES.get().iter() {
        if *l == line {
            who.interrupt();
        }
    }
}
