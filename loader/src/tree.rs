//! The device tree: how a machine with an ARM processor is described to a system, from
//! the public specification (devicetree.org). All numbers begin with the highest byte.
use crate::{bytes, efi, efi::at, PAGE};

const NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROPERTY: u32 = 3;
const NOTHING: u32 = 4;
const END: u32 = 9;

struct Out {
    b: &'static mut [u8],
    at: usize,
}
impl Out {
    fn add(&mut self, x: &[u8]) {
        self.b[self.at..self.at + x.len()].copy_from_slice(x);
        self.at += x.len();
    }
    fn num(&mut self, n: u32) {
        self.add(&n.to_be_bytes());
    }
    fn even(&mut self) {
        self.at = self.at.next_multiple_of(4);
    }
}
fn num(from: usize, o: usize) -> usize {
    u32::from_be(unsafe { at(from, o) }) as usize
}
fn name(from: usize) -> &'static [u8] {
    let n = (0..256).find(|i| unsafe { at::<u8>(from, *i) } == 0).unwrap_or(0);
    bytes(from, n)
}

/// A copy of the tree with these words for the system in its part "chosen", in the
/// place of those that are there. Gives the address and the length.
pub fn with(old: usize, new: &[(&[u8], &[u8])]) -> Result<(usize, usize), &'static str> {
    if old == 0 || num(old, 0) != 0xd00d_feed || num(old, 20) < 16 {
        return Err("the firmware has no device tree");
    }
    let (total, nodes, names, kept) = (num(old, 4), old + num(old, 8), old + num(old, 12), old + num(old, 16));
    let room = total + 2 * PAGE + new.iter().map(|w| w.0.len() + w.1.len() + 32).sum::<usize>();
    let place = efi::pages(room, usize::MAX).ok_or("no memory")?;
    let b = bytes(place, room.next_multiple_of(PAGE));
    b.fill(0);
    let mut out = Out { b, at: 40 };
    // Memory that is not to be used: pairs of numbers, up to a pair of zeros.
    let pairs = (0..).find(|i| unsafe { at::<[u64; 2]>(kept, 16 * i) } == [0; 2]).unwrap_or(0);
    out.add(bytes(kept, 16 * (pairs + 1)));
    let begin = out.at;
    let (mut p, mut depth, mut inside, mut done) = (nodes, 0, false, false);
    let put = |out: &mut Out| {
        let mut to = num(old, 32);
        for (n, v) in new {
            out.num(PROPERTY);
            out.num(v.len() as u32);
            out.num(to as u32);
            out.add(v);
            out.even();
            to += n.len() + 1;
        }
    };
    loop {
        let kind = num(p, 0) as u32;
        let start = p;
        p += 4;
        match kind {
            NODE => {
                let n = name(p);
                p += (n.len() + 1).next_multiple_of(4);
                depth += 1;
                out.add(bytes(start, p - start));
                if depth == 2 && n == b"chosen" && !done {
                    put(&mut out);
                    (inside, done) = (true, true);
                }
                continue;
            }
            END_NODE => {
                if depth == 1 && !done {
                    // There was none.
                    out.num(NODE);
                    out.add(b"chosen\0\0");
                    put(&mut out);
                    out.num(END_NODE);
                }
                inside &= depth != 2;
                depth -= 1;
            }
            PROPERTY => {
                let n = name(names + num(p, 4));
                p += 8 + num(p, 0).next_multiple_of(4);
                if inside && depth == 2 && new.iter().any(|w| w.0 == n) {
                    continue;
                }
            }
            NOTHING => {}
            END => {
                out.num(END);
                break;
            }
            _ => return Err("the device tree is not understood"),
        }
        if p - nodes > total {
            return Err("the device tree has no end");
        }
        out.add(bytes(start, p - start));
    }
    let after = out.at;
    out.add(bytes(names, num(old, 32)));
    for (n, _) in new {
        out.add(n);
        out.add(&[0]);
    }
    let len = out.at;
    out.at = 0;
    for x in [0xd00d_feed, len, begin, after, 40, 17, 16, num(old, 28), len - after, after - begin] {
        out.num(x as u32);
    }
    Ok((place, len))
}
