//! Between the network cards and TCP and UDP: Ethernet, who has which address
//! (ARP, RFC 826; neighbours, RFC 4861), IPv4 (RFC 791) and IPv6 (RFC 8200),
//! addresses a router announces (RFC 4862), and ICMP.
//!
//! IPv4 addresses are written as ::ffff:a.b.c.d everywhere above the packets.
//! Everything here runs with no other lock held or from the interrupt of a
//! card, and never sleeps. What does not fit or is not understood is dropped.
use super::{inet, tcp};
use crate::errno::*;
use crate::mm::frame::Frame;
use crate::mm::PAGE;
use crate::sync::{Mutex, Var};
use crate::time::{self, Alarm, What};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

pub type Ip = [u8; 16];
pub type Mac = [u8; 6];
pub const TCP: u8 = 6;
pub const UDP: u8 = 17;
const ICMP: u8 = 1;
const ICMP6: u8 = 58;
/// How much a card may write into a page.
pub const PAGE_ROOM: usize = 2048;
const ETHER: usize = 14;
const IP4: u16 = 0x0800;
const ARP: u16 = 0x0806;
const IP6: u16 = 0x86dd;
const EVERYBODY: Mac = [0xff; 6];
const SECOND: u64 = 1_000_000_000;

pub trait Card: Send + Sync {
    fn mac(&self) -> Mac;
    /// Takes a page with a packet of `len` bytes. False if it is dropped.
    fn send(&self, f: Frame, len: usize) -> bool;
}
/// One of our own addresses.
#[derive(Clone, Debug)]
pub struct Own {
    pub ip: Ip,
    pub prefix: u8, // counted in 128 bits
    pub until: u64,
    /// Not to be used yet: somebody else may have it.
    pub trial: Option<u64>,
}
struct Neighbor {
    mac: Option<Mac>,
    heard: u64, // when it last said so itself
    asked: u64,
    tries: u8,
    waiting: Vec<(Frame, usize)>,
}
#[derive(Clone, Copy)]
pub struct Counts {
    pub rx: u64,
    pub rx_bytes: u64,
    pub tx: u64,
    pub tx_bytes: u64,
    pub bad: u64,
    pub dropped: u64,
}
pub struct Interface {
    pub name: String,
    pub index: u32,
    pub mac: Mac,
    card: Arc<dyn Card>,
    pub mtu: Var<usize>,
    pub own: Mutex<Vec<Own>>,
    /// Ways out: address of the router, and until when it is one.
    pub routers: Mutex<Vec<(Ip, u64)>>,
    neighbors: Mutex<BTreeMap<Ip, Neighbor>>,
    pub counts: Var<Counts>,
    /// Name servers a router announced (RFC 8106).
    pub names: Mutex<Vec<(Ip, u64)>>,
    asked: Var<(u64, u8)>, // for routers: when, how often
}
static ALL: Mutex<Vec<Arc<Interface>>> = Mutex::new(Vec::new());
/// Smaller packets some way asked for: address, size, until when.
static NARROW: Mutex<BTreeMap<Ip, (usize, u64)>> = Mutex::new(BTreeMap::new());

pub fn all() -> Vec<Arc<Interface>> {
    ALL.lock().clone()
}
pub fn named(name: &str) -> Option<Arc<Interface>> {
    ALL.lock().iter().find(|i| i.name == name).cloned()
}

// ---- addresses ----
pub const fn v4(a: [u8; 4]) -> Ip {
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, a[0], a[1], a[2], a[3]]
}
pub fn is4(a: &Ip) -> bool {
    a[..12] == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff]
}
fn four(a: &Ip) -> [u8; 4] {
    a[12..].try_into().unwrap()
}
const EVERY4: Ip = v4([255; 4]);
const NONE4: Ip = v4([0; 4]);
const NONE6: Ip = [0; 16];
fn same_net(a: &Ip, b: &Ip, prefix: u8) -> bool {
    let (x, y) = (u128::from_be_bytes(*a), u128::from_be_bytes(*b));
    prefix == 0 || (x ^ y) >> (128 - prefix.min(128) as u32) == 0
}
fn link_local(a: &Ip) -> bool {
    a[0] == 0xfe && a[1] & 0xc0 == 0x80
}
pub fn multicast(a: &Ip) -> bool {
    if is4(a) {
        a[12] & 0xf0 == 0xe0
    } else {
        a[0] == 0xff
    }
}
/// The last address of an IPv4 network means all of them.
fn broadcast(o: &Own, a: &Ip) -> bool {
    is4(a) && (*a == EVERY4 || o.prefix < 127 && is4(&o.ip) && same_net(&o.ip, a, o.prefix) && u128::from_be_bytes(*a) | (u128::MAX << (128 - o.prefix as u32)) == u128::MAX)
}
/// The group a neighbour with this address listens to.
fn solicited(a: &Ip) -> Ip {
    [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, a[13], a[14], a[15]]
}
const ALL_NODES: Ip = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
const ALL_ROUTERS: Ip = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
/// Is this one of ours, on any card? Loopback is not asked about here.
pub fn ours(a: &Ip) -> bool {
    all().iter().any(|i| i.own.lock().iter().any(|o| o.ip == *a))
}

