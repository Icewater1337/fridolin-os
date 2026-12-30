//! The partitions of a disk (GPT, from the public UEFI specification), and which
//! of them are ours. parts/table.go writes what is read here.
use super::disk::{self, Disk, Op, Request};
use crate::mm::PAGE;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// A part of a disk that can be used like a disk.
struct Part {
    on: Arc<dyn Disk>,
    start: u64,
    blocks: u64,
}
impl Disk for Part {
    fn blocks(&self) -> u64 {
        self.blocks
    }
    fn longest(&self) -> usize {
        self.on.longest()
    }
    fn sector(&self) -> usize {
        self.on.sector()
    }
    fn poll(&self) {
        self.on.poll()
    }
    fn send(&self, mut r: Request) {
        let len = if let Op::Forget(n) = r.op { n } else { r.pages.len() as u64 };
        if r.block.checked_add(len).is_none_or(|e| e > self.blocks) {
            return r.done.done(&r, false);
        }
        r.block += self.start;
        self.on.send(r)
    }
}
pub struct Found {
    pub number: usize,
    pub name: &'static str, // what it is to us, if anything
    pub part: Arc<dyn Disk>,
}
/// The checksum that tables of partitions use, CRC-32.
fn sum(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, x| (0..8).fold(c ^ *x as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
}
/// The table is there twice, at the beginning and at the end. The first whole one
/// counts: the disk's number and the list.
fn table(d: &Arc<dyn Disk>) -> Option<([u8; 16], Vec<u8>)> {
    let sector = d.sector();
    [1, d.blocks() * (PAGE / sector) as u64 - 1].into_iter().find_map(|at| {
        let mut head = disk::bytes_now(d, at * sector as u64, 512)?;
        let (want, sums, id) = (num(&head, 16, 4) as u32, num(&head, 88, 4) as u32, head[56..72].try_into().ok()?);
        head[16..20].fill(0);
        let (list, count, size) = (num(&head, 72, 8), num(&head, 80, 4), num(&head, 84, 4));
        if head[..8] != *b"EFI PART" || num(&head, 12, 4) != 92 || sum(&head[..92]) != want || size != 128 || count > 1024 || list > d.blocks() * 8 {
            return None;
        }
        let list = disk::bytes_now(d, list * sector as u64, count as usize * 128)?;
        if sum(&list) != sums {
            return None;
        }
        if at != 1 {
            println!("the table of partitions at the beginning of the disk is damaged, the one at its end is used");
        }
        Some((id, list))
    })
}
fn num(b: &[u8], at: usize, n: usize) -> u64 {
    b[at..at + n].iter().rev().fold(0, |v, x| v << 8 | *x as u64)
}
/// The number of a disk and its partitions.
pub fn find(d: &Arc<dyn Disk>) -> Option<([u8; 16], Vec<Found>)> {
    const KINDS: [([u8; 16], &[&str]); 4] = [
        (*b"\x28\x73\x2a\xc1\x1f\xf8\xd2\x11\xba\x4b\x00\xa0\xc9\x3e\xc9\x3b", &["loader"]),
        (*b"\xc9\x60\x39\x34\x35\x33\xe9\x40\x89\x67\x21\xad\x76\x85\xd7\xb8", &["state"]),
        (*b"\x69\x72\xd2\x6a\x7c\x9b\xc2\x4d\x9b\x11\x87\x13\x65\x8a\x58\xf0", &["system-a", "system-b"]),
        (*b"\xf5\x53\x03\xb8\x15\xed\xe3\x4d\xb4\x42\x29\x01\x7d\x68\x9c\x28", &["data"]),
    ];
    let sector = d.sector();
    let (id, list) = table(d)?;
    let mut out: Vec<Found> = Vec::new();
    for (i, e) in list.chunks_exact(128).enumerate() {
        let per = (PAGE / sector) as u64;
        let (start, end) = (num(e, 32, 8), num(e, 40, 8).saturating_add(1));
        // Those of others may begin anywhere; they are of no use here.
        if e[..16] == [0; 16] || start >= end || start % per != 0 || end / per > d.blocks() || i >= 15 {
            continue;
        }
        let names = KINDS.iter().find(|k| k.0 == e[..16]).map_or(&[][..], |k| k.1);
        let name = names.iter().copied().find(|n| out.iter().all(|f| f.name != *n)).unwrap_or("");
        out.push(Found { number: i + 1, name, part: Arc::new(Part { on: d.clone(), start: start / per, blocks: (end - start) / per }) });
    }
    Some((id, out))
}
/// The number that the loader gives for the disk it started from.
pub fn home() -> Option<[u8; 16]> {
    let s = crate::option("disk")?;
    let b: Vec<u8> = (0..s.len() / 2).filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    b.try_into().ok()
}
pub fn name(disk: &str, number: usize) -> String {
    // As usual: a letter between two numbers.
    let p = if disk.ends_with(|c: char| c.is_ascii_digit()) { "p" } else { "" };
    format!("{}{}{}", disk, p, number)
}