// ---- checksums ----
/// Adds up 16-bit words, high byte first.
fn sum(mut b: &[u8], start: u32) -> u32 {
    let mut s = start as u64;
    while b.len() >= 8 {
        let v = u64::from_be_bytes(b[..8].try_into().unwrap());
        s += (v >> 32) + (v & 0xffff_ffff);
        b = &b[8..];
    }
    while b.len() >= 2 {
        s += u16::from_be_bytes([b[0], b[1]]) as u64;
        b = &b[2..];
    }
    if let Some(x) = b.first() {
        s += (*x as u64) << 8;
    }
    while s > 0xffff {
        s = (s & 0xffff) + (s >> 16);
    }
    s as u32
}
fn over(src: &Ip, dst: &Ip, proto: u8, len: usize) -> u32 {
    let (a, b) = if is4(src) { (&src[12..], &dst[12..]) } else { (&src[..], &dst[..]) };
    sum(a, sum(b, proto as u32 + (len >> 16) as u32 + (len & 0xffff) as u32))
}

// ---- out ----
#[derive(Clone)]
pub struct Route {
    pub card: Arc<Interface>,
    pub src: Ip,
    next: Ip,
    pub mtu: usize,
}
impl Route {
    /// Would this go to everybody on the wire?
    pub fn everybody(&self, to: &Ip) -> bool {
        *to == EVERY4 || self.card.own.lock().iter().any(|o| broadcast(o, to))
    }
}
impl Interface {
    /// Which of our addresses goes with this one?
    fn source(&self, to: &Ip) -> Option<Ip> {
        let l = self.own.lock();
        let fits = |o: &&Own| is4(&o.ip) == is4(to) && o.trial.is_none() && (is4(to) || link_local(&o.ip) == (link_local(to) || multicast(to) && to[1] & 0xf <= 2));
        l.iter().filter(fits).find(|o| same_net(&o.ip, to, o.prefix)).or_else(|| l.iter().find(fits)).map(|o| o.ip)
    }
    fn near(&self, to: &Ip) -> bool {
        multicast(to) || !is4(to) && link_local(to) || self.own.lock().iter().any(|o| is4(&o.ip) == is4(to) && o.prefix < 128 && same_net(&o.ip, to, o.prefix) || broadcast(o, to))
    }
    fn router(&self, to: &Ip) -> Option<Ip> {
        self.routers.lock().iter().find(|r| is4(&r.0) == is4(to)).map(|r| r.0)
    }
}
/// The way to an address. `from` and `card` if the caller insists on them.
pub fn route(to: &Ip, from: Option<Ip>, card: Option<&str>) -> Res<Route> {
    let mut l = all();
    l.retain(|i| card.is_none_or(|c| i.name == c) && from.is_none_or(|f| f == NONE4 || i.own.lock().iter().any(|o| o.ip == f)));
    let (card, next) = if *to == EVERY4 {
        (l.first().cloned().ok_or(ENETUNREACH)?, *to)
    } else if let Some(i) = l.iter().find(|i| i.near(to)) {
        (i.clone(), *to)
    } else {
        l.iter().find_map(|i| i.router(to).map(|r| (i.clone(), r))).ok_or(ENETUNREACH)?
    };
    let src = match from.or_else(|| card.source(to)) {
        Some(s) => s,
        None if *to == EVERY4 => NONE4, // how else to ask for an address
        None => return Err(EADDRNOTAVAIL),
    };
    let narrow = NARROW.lock().get(to).filter(|n| n.1 > time::now()).map_or(usize::MAX, |n| n.0);
    let mtu = card.mtu.get().min(narrow);
    Ok(Route { card, src, next, mtu })
}
/// Sends `len` bytes of protocol `proto`. `write` fills them in; the checksum
/// goes to the place `check` in them.
pub fn send(r: &Route, to: &Ip, proto: u8, hops: u8, len: usize, check: usize, write: impl FnOnce(&mut [u8])) -> Res<()> {
    let head = ETHER + if is4(to) { 20 } else { 40 };
    if head + len > PAGE || head - ETHER + len > r.mtu {
        return Err(EMSGSIZE);
    }
    let f = Frame::new().ok_or(ENOBUFS)?;
    let b = unsafe { core::slice::from_raw_parts_mut(f.ptr(), head + len) };
    let (h, body) = b.split_at_mut(head);
    write(body);
    if proto != ICMP {
        body[check..check + 2].fill(0);
        let c = !sum(body, over(&r.src, to, proto, len)) as u16;
        // For UDP zero would mean "no checksum".
        body[check..check + 2].copy_from_slice(&if c == 0 && proto == UDP { 0xffff } else { c }.to_be_bytes());
    } else {
        body[check..check + 2].fill(0);
        let c = !sum(body, 0) as u16;
        body[check..check + 2].copy_from_slice(&c.to_be_bytes());
    }
    let kind = if is4(to) {
        let h = &mut h[ETHER..];
        h[0] = 0x45;
        h[1] = 0;
        h[2..4].copy_from_slice(&((20 + len) as u16).to_be_bytes());
        h[4..6].copy_from_slice(&[0, 0]);
        h[6..8].copy_from_slice(&[0x40, 0]); // never in pieces
        h[8] = hops;
        h[9] = proto;
        h[10..12].fill(0);
        h[12..16].copy_from_slice(&r.src[12..]);
        h[16..20].copy_from_slice(&to[12..]);
        let c = !sum(h, 0) as u16;
        h[10..12].copy_from_slice(&c.to_be_bytes());
        IP4
    } else {
        let h = &mut h[ETHER..];
        h[..4].copy_from_slice(&[0x60, 0, 0, 0]);
        h[4..6].copy_from_slice(&(len as u16).to_be_bytes());
        h[6] = proto;
        h[7] = hops;
        h[8..24].copy_from_slice(&r.src);
        h[24..40].copy_from_slice(to);
        IP6
    };
    h[6..12].copy_from_slice(&r.card.mac);
    h[12..14].copy_from_slice(&kind.to_be_bytes());
    r.card.forward(&r.next, f, head + len);
    Ok(())
}
impl Interface {
    fn transmit(&self, mac: &Mac, f: Frame, len: usize) {
        unsafe { core::ptr::copy_nonoverlapping(mac.as_ptr(), f.ptr(), 6) };
        let mut c = self.counts.get();
        if self.card.send(f, len) {
            c.tx += 1;
            c.tx_bytes += len as u64;
        } else {
            c.dropped += 1;
        }
        self.counts.set(c);
    }
    /// Finds out the hardware address for `next` and sends the packet there,
    /// now or when it is known.
    fn forward(&self, next: &Ip, f: Frame, len: usize) {
        if is4(next) && multicast(next) {
            return self.transmit(&[1, 0, 0x5e, next[13] & 0x7f, next[14], next[15]], f, len);
        }
        if multicast(next) {
            return self.transmit(&[0x33, 0x33, next[12], next[13], next[14], next[15]], f, len);
        }
        if self.own.lock().iter().any(|o| broadcast(o, next)) || *next == EVERY4 {
            return self.transmit(&EVERYBODY, f, len);
        }
        let now = time::now();
        let mut l = self.neighbors.lock();
        if l.len() >= 1024 && !l.contains_key(next) {
            // Somebody makes us ask for ever new ones: the oldest goes.
            if let Some(k) = l.iter().min_by_key(|e| e.1.heard.max(e.1.asked)).map(|e| *e.0) {
                l.remove(&k);
            }
        }
        let n = l.entry(*next).or_insert(Neighbor { mac: None, heard: 0, asked: 0, tries: 0, waiting: Vec::new() });
        // Known, but from long ago: used, and asked again.
        let ask = (n.mac.is_none() || now - n.heard > 30 * SECOND) && now - n.asked >= SECOND || n.asked == 0;
        if ask {
            n.asked = now;
            n.tries = n.tries.saturating_add(1);
        }
        let known = n.mac;
        if let Some(mac) = known {
            drop(l);
            self.transmit(&mac, f, len);
        } else {
            if n.waiting.len() >= 32 {
                n.waiting.remove(0);
            }
            n.waiting.push((f, len));
            drop(l);
        }
        if ask {
            self.ask(next);
        }
        ticking();
    }
    /// "Who has this address?"
    fn ask(&self, ip: &Ip) {
        if is4(ip) {
            let Some(src) = self.source(ip) else { return };
            self.arp(1, &EVERYBODY, &src, &[0; 6], ip);
        } else {
            let Some(src) = self.source(ip) else { return };
            self.solicit(ip, src);
        }
    }
    fn arp(&self, op: u16, to: &Mac, src: &Ip, mac: &Mac, ip: &Ip) {
        let Some(f) = Frame::zeroed() else { return };
        let b = unsafe { core::slice::from_raw_parts_mut(f.ptr(), 60) };
        b[6..12].copy_from_slice(&self.mac);
        b[12..14].copy_from_slice(&ARP.to_be_bytes());
        b[14..20].copy_from_slice(&[0, 1, 8, 0, 6, 4]);
        b[20..22].copy_from_slice(&op.to_be_bytes());
        b[22..28].copy_from_slice(&self.mac);
        b[28..32].copy_from_slice(&src[12..]);
        b[32..38].copy_from_slice(mac);
        b[38..42].copy_from_slice(&ip[12..]);
        self.transmit(to, f, 60);
    }
    fn icmp6(self: &Arc<Self>, src: Ip, to: &Ip, body: &[u8]) {
        let r = Route { card: self.clone(), src, next: *to, mtu: self.mtu.get() };
        let _ = send(&r, to, ICMP6, 255, body.len(), 2, |b| b.copy_from_slice(body));
    }
    fn solicit(&self, ip: &Ip, src: Ip) {
        let Some(me) = named(&self.name) else { return };
        let mut b = vec![135, 0, 0, 0, 0, 0, 0, 0];
        b.extend_from_slice(ip);
        if src != NONE6 {
            b.extend_from_slice(&[1, 1]);
            b.extend_from_slice(&self.mac);
        }
        me.icmp6(src, &solicited(ip), &b);
    }
    /// A neighbour told us its hardware address.
    fn learn(&self, ip: &Ip, mac: Mac, new: bool) {
        if mac[0] & 1 != 0 {
            return;
        }
        let mut l = self.neighbors.lock();
        if !new && !l.contains_key(ip) || l.len() >= 1024 {
            return;
        }
        let n = l.entry(*ip).or_insert(Neighbor { mac: None, heard: 0, asked: 1, tries: 0, waiting: Vec::new() });
        (n.mac, n.heard, n.tries) = (Some(mac), time::now(), 0);
        let out = core::mem::take(&mut n.waiting);
        drop(l);
        for (f, len) in out {
            self.transmit(&mac, f, len);
        }
    }
    pub fn give(self: &Arc<Self>, ip: Ip, prefix: u8, until: u64) {
        let mut l = self.own.lock();
        if let Some(o) = l.iter_mut().find(|o| o.ip == ip) {
            (o.prefix, o.until) = (prefix, until);
            return;
        }
        if l.len() >= 64 {
            return;
        }
        let trial = (!is4(&ip)).then(|| time::now() + SECOND);
        l.push(Own { ip, prefix, until, trial });
        drop(l);
        if is4(&ip) {
            // Whoever knew the address from before should know the new owner.
            self.arp(1, &EVERYBODY, &ip, &[0; 6], &ip);
        } else {
            self.solicit(&ip, NONE6);
        }
        ticking();
    }
    fn list(&self) -> Vec<(Ip, Option<Mac>)> {
        self.neighbors.lock().iter().map(|(k, v)| (*k, v.mac)).collect()
    }
}
/// With the card's own number in it (RFC 4291, appendix A).
fn from_mac(net: &Ip, m: &Mac) -> Ip {
    let mut a = *net;
    a[8..].copy_from_slice(&[m[0] ^ 2, m[1], m[2], 0xff, 0xfe, m[3], m[4], m[5]]);
    a
}

// ---- in ----
pub fn input(card: &Arc<dyn Card>, b: &[u8]) {
    let Some(i) = ALL.lock().iter().find(|i| Arc::ptr_eq(&i.card, card)).cloned() else { return };
    let mut c = i.counts.get();
    c.rx += 1;
    c.rx_bytes += b.len() as u64;
    i.counts.set(c);
    if i.packet(b).is_none() {
        let mut c = i.counts.get();
        c.bad += 1;
        i.counts.set(c);
    }
}
fn at16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn at32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn ip6_at(b: &[u8], o: usize) -> Option<Ip> {
    b.get(o..o + 16)?.try_into().ok()
}
/// One received packet, as far as the protocols above need to know it.
pub struct Packet<'a> {
    pub src: Ip,
    pub dst: Ip,
    pub body: &'a [u8],
    /// The packet from its IP header on, to be quoted in an answer.
    whole: &'a [u8],
    hops: u8,
    /// It came to this machine alone, not to everybody.
    pub mine: bool,
}
impl Interface {
    /// None if there is something wrong with it.
    fn packet(self: &Arc<Self>, b: &[u8]) -> Option<()> {
        if b[..6] != self.mac && b[0] & 1 == 0 || b[6..12] == self.mac {
            return Some(()); // for somebody else, or our own
        }
        let body = &b[ETHER..];
        match at16(b, 12)? {
            ARP => self.arp_in(body),
            IP4 => self.ip4(body),
            IP6 => self.ip6(body, &b[6..12]),
            _ => Some(()),
        }
    }
    fn arp_in(&self, b: &[u8]) -> Option<()> {
        if b.len() < 28 || b[..6] != [0, 1, 8, 0, 6, 4] {
            return None;
        }
        let mac: Mac = b[8..14].try_into().ok()?;
        let (from, to) = (v4(b[14..18].try_into().ok()?), v4(b[24..28].try_into().ok()?));
        let mine = self.own.lock().iter().any(|o| o.ip == to);
        if from != NONE4 && !self.own.lock().iter().any(|o| o.ip == from) && self.near(&from) {
            self.learn(&from, mac, mine);
        }
        if mine && at16(b, 6)? == 1 {
            self.arp(2, &mac, &to, &mac, &from);
        }
        Some(())
    }
    fn ip4(self: &Arc<Self>, b: &[u8]) -> Option<()> {
        let head = (*b.first()? & 15) as usize * 4;
        let len = at16(b, 2)? as usize;
        if b[0] >> 4 != 4 || head < 20 || len < head || b.len() < len || sum(&b[..head], 0) != 0xffff {
            return None;
        }
        let (src, dst) = (v4(b[12..16].try_into().ok()?), v4(b[16..20].try_into().ok()?));
        let (mine, group) = {
            let l = self.own.lock();
            // Without an address yet, it may be the answer to our question.
            let none = !l.iter().any(|o| is4(&o.ip)) && b[9] == UDP && !matches!(dst[12], 0 | 127);
            (l.iter().any(|o| o.ip == dst) || none && !multicast(&dst) && dst != EVERY4, dst == EVERY4 || multicast(&dst) || l.iter().any(|o| broadcast(o, &dst)))
        };
        if !mine && !group {
            return Some(());
        }
        // Nobody real sends from these.
        if multicast(&src) || src == EVERY4 || src[12] == 127 || ours(&src) {
            return None;
        }
        if at16(b, 6)? & 0x3fff != 0 {
            let mut c = self.counts.get();
            c.dropped += 1; // in pieces: we ask senders not to do that
            self.counts.set(c);
            return Some(());
        }
        let p = Packet { src, dst, body: &b[head..len], whole: &b[..len], hops: b[8], mine };
        match b[9] {
            ICMP => self.icmp4_in(&p),
            k => p.up(k),
        }
    }
    fn ip6(self: &Arc<Self>, b: &[u8], from: &[u8]) -> Option<()> {
        if b.len() < 40 || b[0] >> 4 != 6 || b.len() < 40 + at16(b, 4)? as usize {
            return None;
        }
        let whole = &b[..40 + at16(b, 4)? as usize];
        let (src, dst) = (ip6_at(b, 8)?, ip6_at(b, 24)?);
        let mine = self.own.lock().iter().any(|o| o.ip == dst);
        let group = dst == ALL_NODES || self.own.lock().iter().any(|o| solicited(&o.ip) == dst);
        if !mine && !group {
            return Some(());
        }
        let one = u128::from_be_bytes(src) == 1;
        if multicast(&src) || is4(&src) || is4(&dst) || one || ours(&src) {
            return None;
        }
        // Extra headers before the contents.
        let (mut kind, mut at) = (b[6], 40);
        for _ in 0..8 {
            match kind {
                0 | 60 | 43 => {
                    if kind == 43 && *whole.get(at + 3)? != 0 {
                        return None; // it wants to travel on from here
                    }
                    let n = *whole.get(at + 1)? as usize;
                    (kind, at) = (*whole.get(at)?, at + 8 + 8 * n);
                }
                _ => break,
            }
        }
        let p = Packet { src, dst, body: whole.get(at..)?, whole, hops: b[7], mine };
        match kind {
            ICMP6 => self.icmp6_in(&p, from.try_into().ok()?),
            k => p.up(k),
        }
    }
    fn icmp4_in(self: &Arc<Self>, p: &Packet) -> Option<()> {
        let b = p.body;
        if b.len() < 8 || sum(b, 0) != 0xffff {
            return None;
        }
        match b[0] {
            8 if p.mine && allowed() => {
                let r = route(&p.src, Some(p.dst), None).ok()?;
                let _ = send(&r, &p.src, ICMP, 64, b.len(), 2, |o| {
                    o.copy_from_slice(b);
                    o[0] = 0;
                });
            }
            3 => {
                // About a packet of ours that did not arrive.
                let q = &b[8..];
                let head = (*q.first()? & 15) as usize * 4;
                if q.len() < head + 8 || head < 20 {
                    return None;
                }
                let (src, dst) = (v4(q[12..16].try_into().ok()?), v4(q[16..20].try_into().ok()?));
                let e = match b[1] {
                    4 => {
                        self.narrow(&dst, at16(b, 6)? as usize, 576);
                        EMSGSIZE
                    }
                    2 | 3 => ECONNREFUSED,
                    _ => EHOSTUNREACH,
                };
                lost(q[9], src, dst, &q[head..], e);
            }
            _ => {}
        }
        Some(())
    }
    fn icmp6_in(self: &Arc<Self>, p: &Packet, from: Mac) -> Option<()> {
        let b = p.body;
        if b.len() < 4 || sum(b, over(&p.src, &p.dst, ICMP6, b.len())) != 0xffff {
            return None;
        }
        // Neighbours never have a router between them.
        if matches!(b[0], 133..=137) && (p.hops != 255 || b[1] != 0) {
            return None;
        }
        /// The options behind a message: kind, contents.
        fn each(mut o: &[u8], f: &mut dyn FnMut(u8, &[u8])) -> Option<()> {
            while o.len() >= 8 {
                let n = o[1] as usize * 8;
                if n == 0 || n > o.len() {
                    return None;
                }
                f(o[0], &o[2..n]);
                o = &o[n..];
            }
            Some(())
        }
        let mac_in = |o: &[u8], want: u8| {
            let mut m = None;
            each(o, &mut |k, d| {
                if k == want && d.len() >= 6 {
                    m = d[..6].try_into().ok();
                }
            })
            .map(|_| m)
        };
        match b[0] {
            128 if p.mine && allowed() => {
                let mut o = b.to_vec();
                o[0] = 129;
                let r = route(&p.src, Some(p.dst), None).ok()?;
                let _ = send(&r, &p.src, ICMP6, 64, o.len(), 2, |x| x.copy_from_slice(&o));
            }
            1 | 2 => {
                let q = b.get(8..)?;
                let (src, dst) = (ip6_at(q, 8)?, ip6_at(q, 24)?);
                let e = if b[0] == 2 {
                    self.narrow(&dst, at32(b, 4)? as usize, 1280);
                    EMSGSIZE
                } else if b[1] == 4 {
                    ECONNREFUSED
                } else {
                    EHOSTUNREACH
                };
                lost(q[6], src, dst, q.get(40..)?, e);
            }
            134 if link_local(&p.src) => {
                // A router introduces itself.
                if b.len() < 16 {
                    return None;
                }
                let now = time::now();
                let life = at16(b, 6)? as u64 * SECOND;
                let mut nets = Vec::new();
                let mut names = Vec::new();
                each(&b[16..], &mut |k, d| match k {
                    1 if d.len() >= 6 => self.learn(&p.src, d[..6].try_into().unwrap(), true),
                    3 if d.len() >= 30 => {
                        let (bits, flags, valid) = (d[0], d[1], at32(d, 2).unwrap_or(0));
                        if let Some(net) = ip6_at(d, 14).filter(|n| bits == 64 && flags & 0x40 != 0 && !link_local(n) && !multicast(n) && !is4(n)) {
                            nets.push((net, valid as u64));
                        }
                    }
                    5 if d.len() >= 6 => {
                        let m = at32(d, 2).unwrap_or(0) as usize;
                        if (1280..=self.mtu.get()).contains(&m) {
                            self.mtu.set(m);
                        }
                    }
                    25 if d.len() >= 22 => {
                        let until = now + at32(d, 2).unwrap_or(0) as u64 * SECOND;
                        names.extend(d[6..].chunks_exact(16).take(3).map(|a| (a.try_into().unwrap(), until)));
                    }
                    _ => {}
                })?;
                {
                    let mut r = self.routers.lock();
                    r.retain(|x| x.0 != p.src);
                    if life > 0 && r.len() < 8 {
                        r.push((p.src, now + life));
                    }
                }
                for (net, valid) in nets {
                    if valid > 0 {
                        self.give(from_mac(&net, &self.mac), 64, now + valid * SECOND);
                    }
                }
                if !names.is_empty() {
                    *self.names.lock() = names;
                }
                ticking();
            }
            135 => {
                // Who has this address?
                let want = ip6_at(b, 8)?;
                let Some(own) = self.own.lock().iter().find(|o| o.ip == want).cloned() else { return Some(()) };
                let mac = mac_in(&b[24..], 1)?;
                if own.trial.is_some() {
                    if p.src == NONE6 {
                        self.taken(&want);
                    }
                    return Some(());
                }
                if let (Some(m), true) = (mac, p.src != NONE6) {
                    self.learn(&p.src, m, true);
                }
                let (to, flags) = if p.src == NONE6 { (ALL_NODES, 0x20) } else { (p.src, 0x60) };
                let mut o = vec![136, 0, 0, 0, flags, 0, 0, 0];
                o.extend_from_slice(&want);
                o.extend_from_slice(&[2, 1]);
                o.extend_from_slice(&self.mac);
                self.icmp6(want, &to, &o);
            }
            136 => {
                let who = ip6_at(b, 8)?;
                if self.own.lock().iter().any(|o| o.ip == who && o.trial.is_some()) {
                    self.taken(&who);
                } else if !ours(&who) {
                    self.learn(&who, mac_in(&b[24..], 2)?.unwrap_or(from), false);
                }
            }
            _ => {}
        }
        Some(())
    }
    fn taken(&self, ip: &Ip) {
        println!("network {}: address {} belongs to somebody else already", self.name, show(ip));
        self.own.lock().retain(|o| o.ip != *ip);
    }
    /// Somewhere on the way to `to` only smaller packets fit.
    fn narrow(&self, to: &Ip, size: usize, least: usize) {
        let mut l = NARROW.lock();
        if l.len() < 1024 && size < self.mtu.get() {
            l.insert(*to, (size.max(least), time::now() + 600 * SECOND));
        }
    }
}
/// A packet of ours came back as a complaint. `b` is how it began.
fn lost(proto: u8, src: Ip, dst: Ip, b: &[u8], e: Errno) {
    let (Some(from), Some(to), true) = (at16(b, 0), at16(b, 2), b.len() >= 8) else { return };
    let (here, there) = (inet::Addr { ip: src, port: from }, inet::Addr { ip: dst, port: to });
    match proto {
        TCP => tcp::complaint(&here, &there, at32(b, 4).unwrap_or(0), e),
        UDP if e != EMSGSIZE => inet::udp_complaint(&here, &there, e),
        _ => {}
    }
}
/// Not more than a thousand answers a second to what nobody asked for.
pub fn allowed() -> bool {
    static COUNT: Var<(u64, u32)> = Var::new((0, 0));
    let s = time::now() / SECOND;
    let (at, n) = COUNT.get();
    let n = if at == s { n } else { 0 };
    COUNT.set((s, n + 1));
    n < 1000
}
impl Packet<'_> {
    fn up(&self, kind: u8) -> Option<()> {
        let b = self.body;
        match kind {
            TCP if self.mine && self.src != NONE4 && self.src != NONE6 => {
                if b.len() < 20 || sum(b, over(&self.src, &self.dst, TCP, b.len())) != 0xffff {
                    return None;
                }
                tcp::input(self)
            }
            UDP => {
                let len = at16(b, 4)? as usize;
                if len < 8 || len > b.len() {
                    return None;
                }
                let b = &b[..len];
                if at16(b, 6)? != 0 && sum(b, over(&self.src, &self.dst, UDP, len)) != 0xffff || at16(b, 6)? == 0 && !is4(&self.src) {
                    return None;
                }
                let from = inet::Addr { ip: self.src, port: at16(b, 0)? };
                let to = inet::Addr { ip: self.dst, port: at16(b, 2)? };
                if !inet::udp_input(from, to, &b[8..], self) && self.mine {
                    self.refuse();
                }
                Some(())
            }
            _ => Some(()),
        }
    }
    /// "Nobody here listens at that port."
    fn refuse(&self) -> Option<()> {
        if !allowed() || self.src == NONE4 || self.src == NONE6 {
            return None;
        }
        let r = route(&self.src, Some(self.dst), None).ok()?;
        let v4 = is4(&self.src);
        let quote = &self.whole[..self.whole.len().min(if v4 { 548 } else { 1180 })];
        let _ = send(&r, &self.src, if v4 { ICMP } else { ICMP6 }, 64, 8 + quote.len(), 2, |o| {
            o[..8].fill(0);
            (o[0], o[1]) = if v4 { (3, 3) } else { (1, 4) };
            o[8..].copy_from_slice(quote);
        });
        Some(())
    }
}

// ---- once a second, as long as there is something to do ----
struct Tick;
static TICKING: Var<bool> = Var::new(false);
fn ticking() {
    if !TICKING.replace(true) {
        time::add(time::now() + SECOND, What::Ring(Arc::new(Tick)));
    }
}
impl Alarm for Tick {
    fn ring(self: Arc<Self>) {
        TICKING.set(false);
        let now = time::now();
        let mut more = false;
        for i in all() {
            more |= i.look_after(now);
        }
        NARROW.lock().retain(|_, n| n.1 > now);
        if more {
            ticking();
        }
    }
}
impl Interface {
    fn look_after(self: &Arc<Self>, now: u64) -> bool {
        self.own.lock().retain(|o| o.until > now);
        self.routers.lock().retain(|r| r.1 > now);
        self.names.lock().retain(|r| r.1 > now);
        let mut ready = false;
        for o in self.own.lock().iter_mut() {
            if o.trial.is_some_and(|t| t <= now) {
                o.trial = None;
                ready |= link_local(&o.ip);
            }
        }
        // As soon as there is an address to ask from: are there routers?
        let (at, n) = self.asked.get();
        let known = self.routers.lock().iter().any(|r| !is4(&r.0));
        let mut more = !known && n < 5;
        if more && (ready || n > 0 && now >= at + 4 * SECOND) {
            self.asked.set((now, n + 1));
            if let Some(src) = self.source(&ALL_ROUTERS) {
                let mut b = vec![133, 0, 0, 0, 0, 0, 0, 0, 1, 1];
                b.extend_from_slice(&self.mac);
                self.icmp6(src, &ALL_ROUTERS, &b);
            }
        }
        more |= self.own.lock().iter().any(|o| o.until != u64::MAX || o.trial.is_some()) || self.routers.lock().iter().any(|r| r.1 != u64::MAX);
        // Neighbours that do not answer.
        let mut ask = Vec::new();
        let mut gone = Vec::new();
        self.neighbors.lock().retain(|ip, n| {
            if n.mac.is_some() && now - n.heard < 30 * SECOND {
                return true;
            }
            if n.mac.is_none() || n.tries > 0 {
                if n.tries >= 4 {
                    gone.push((*ip, core::mem::take(&mut n.waiting)));
                    return false;
                }
                if now - n.asked >= SECOND - SECOND / 10 {
                    n.tries += 1;
                    n.asked = now;
                    ask.push(*ip);
                }
            }
            now - n.heard.max(n.asked) < 600 * SECOND
        });
        more |= !self.neighbors.lock().is_empty();
        for ip in ask {
            self.ask(&ip);
        }
        for (_, packets) in gone {
            for (f, len) in packets {
                let b = unsafe { core::slice::from_raw_parts(f.ptr().add(ETHER), len - ETHER) };
                unreachable(b);
            }
        }
        more
    }
}
/// A packet of our own that never left.
fn unreachable(b: &[u8]) -> Option<()> {
    if b[0] >> 4 == 4 {
        lost(b[9], v4(b[12..16].try_into().ok()?), v4(b[16..20].try_into().ok()?), &b[20..], EHOSTUNREACH);
    } else {
        lost(b[6], ip6_at(b, 8)?, ip6_at(b, 24)?, &b[40..], EHOSTUNREACH);
    }
    Some(())
}

/// A new card.
pub fn add(card: Arc<dyn Card>) {
    let mut l = ALL.lock();
    let mac = card.mac();
    let i = Arc::new(Interface {
        name: format!("eth{}", l.len()),
        index: l.len() as u32 + 2,
        mac,
        card,
        mtu: Var::new(1500),
        own: Mutex::new(Vec::new()),
        routers: Mutex::new(Vec::new()),
        neighbors: Mutex::new(BTreeMap::new()),
        counts: Var::new(Counts { rx: 0, rx_bytes: 0, tx: 0, tx_bytes: 0, bad: 0, dropped: 0 }),
        names: Mutex::new(Vec::new()),
        asked: Var::new((0, 0)),
    });
    l.push(i.clone());
    drop(l);
    println!("network {}: {}", i.name, show_mac(&mac));
    let mut net = NONE6;
    (net[0], net[1]) = (0xfe, 0x80);
    i.give(from_mac(&net, &mac), 64, u64::MAX);
}

// ---- /dev/net: settings as text ----
pub fn show(a: &Ip) -> String {
    if is4(a) {
        let b = four(a);
        return format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]);
    }
    let w: Vec<u16> = a.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    // The longest row of zeros becomes "::".
    let mut best = (0, 0);
    let mut i = 0;
    while i < 8 {
        let n = w[i..].iter().take_while(|x| **x == 0).count();
        if n > best.1 && n > 1 {
            best = (i, n);
        }
        i += n.max(1);
    }
    let part = |r: &[u16]| r.iter().map(|x| format!("{:x}", x)).collect::<Vec<_>>().join(":");
    if best.1 == 0 {
        part(&w)
    } else {
        format!("{}::{}", part(&w[..best.0]), part(&w[best.0 + best.1..]))
    }
}
pub fn show_mac(m: &Mac) -> String {
    m.iter().map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(":")
}
pub fn parse(s: &str) -> Option<Ip> {
    if !s.contains(':') {
        let p: Vec<u8> = s.split('.').map(|x| x.parse().ok()).collect::<Option<_>>()?;
        return Some(v4(p.try_into().ok()?));
    }
    let words = |s: &str| -> Option<Vec<u16>> {
        if s.is_empty() {
            return Some(Vec::new());
        }
        s.split(':').map(|x| u16::from_str_radix(x, 16).ok()).collect()
    };
    let (a, b) = match s.split_once("::") {
        Some((a, b)) => (words(a)?, words(b)?),
        None => (words(s)?, Vec::new()),
    };
    let n = a.len() + b.len();
    if n > 8 || n < 8 && !s.contains("::") {
        return None;
    }
    let mut out = [0u8; 16];
    let all = a.iter().copied().chain(core::iter::repeat_n(0, 8 - n)).chain(b.iter().copied());
    for (i, w) in all.enumerate() {
        out[2 * i..2 * i + 2].copy_from_slice(&w.to_be_bytes());
    }
    Some(out)
}
fn seconds(s: &str) -> Res<u64> {
    let n: u64 = s.parse().map_err(|_| EINVAL)?;
    Ok(time::now().saturating_add(n.saturating_mul(SECOND)))
}
fn run(line: &str) -> Res<()> {
    let w: Vec<&str> = line.split_whitespace().collect();
    let card = |n: &str| named(n).ok_or(ENODEV);
    let address = |s: &str| -> Res<(Ip, u8)> {
        let (a, p) = s.split_once('/').ok_or(EINVAL)?;
        let (ip, p) = (parse(a).ok_or(EINVAL)?, p.parse::<u8>().map_err(|_| EINVAL)?);
        let p = if is4(&ip) { p.checked_add(96).ok_or(EINVAL)? } else { p };
        if p > 128 || multicast(&ip) || ip == NONE4 || ip == NONE6 {
            return Err(EINVAL);
        }
        Ok((ip, p))
    };
    match w[..] {
        ["address", c, a] => {
            let (ip, p) = address(a)?;
            card(c)?.give(ip, p, u64::MAX);
        }
        ["address", c, a, "for", s] => {
            let (ip, p) = address(a)?;
            card(c)?.give(ip, p, seconds(s)?);
        }
        ["remove", c, a] => {
            let (ip, _) = address(a)?;
            card(c)?.own.lock().retain(|o| o.ip != ip);
        }
        ["router", c, a] => {
            let ip = parse(a).ok_or(EINVAL)?;
            let i = card(c)?;
            let mut l = i.routers.lock();
            l.retain(|r| is4(&r.0) != is4(&ip));
            l.push((ip, u64::MAX));
        }
        ["no-router", c] => card(c)?.routers.lock().clear(),
        ["mtu", c, n] => {
            let n: usize = n.parse().map_err(|_| EINVAL)?;
            if !(1280..=1500).contains(&n) {
                return Err(EINVAL);
            }
            card(c)?.mtu.set(n);
        }
        _ => return Err(EINVAL),
    }
    Ok(())
}
fn status() -> String {
    let now = time::now();
    let left = |t: u64| if t == u64::MAX { String::new() } else { format!(" for {}", (t.saturating_sub(now)) / SECOND) };
    let mut out = String::new();
    for i in all() {
        let c = i.counts.get();
        out += &format!("card {} {} mtu {} received {} packets {} bytes sent {} packets {} bytes bad {} dropped {}\n", i.name, show_mac(&i.mac), i.mtu.get(), c.rx, c.rx_bytes, c.tx, c.tx_bytes, c.bad, c.dropped);
        for o in i.own.lock().iter() {
            let p = if is4(&o.ip) { o.prefix - 96 } else { o.prefix };
            out += &format!("address {} {}/{}{}{}\n", i.name, show(&o.ip), p, left(o.until), if o.trial.is_some() { " trial" } else { "" });
        }
        for r in i.routers.lock().iter() {
            out += &format!("router {} {}{}\n", i.name, show(&r.0), left(r.1));
        }
        for r in i.names.lock().iter() {
            out += &format!("names {} {}{}\n", i.name, show(&r.0), left(r.1));
        }
        for (ip, mac) in i.list() {
            out += &format!("neighbor {} {} {}\n", i.name, show(&ip), mac.map_or("unknown".into(), |m| show_mac(&m)));
        }
    }
    out + &tcp::status()
}
pub struct Control;
impl crate::fs::file::Ops for Control {
    fn read(&self, _: &crate::fs::File, buf: &mut crate::mm::user::Buf, off: u64) -> Res {
        buf.put(status().as_bytes().get(off as usize..).unwrap_or(&[]))
    }
    fn write(&self, _: &crate::fs::File, buf: &mut crate::mm::user::Buf, _: u64) -> Res {
        if crate::proc::cred().euid != 0 {
            return Err(EPERM);
        }
        if buf.left() > 4096 {
            return Err(EINVAL);
        }
        let b = buf.take_all()?;
        core::str::from_utf8(&b).map_err(|_| EINVAL)?.lines().try_for_each(run)?;
        Ok(b.len())
    }
    fn seekable(&self) -> bool {
        true
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
