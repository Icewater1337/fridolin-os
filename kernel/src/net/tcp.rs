//! TCP over a real network. From the standards: RFC 9293 (the protocol),
//! 7323 (large windows, time stamps), 2018 and 8985 (which packets got lost),
//! 6298 (how long to wait), 9438 (how fast to send), 6528 and 5961 (against
//! people who guess).
//!
//! Places in both streams are counted in 64 bits from 0, which is the SYN; the
//! data starts at 1, and the FIN comes after its last byte. Only packets have
//! the 32-bit numbers. Nothing here sleeps except `send`, `recv` and `connect`.
use super::bytes::{kept, Bytes};
use super::inet::{self, Addr};
use super::wire::{self, Packet};
use super::*;
use crate::fs::pipe::broken_pipe;
use crate::random::{self, Blake};
use crate::sync::{Global, Var};
use crate::time::{self, Alarm, TimerId, What};
use crate::wait::{self, WaitQueue};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Weak;

const MS: u64 = 1_000_000;
const SECOND: u64 = 1000 * MS;
const LEAST_RTO: u64 = 200 * MS;
const MOST_RTO: u64 = 60 * SECOND;
/// How long a full packet may wait for its acknowledgement to be sent.
const LATE_ACK: u64 = 20 * MS;
const TIME_WAIT: u64 = 60 * SECOND;
/// Our windows are told in units of 128 bytes.
const SCALE: u8 = 7;
/// Bytes one connection may keep, each way.
const MOST: usize = 4 << 20;
/// Half-open connections of one listener; the oldest goes for a new one.
const HALF_OPEN: usize = 256;
const CONNECTIONS: usize = 65536;

const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const PSH: u8 = 8;
const ACK: u8 = 16;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    SynSent,
    SynReceived,
    Open,
    FinWait1,
    FinWait2,
    Closing,
    TimeWait,
    CloseWait,
    LastAck,
    Closed,
}
use Phase::*;
/// Something sent and not acknowledged.
struct Seg {
    from: u64,
    to: u64,
    sent: u64,
    sacked: bool, // it arrived, though something before it did not
    lost: bool,
    again: bool,
}
impl Seg {
    fn len(&self) -> usize {
        (self.to - self.from) as usize
    }
}
/// When something has to happen.
#[derive(Default)]
struct Due {
    resend: Option<u64>, // nothing was heard for too long
    probe: Option<u64>,  // the last packets may have been lost
    order: Option<u64>,  // a packet may only be late, until then
    window: Option<u64>, // the other side had no room
    ack: Option<u64>,
    alive: Option<u64>,
    end: Option<u64>,
}
struct State {
    phase: Phase,
    iss: u32,
    irs: u32,
    // ---- sending ----
    una: u64, // the first place not acknowledged
    nxt: u64, // the first never sent
    end: u64, // behind the last byte the program gave us
    fin: bool, // and there will be no more
    out: Bytes, // from una on
    segs: VecDeque<Seg>,
    wnd: u64, // what the other side has room for, from una on
    wnd_most: u64,
    wnd_from: (u64, u64), // the packet that said so: its place, its acknowledgement
    wnd_scale: u8,
    mss: usize, // the most data the other side takes in a packet
    shrunk: usize, // less, after large packets seemed to vanish
    cork: bool,
    // ---- how fast ----
    cwnd: usize,
    ssthresh: usize,
    limited: bool, // it was `cwnd` that stopped us
    recovery: Option<u64>, // losses up to here were one event
    rescue: bool, // nothing had arrived for long: begin slowly again
    top: Curve,
    srtt: u64,
    rttvar: u64,
    least_rtt: u64,
    backoff: u32,
    probed: bool,
    dup_acks: u32,
    newest: (u64, u64), // of the packets that arrived: when sent, its end
    newest_rtt: u64,
    highest: u64, // the end of the furthest one that arrived
    reordered: bool,
    since: u64, // nothing was acknowledged from then on
    // ---- receiving ----
    rcv: u64,     // the next place we want
    told: u64,    // up to where we said there is room
    unread: usize,
    data: Bytes, // from rcv - unread on
    later: Vec<(u64, u64)>, // pieces that came early, the newest first
    their_fin: Option<u64>,
    ack_now: bool,
    ack_count: usize, // bytes not acknowledged yet
    got: usize,       // the most data that came in one packet, up to 1460
    // ---- options ----
    sack: bool,
    stamps: bool,
    stamp_off: u32,
    recent: u32, // their last time stamp
    recent_at: u64,
    objected: u64, // when we last answered something that made no sense
    acked: u64, // what we acknowledged last
    // ---- the program ----
    error: Option<Errno>,
    told_connected: bool,
    deaf: bool,
    alone: bool, // the program closed it
    heard: u64,
    keep_tries: u32,
    due: Due,
    cell: u16, // whose memory this takes
}
/// The curve of RFC 9438, in packets and milliseconds.
#[derive(Default, Clone, Copy)]

struct Curve {
    most: u64, // where the last loss was
    began: u64,
    k: u64, // until it is reached again
    start: u64,
    slow: u64, // what the older rule would allow, in 1/1000 packets
}
pub struct Tcb {
    pub here: Addr,
    pub there: Addr,
    s: Mutex<State>,
    pub can_read: WaitQueue,
    pub can_write: WaitQueue,
    pub options: Arc<Options>,
    timer: Var<Option<TimerId>>,
    parent: Weak<inet::Tcp>,
    called: bool, // they called us
    me: Weak<Tcb>,
}
static ALL: Mutex<BTreeMap<(Addr, Addr), Arc<Tcb>>> = Mutex::new(BTreeMap::new());
/// What all connections of a cell, or all outside of them, should keep at most.
fn budget(cell: u16) -> usize {
    crate::mm::frame::total_pages() * crate::mm::PAGE / if cell == 0 { 4 } else { 16 }
}
/// How much one connection may keep right now.
fn share(cell: u16) -> usize {
    match kept(cell) {
        k if k > budget(cell) => 16 << 10,
        k if k > budget(cell) / 2 => 64 << 10,
        _ => MOST,
    }
}
fn at16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn at32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
/// The 64-bit place of a 32-bit number, near `near`.
fn place(n: u32, start: u32, near: u64) -> i64 {
    near as i64 + n.wrapping_sub(start.wrapping_add(near as u32)) as i32 as i64
}
/// First numbers nobody outside can guess, and yet growing with time.
fn secret(here: &Addr, there: &Addr, what: u8) -> u32 {
    static KEY: Global<Option<[u8; 32]>> = Global::new(None);
    let key = KEY.get().get_or_insert_with(|| {
        let mut k = [0; 32];
        random::fill(&mut k);
        k
    });
    let mut h = Blake::keyed(key);
    h.add(&here.ip);
    h.add(&here.port.to_be_bytes());
    h.add(&there.ip);
    h.add(&there.port.to_be_bytes());
    h.add(&[what]);
    at32(&h.end(), 0)
}
/// What a packet says.
struct Head<'a> {
    seq: u32,
    ack: u32,
    flags: u8,
    wnd: u16,
    data: &'a [u8],
    mss: Option<u16>,
    scale: Option<u8>,
    sack_ok: bool,
    stamp: Option<(u32, u32)>,
    sacks: [(u32, u32); 4],
    sack_count: usize,
}
impl<'a> Head<'a> {
    fn read(b: &'a [u8]) -> Option<Head<'a>> {
        let head = (b[12] >> 4) as usize * 4;
        if head < 20 || head > b.len() {
            return None;
        }
        let mut h = Head { seq: at32(b, 4), ack: at32(b, 8), flags: b[13] & 0x3f, wnd: at16(b, 14), data: &b[head..], mss: None, scale: None, sack_ok: false, stamp: None, sacks: [(0, 0); 4], sack_count: 0 };
        let mut o = &b[20..head];
        while let Some(&kind) = o.first() {
            if kind == 0 {
                break;
            }
            if kind == 1 {
                o = &o[1..];
                continue;
            }
            let Some(&len) = o.get(1) else { break };
            let len = len as usize;
            if len < 2 || len > o.len() {
                break;
            }
            let v = &o[2..len];
            match (kind, v.len()) {
                (2, 2) => h.mss = Some(at16(v, 0)),
                (3, 1) => h.scale = Some(v[0].min(14)),
                (4, 0) => h.sack_ok = true,
                (8, 8) => h.stamp = Some((at32(v, 0), at32(v, 4))),
                (5, n) if n % 8 == 0 => {
                    for c in v.chunks_exact(8).take(4) {
                        h.sacks[h.sack_count] = (at32(c, 0), at32(c, 4));
                        h.sack_count += 1;
                    }
                }
                _ => {}
            }
            o = &o[len..];
        }
        Some(h)
    }
    fn is(&self, f: u8) -> bool {
        self.flags & f != 0
    }
}
/// The options of a packet that goes out.
struct Head40([u8; 40], usize);
impl Head40 {
    fn add(&mut self, b: &[u8]) {
        self.0[self.1..self.1 + b.len()].copy_from_slice(b);
        self.1 += b.len();
    }
}
/// The answer to a packet nobody here knows anything about.
fn refuse(p: &Packet, h: &Head) {
    if h.is(RST) || !wire::allowed() {
        return;
    }
    let (from, to) = (at16(p.body, 2), at16(p.body, 0));
    let (seq, ack, flags) = if h.is(ACK) { (h.ack, 0, RST) } else { (0, h.seq.wrapping_add(h.data.len() as u32 + h.is(SYN) as u32 + h.is(FIN) as u32), RST | ACK) };
    let Ok(r) = wire::route(&p.src, Some(p.dst), None) else { return };
    let _ = wire::send(&r, &p.src, wire::TCP, 64, 20, 16, |b| header(b, from, to, seq, ack, flags, 0));
}
fn header(b: &mut [u8], from: u16, to: u16, seq: u32, ack: u32, flags: u8, wnd: u16) {
    b[..2].copy_from_slice(&from.to_be_bytes());
    b[2..4].copy_from_slice(&to.to_be_bytes());
    b[4..8].copy_from_slice(&seq.to_be_bytes());
    b[8..12].copy_from_slice(&ack.to_be_bytes());
    b[12] = 5 << 4;
    b[13] = flags;
    b[14..16].copy_from_slice(&wnd.to_be_bytes());
    b[16..20].fill(0);
}

/// A packet for a connection arrived.
pub fn input(p: &Packet) -> Option<()> {
    let h = Head::read(p.body)?;
    let there = Addr { ip: p.src, port: at16(p.body, 0) };
    let here = Addr { ip: p.dst, port: at16(p.body, 2) };
    let mut have = ALL.lock().get(&(here, there)).cloned();
    if let Some(t) = &have {
        if h.is(SYN) && !h.is(ACK) && t.reusable(&h) {
            t.forget();
            have = None;
        }
    }
    if let Some(t) = have {
        if !t.input(&h) {
            refuse(p, &h);
        }
        return Some(());
    }
    let first = h.is(SYN) && !h.is(ACK) && !h.is(RST);
    match first.then(|| inet::listener(&here, 0)).flatten().and_then(|l| l.led()) {
        Some(l) => {
            if l.has_room() {
                Tcb::answer(here, there, &h, &l);
            }
        }
        None => refuse(p, &h),
    }
    Some(())
}
/// The network says that a packet did not arrive. `seq` is the number in it.
pub fn complaint(here: &Addr, there: &Addr, seq: u32, e: Errno) {
    let Some(t) = ALL.lock().get(&(*here, *there)).cloned() else { return };
    let mut s = t.s.lock();
    // Only somebody who sees our packets knows this number.
    let at = place(seq, s.iss, s.una);
    if at < s.una as i64 || at >= s.nxt.max(1) as i64 {
        return;
    }
    if s.phase == SynSent && e != EMSGSIZE {
        t.finish(&mut s, Some(e));
    } else if e == EMSGSIZE {
        // Too large for some way. The new size is known to the route now.
        let now = time::now();
        s.segs.iter_mut().filter(|x| !x.sacked).for_each(|x| x.lost = true);
        t.push(&mut s, now);
        t.arm(&s);
    }
    drop(s);
    t.wake();
}
pub fn status() -> String {
    let all: Vec<Arc<Tcb>> = ALL.lock().values().cloned().collect();
    let mut out = String::new();
    for t in all.iter().take(1000) {
        let s = t.s.lock();
        out += &format!(
            "tcp {} {} {} {} {:?} rtt {} us window {} unsent {} unread {} {}\n",
            wire::show(&t.here.ip),
            t.here.port,
            wire::show(&t.there.ip),
            t.there.port,
            s.phase,
            s.srtt / 1000,
            s.cwnd,
            s.end.saturating_sub(s.nxt),
            s.unread,
            if s.reordered { "reordered" } else { "" }
        );
    }
    out
}
/// Is a port in use by a connection?
pub fn uses(port: u16) -> bool {
    ALL.lock().keys().any(|k| k.0.port == port)
}

impl State {
    fn new(phase: Phase, iss: u32, stamp_off: u32, cell: u16) -> State {
        let now = time::now();
        State {
            phase,
            iss,
            irs: 0,
            una: 0,
            nxt: 0,
            end: 1,
            fin: false,
            out: Bytes::new(cell),
            segs: VecDeque::new(),
            wnd: 1,
            wnd_most: 0,
            wnd_from: (0, 0),
            wnd_scale: 0,
            mss: 536,
            shrunk: usize::MAX,
            cork: false,
            cwnd: 0,
            ssthresh: usize::MAX,
            limited: false,
            recovery: None,
            rescue: false,
            top: Default::default(),
            srtt: 0,
            rttvar: 0,
            least_rtt: u64::MAX,
            backoff: 0,
            probed: false,
            dup_acks: 0,
            newest: (0, 0),
            newest_rtt: 0,
            highest: 0,
            reordered: false,
            since: now,
            rcv: 0,
            told: 0,
            unread: 0,
            data: Bytes::new(cell),
            cell,
            later: Vec::new(),
            their_fin: None,
            ack_now: false,
            ack_count: 0,
            got: 536,
            sack: false,
            stamps: false,
            stamp_off,
            recent: 0,
            recent_at: 0,
            objected: 0,
            acked: 0,
            error: None,
            told_connected: false,
            deaf: false,
            alone: false,
            heard: now,
            keep_tries: 0,
            due: Due::default(),
        }
    }
    fn stamp(&self, now: u64) -> u32 {
        ((now / MS) as u32).wrapping_add(self.stamp_off)
    }
    fn rto(&self) -> u64 {
        let base = if self.srtt == 0 { SECOND } else { (self.srtt + (4 * self.rttvar).max(10 * MS)).max(LEAST_RTO) };
        base.saturating_mul(1 << self.backoff.min(16)).min(MOST_RTO)
    }
    fn measured(&mut self, rtt: u64) {
        let rtt = rtt.max(1000);
        self.least_rtt = self.least_rtt.min(rtt);
        if self.srtt == 0 {
            (self.srtt, self.rttvar) = (rtt, rtt / 2);
        } else {
            self.rttvar = (3 * self.rttvar + self.srtt.abs_diff(rtt)) / 4;
            self.srtt = (7 * self.srtt + rtt) / 8;
        }
    }
    /// Bytes that are on their way, as far as we know.
    fn flight(&self) -> usize {
        let n: usize = self.segs.iter().filter(|s| !s.sacked && !s.lost).map(|s| s.len()).sum();
        // Each "the same again" means that one more arrived.
        n.saturating_sub(self.dup_acks as usize * self.mss.min(self.shrunk))
    }
    fn connected(&self) -> bool {
        !matches!(self.phase, SynSent | SynReceived | Closed)
    }
    /// Can data still arrive?
    fn receiving(&self) -> bool {
        matches!(self.phase, Open | FinWait1 | FinWait2)
    }
    /// The whole room for data that arrives, read or not.
    fn room(&self, options: &Options) -> usize {
        let wish = options.number(1, 8).map_or(MOST, |n| 2 * n.max(1152) as usize);
        wish.min(share(self.cell))
    }
    /// How much may wait to be sent.
    fn queue(&self) -> usize {
        (2 * self.cwnd + (64 << 10)).clamp(128 << 10, MOST).min(share(self.cell))
    }
    fn queued(&self) -> usize {
        (self.end - self.una.max(1).min(self.end)) as usize
    }
    /// Up to which place the other side may send. Never less than was said.
    fn edge(&self, options: &Options) -> u64 {
        let free = self.room(options).saturating_sub(self.unread) as u64;
        let edge = self.rcv + free;
        // Small steps are not worth telling.
        if edge >= self.told + (2 * self.mss as u64).min(self.room(options) as u64 / 2) {
            edge
        } else {
            self.told.max(self.rcv)
        }
    }
}

impl Tcb {
    fn make(here: Addr, there: Addr, phase: Phase, options: Arc<Options>, parent: Weak<inet::Tcp>) -> Arc<Tcb> {
        let clock = (time::now() / 4000) as u32; // as RFC 6528 wants it
        let iss = secret(&here, &there, 0).wrapping_add(clock);
        // Who is called is outside of all cells, or a port leads to it.
        let cell = if phase == SynSent { crate::cell::here() } else { parent.upgrade().map_or(0, |l| l.cell()) };
        let s = State::new(phase, iss, secret(&here, &there, 1), cell);
        Arc::new_cyclic(|me| Tcb { here, there, s: Mutex::new(s), can_read: WaitQueue::new(), can_write: WaitQueue::new(), options, timer: Var::new(None), parent, called: phase == SynReceived, me: me.clone() })
    }
    fn join(self: &Arc<Self>) -> Res<()> {
        let mut l = ALL.lock();
        if l.len() >= CONNECTIONS {
            return Err(ENOBUFS);
        }
        if l.contains_key(&(self.here, self.there)) {
            return Err(EADDRINUSE);
        }
        l.insert((self.here, self.there), self.clone());
        Ok(())
    }
    /// Begins a connection to somewhere else.
    pub fn open(here: Addr, there: Addr, options: Arc<Options>) -> Res<Arc<Tcb>> {
        let t = Tcb::make(here, there, SynSent, options, Weak::new());
        t.join()?;
        let now = time::now();
        let mut s = t.s.lock();
        s.told = s.room(&t.options) as u64 + 1;
        s.nxt = 1;
        s.segs.push_back(Seg { from: 0, to: 1, sent: now, sacked: false, lost: false, again: false });
        t.emit(&mut s, 0, 0, SYN, now);
        s.due.resend = Some(now + s.rto());
        t.arm(&s);
        drop(s);
        Ok(t)
    }
    /// Somebody wants to connect to a listener.
    fn answer(here: Addr, there: Addr, h: &Head, l: &Arc<inet::Tcp>) {
        // Not more than so many that never finish.
        let half: Vec<Arc<Tcb>> = ALL.lock().values().filter(|t| t.parent.as_ptr() == Arc::as_ptr(l)).cloned().collect();
        let mut half: Vec<_> = half.into_iter().filter(|t| t.s.lock().phase == SynReceived).collect();
        if half.len() >= HALF_OPEN {
            half.sort_by_key(|t| t.s.lock().since);
            half[0].forget();
        }
        let t = Tcb::make(here, there, SynReceived, Arc::new(l.options_copy()), Arc::downgrade(l));
        if t.join().is_err() {
            return;
        }
        let now = time::now();
        let mut s = t.s.lock();
        t.hello(&mut s, h, now);
        s.nxt = 1;
        s.segs.push_back(Seg { from: 0, to: 1, sent: now, sacked: false, lost: false, again: false });
        t.emit(&mut s, 0, 0, SYN | ACK, now);
        s.due.resend = Some(now + s.rto());
        t.arm(&s);
    }
    /// What the first packet of the other side tells about it.
    fn hello(&self, s: &mut State, h: &Head, now: u64) {
        s.irs = h.seq;
        s.rcv = 1;
        s.acked = 1;
        s.told = 1 + s.room(&self.options).min(65535) as u64;
        let smallest = if wire::is4(&self.there.ip) { 536 } else { 1220 };
        s.mss = h.mss.map_or(smallest, |m| m.max(64) as usize);
        s.sack = h.sack_ok;
        s.wnd_scale = h.scale.unwrap_or(0);
        if h.scale.is_none() {
            // Without the option neither side may use it.
            s.wnd_scale = u8::MAX;
        }
        if let Some((v, _)) = h.stamp {
            (s.stamps, s.recent, s.recent_at) = (true, v, now);
        }
        s.wnd = h.wnd as u64;
        s.wnd_most = s.wnd;
        s.cwnd = (10 * self.mss(s)).min((2 * self.mss(s)).max(14600));
    }
    /// The most data in one packet, now.
    fn mss(&self, s: &State) -> usize {
        let head = if wire::is4(&self.there.ip) { 40 } else { 60 };
        let way = wire::route(&self.there.ip, Some(self.here.ip), None).map_or(1500, |r| r.mtu);
        // The other side does not count the options, so they come off here.
        (way - head).min(s.mss).min(s.shrunk) - if s.stamps { 12 } else { 0 }
    }
    /// A new connection may take the place of one that is only waiting.
    fn reusable(&self, h: &Head) -> bool {
        let s = self.s.lock();
        s.phase == TimeWait && (place(h.seq, s.irs, s.rcv) > s.rcv as i64 || h.stamp.is_some_and(|t| s.stamps && (t.0.wrapping_sub(s.recent) as i32) > 0))
    }
    fn wake(&self) {
        self.can_read.wake();
        self.can_write.wake();
    }
    /// Out of the table, without a word.
    fn forget(&self) {
        let mut s = self.s.lock();
        self.finish(&mut s, None);
    }
    /// The end of the connection. What arrived can still be read.
    fn finish(&self, s: &mut State, e: Option<Errno>) {
        if e.is_some() {
            s.error = e;
        }
        s.phase = Closed;
        s.una = s.end;
        s.segs.clear();
        s.out.clear();
        s.later.clear();
        s.due = Due::default();
        if s.alone {
            s.unread = 0;
            s.data.clear();
        }
        if let Some(id) = self.timer.replace(None) {
            time::remove(id);
        }
        let me = {
            let mut l = ALL.lock();
            let mine = l.get(&(self.here, self.there)).is_some_and(|t| core::ptr::eq(Arc::as_ptr(t), self));
            if mine { l.remove(&(self.here, self.there)) } else { None }
        };
        drop(me); // not the last one: who called us has another
    }

    // ---- out ----
    /// Sends one packet with `n` bytes from the place `at`.
    fn emit(&self, s: &mut State, at: u64, n: usize, flags: u8, now: u64) {
        let syn = flags & SYN != 0;
        let mut o = Head40([0; 40], 0);
        let answer = flags & (SYN | ACK) == SYN | ACK;
        if syn {
            let head = if wire::is4(&self.there.ip) { 40 } else { 60 };
            let way = wire::route(&self.there.ip, Some(self.here.ip), None).map_or(1500, |r| r.card.mtu.get());
            o.add(&[2, 4]);
            o.add(&((way - head) as u16).to_be_bytes());
            if !answer || s.sack {
                o.add(&[4, 2]);
            } else {
                o.add(&[1, 1]);
            }
        } else if s.stamps {
            o.add(&[1, 1]);
        }
        if s.stamps || syn && !answer {
            o.add(&[8, 10]);
            o.add(&s.stamp(now).to_be_bytes());
            o.add(&if flags & ACK != 0 { s.recent } else { 0 }.to_be_bytes());
        } else if syn {
            o.add(&[1, 1]);
        }
        if syn && (!answer || s.wnd_scale != u8::MAX) {
            o.add(&[1, 3, 3, SCALE]);
        }
        if flags & ACK != 0 && !syn && s.sack && !s.later.is_empty() {
            let most = if s.stamps { 3 } else { 4 };
            let l = &s.later[..s.later.len().min(most)];
            // With a full packet there may be no room for them.
            if n + 4 + 8 * l.len() <= self.mss(s) {
                o.add(&[1, 1, 5, 2 + 8 * l.len() as u8]);
                for (a, b) in l {
                    o.add(&s.irs.wrapping_add(*a as u32).to_be_bytes());
                    o.add(&s.irs.wrapping_add(*b as u32).to_be_bytes());
                }
            }
        }
        let options = &o.0[..o.1];
        let head = 20 + o.1;
        if flags & ACK != 0 {
            if !syn && s.receiving() {
                s.told = s.edge(&self.options);
            }
            s.acked = s.rcv;
            (s.ack_now, s.ack_count, s.due.ack) = (false, 0, None);
        }
        let room = s.told.saturating_sub(s.rcv);
        let wnd = if syn || s.wnd_scale == u8::MAX { room.min(65535) } else { (room >> SCALE).min(65535) } as u16;
        let ack = if flags & ACK != 0 { s.irs.wrapping_add(s.rcv as u32) } else { 0 };
        let Ok(r) = wire::route(&self.there.ip, Some(self.here.ip), None) else { return };
        let skip = at.max(1) - s.una.max(1).min(at.max(1));
        let _ = wire::send(&r, &self.there.ip, wire::TCP, 64, head + n, 16, |b| {
            header(b, self.here.port, self.there.port, s.iss.wrapping_add(at as u32), ack, flags, wnd);
            b[12] = (head as u8 / 4) << 4;
            b[20..head].copy_from_slice(options);
            s.out.get(skip as usize, &mut b[head..]);
        });
    }
    /// Sends a segment again.
    fn resend(&self, s: &mut State, i: usize, now: u64) {
        let mss = self.mss(s);
        let x = &mut s.segs[i];
        let (from, to) = (x.from, x.to);
        if from == 0 {
            (x.sent, x.again, x.lost) = (now, true, false);
            let flags = if s.phase == SynSent { SYN } else { SYN | ACK };
            return self.emit(s, 0, 0, flags, now);
        }
        // It may have to be cut, if the way became narrower.
        let data_end = to.min(s.end);
        let n = ((data_end - from) as usize).min(mss);
        let whole = from + n as u64 == data_end;
        let cut = if whole { to } else { from + n as u64 };
        (x.sent, x.again, x.lost) = (now, true, false);
        if cut < to {
            x.to = cut;
            s.segs.insert(i + 1, Seg { from: cut, to, sent: now, sacked: false, lost: true, again: true });
        }
        let fin = cut > s.end;
        self.emit(s, from, n, ACK | if fin { FIN } else { 0 } | if n > 0 { PSH } else { 0 }, now);
    }
    /// Sends what may be sent.
    fn push(&self, s: &mut State, now: u64) {
        if matches!(s.phase, SynSent | SynReceived | Closed | TimeWait) {
            if s.ack_now && !matches!(s.phase, SynSent | Closed) {
                let at = s.nxt;
                self.emit(s, at, 0, ACK, now);
            }
            return;
        }
        let mss = self.mss(s);
        let mut flight = s.flight();
        let mut sent = false;
        s.limited = false;
        // What got lost, first.
        let mut i = 0;
        while i < s.segs.len() {
            if s.segs[i].lost {
                let n = s.segs[i].len().min(mss);
                // The first hole is what everything waits for: always.
                if i > 0 && flight + n > s.cwnd && flight > 0 {
                    s.limited = true;
                    break;
                }
                self.resend(s, i, now);
                flight += n;
                sent = true;
            }
            i += 1;
        }
        s.due.window = None;
        while !s.limited {
            if s.nxt > s.end {
                break; // even the FIN is out
            }
            let left = (s.end - s.nxt) as usize;
            let room = (s.una + s.wnd).saturating_sub(s.nxt) as usize;
            let n = left.min(room).min(mss);
            let fin = s.fin && n == left;
            if n == 0 && !fin {
                if left > 0 && s.segs.is_empty() {
                    // No room there. The word that there is some may get lost.
                    s.due.window = Some(now + s.rto());
                }
                break;
            }
            if n < mss && !fin {
                if n < left && (n as u64) < s.wnd_most / 2 {
                    // The room there is too small to be worth a packet yet.
                    if s.segs.is_empty() {
                        s.due.window = Some(now + s.rto());
                    }
                    break;
                }
                let hurry = self.options.flag(6, 1);
                if n == left && (s.cork || !hurry && s.nxt > s.una) {
                    break; // more may come and fill the packet
                }
            }
            if flight + n > s.cwnd && flight > 0 {
                s.limited = true;
                break;
            }
            let at = s.nxt;
            s.nxt += n as u64 + fin as u64;
            if s.segs.is_empty() {
                s.since = now;
            }
            s.segs.push_back(Seg { from: at, to: s.nxt, sent: now, sacked: false, lost: false, again: false });
            self.emit(s, at, n, ACK | if fin { FIN } else { 0 } | if n == left && n > 0 { PSH } else { 0 }, now);
            flight += n;
            sent = true;
        }
        if s.ack_now {
            let at = s.nxt;
            self.emit(s, at, 0, ACK, now);
        } else if s.ack_count > 0 && s.due.ack.is_none() {
            s.due.ack = Some(now + LATE_ACK);
        }
        if sent {
            self.expect(s, now, false);
        }
    }
    /// Until when should an answer be here? Counted anew after an answer.
    fn expect(&self, s: &mut State, now: u64, anew: bool) {
        if s.segs.is_empty() {
            (s.due.resend, s.due.probe) = (None, None);
            return;
        }
        if anew || s.due.resend.is_none() {
            s.due.resend = Some(now + s.rto());
        }
        s.due.probe = None;
        if s.srtt > 0 && !s.probed && s.recovery.is_none() && s.sack {
            let wait = 2 * s.srtt + if s.segs.len() == 1 { 2 * LATE_ACK } else { 2 * MS };
            if wait < s.rto() {
                s.due.probe = Some(now + wait);
            }
        }
    }

    // ---- in ----
    /// Returns false if the sender should hear that this makes no sense.
    fn input(&self, h: &Head) -> bool {
        let now = time::now();
        let mut s = self.s.lock();
        let before = (s.phase, s.unread, s.queued(), s.error);
        let good = self.arrived(&mut s, h, now);
        let mut born = false;
        if s.phase != Closed {
            if self.called && before.0 == SynReceived && s.phase != SynReceived {
                born = true;
            }
            self.push(&mut s, now);
            self.arm(&s);
        }
        let after = (s.phase, s.unread, s.queued(), s.error);
        drop(s);
        if born {
            let me = self.me.upgrade();
            let taken = me.is_some_and(|me| self.parent.upgrade().is_some_and(|l| l.arrived(me)));
            if !taken {
                self.abort();
            }
        }
        if before.0 != after.0 || before.1 != after.1 || after.3.is_some() {
            self.can_read.wake();
        }
        if before.0 != after.0 || before.2 != after.2 || after.3.is_some() {
            self.can_write.wake();
        }
        good
    }
    fn arrived(&self, s: &mut State, h: &Head, now: u64) -> bool {
        let ack = place(h.ack, s.iss, s.una);
        match s.phase {
            Closed => return false,
            SynSent => {
                if h.is(ACK) && ack != 1 {
                    return false;
                }
                if h.is(RST) {
                    if h.is(ACK) {
                        self.finish(s, Some(ECONNREFUSED));
                    }
                    return true;
                }
                if !h.is(SYN) {
                    return true;
                }
                let told = s.told;
                self.hello(s, h, now);
                s.told = told.min(65536);
                if h.is(ACK) {
                    let first = s.segs.pop_front();
                    if let Some(x) = first.filter(|x| !x.again) {
                        s.measured(now - x.sent);
                    }
                    s.una = 1;
                    s.phase = Open;
                    s.backoff = 0;
                    s.due.resend = None;
                    s.wnd_from = (0, 1);
                    s.ack_now = true;
                    s.heard = now;
                    self.keep(s, now);
                } else {
                    // Both began at the same time.
                    s.phase = SynReceived;
                    self.emit(s, 0, 0, SYN | ACK, now);
                }
                return true;
            }
            _ => {}
        }
        let len = h.data.len() as u64;
        let from = place(h.seq, s.irs, s.rcv);
        if h.is(SYN) && s.phase == SynReceived && from == 0 && !h.is(ACK) && !h.is(RST) {
            self.resend(s, 0, now); // our answer got lost
            return true;
        }
        // An old packet that wandered about, seen by its time.
        if let (Some((v, _)), true, false) = (h.stamp, s.stamps, h.is(RST)) {
            if (v.wrapping_sub(s.recent) as i32) < 0 && now - s.recent_at < 24 * 86400 * SECOND {
                self.object(s, h, now);
                return true;
            }
        }
        let to = from + (len + h.is(FIN) as u64 + h.is(SYN) as u64) as i64;
        let (rcv, told) = (s.rcv as i64, s.told.max(s.rcv) as i64);
        let inside = if to == from { (rcv..=told).contains(&from) } else { from <= told && to > rcv };
        if !inside {
            // Something we have already, or a question whether we live.
            if !h.is(RST) {
                self.object(s, h, now);
                if s.phase == TimeWait {
                    s.due.end = Some(now + TIME_WAIT);
                }
            }
            return true;
        }
        if h.is(RST) {
            if from == rcv {
                let e = match s.phase {
                    SynReceived if self.called => None,
                    CloseWait => Some(EPIPE),
                    TimeWait | Closing | LastAck => None,
                    _ => Some(ECONNRESET),
                };
                self.finish(s, e);
            } else {
                self.object(s, h, now); // a guess? Who is real will repeat it
            }
            return true;
        }
        if h.is(SYN) {
            self.object(s, h, now);
            return true;
        }
        if !h.is(ACK) {
            return true;
        }
        if s.phase == SynReceived {
            if ack != 1 {
                return false;
            }
            if self.called && !self.parent.upgrade().is_some_and(|l| l.has_room()) {
                return true; // later: it will ask again
            }
            if let Some(x) = s.segs.pop_front().filter(|x| !x.again) {
                s.measured(now - x.sent);
            }
            s.una = 1;
            s.phase = Open;
            s.backoff = 0;
            s.due.resend = None;
            s.wnd = (h.wnd as u64) << if s.wnd_scale == u8::MAX { 0 } else { s.wnd_scale };
            s.wnd_most = s.wnd;
            s.wnd_from = (from as u64, 1);
            self.keep(s, now);
        }
        if ack > s.nxt as i64 || ack < s.una as i64 - s.wnd_most.max(65536) as i64 {
            self.object(s, h, now); // about something we never sent, or long ago
            return true;
        }
        if let Some((v, _)) = h.stamp {
            if s.stamps && from <= s.acked as i64 && (v.wrapping_sub(s.recent) as i32) >= 0 {
                (s.recent, s.recent_at) = (v, now);
            }
        }
        s.heard = now;
        s.keep_tries = 0;
        self.acked(s, h, ack, now);
        if s.phase == Closed {
            return true;
        }
        // How much room is there on the other side?
        if ack >= s.una as i64 {
            let here = (from.max(0) as u64, ack as u64);
            if s.wnd_from.0 < here.0 || s.wnd_from.0 == here.0 && s.wnd_from.1 <= here.1 {
                s.wnd = (h.wnd as u64) << if s.wnd_scale == u8::MAX { 0 } else { s.wnd_scale };
                s.wnd_most = s.wnd_most.max(s.wnd);
                s.wnd_from = here;
            }
        }
        if s.alone && len > 0 && to > rcv && s.phase != TimeWait {
            // Nobody will ever read this.
            let at = s.nxt;
            self.emit(s, at, 0, RST | ACK, now);
            self.finish(s, None);
            return true;
        }
        self.take(s, from, h, now);
        true
    }
    /// Something is odd about a packet: tell them where we are. Not too often:
    /// if they find our answer just as odd, this would never end.
    fn object(&self, s: &mut State, h: &Head, now: u64) {
        if !h.data.is_empty() || h.is(FIN) || now - s.objected >= 500 * MS {
            s.objected = now;
            s.ack_now = true;
        }
    }
    /// The part of a packet that is about what we sent.
    fn acked(&self, s: &mut State, h: &Head, ack: i64, now: u64) {
        let flight = s.flight();
        let mut arrived = 0;
        let more = ack > s.una as i64;
        let ack = ack.max(0) as u64;
        // A time stamp that comes back tells how long the way is. Else a
        // packet that was sent only once.
        let echo = h.stamp.filter(|t| s.stamps && t.1 != 0).map(|t| s.stamp(now).wrapping_sub(t.1) as u64 * MS).filter(|r| *r < 600 * SECOND);
        let mut sample = None;
        let mut newest: Option<(u64, u64, bool)> = None;
        let mut best = |x: &Seg| {
            if newest.is_none_or(|n| (x.sent, x.to) > (n.0, n.1)) {
                newest = Some((x.sent, x.to, x.again));
            }
        };
        if more {
            while let Some(x) = s.segs.front_mut() {
                if x.to <= ack {
                    if !x.sacked {
                        arrived += x.len();
                        best(x);
                        if !x.again {
                            sample = Some(now - x.sent);
                        }
                        if x.to < s.highest && !x.again {
                            s.reordered = true;
                        }
                    }
                    s.highest = s.highest.max(x.to);
                    s.segs.pop_front();
                } else {
                    if x.from < ack {
                        arrived += (ack - x.from) as usize;
                        x.from = ack;
                    }
                    break;
                }
            }
            let gone = (ack.min(s.end) - s.una.max(1).min(s.end)) as usize;
            s.out.advance(gone);
            s.wnd = s.wnd.saturating_sub(ack - s.una);
            s.una = ack;
            s.dup_acks = 0;
            s.since = now;
            s.backoff = 0;
            s.probed = false;
        }
        let mut news = false;
        if s.sack {
            for (a, b) in &h.sacks[..h.sack_count] {
                let (a, b) = (place(*a, s.iss, s.una), place(*b, s.iss, s.una));
                if a < s.una as i64 || b <= a || b > s.nxt as i64 {
                    continue;
                }
                let (a, b) = (a as u64, b as u64);
                let first = s.segs.partition_point(|x| x.from < a);
                for x in s.segs.range_mut(first..) {
                    if x.to > b {
                        break;
                    }
                    if !x.sacked {
                        (x.sacked, x.lost, news) = (true, false, true);
                        arrived += x.len();
                        best(x);
                        if !x.again {
                            sample = Some(now - x.sent);
                            if x.to < s.highest {
                                s.reordered = true;
                            }
                        }
                        s.highest = s.highest.max(x.to);
                    }
                }
            }
        } else if !more && ack == s.una && h.data.is_empty() && !h.is(FIN) && !s.segs.is_empty() && (h.wnd as u64) << if s.wnd_scale == u8::MAX { 0 } else { s.wnd_scale } == s.wnd {
            // The same again: something after it arrived.
            s.dup_acks += 1;
            // Three of them, or as many as there can be.
            let few = s.segs.len() < 4 && s.nxt >= s.end;
            if s.dup_acks == if few { (s.segs.len() as u32 - 1).max(1) } else { 3 } {
                s.segs[0].lost = true;
            }
        }
        if arrived > 0 {
            if let Some(r) = sample.or(echo.filter(|_| more)) {
                s.measured(r);
            }
        }
        if let Some((sent, to, again)) = newest {
            let rtt = now - sent;
            // An answer that came too soon is about the first try.
            if !(again && rtt < s.least_rtt.min(s.srtt)) {
                s.newest_rtt = rtt;
                if (sent, to) > s.newest {
                    s.newest = (sent, to);
                }
            }
        }
        if s.recovery.is_some_and(|r| s.una >= r) {
            (s.recovery, s.rescue) = (None, false);
        } else if s.recovery.is_some() && more && !s.sack {
            if let Some(x) = s.segs.front_mut() {
                x.lost = true; // the next hole
            }
        }
        self.find_lost(s, now);
        if (s.recovery.is_none() || s.rescue) && arrived > 0 {
            self.faster(s, arrived, flight, now);
        }
        if more || news {
            self.expect(s, now, true);
        }
        // Did they hear that we are done?
        if s.fin && s.una > s.end {
            match s.phase {
                FinWait1 => {
                    s.phase = FinWait2;
                    if s.alone {
                        s.due.end = Some(now + TIME_WAIT);
                    }
                }
                Closing => self.rest(s, now),
                LastAck => self.finish(s, None),
                _ => {}
            }
        }
    }
    /// A packet counts as lost once one that was sent clearly later arrived.
    fn find_lost(&self, s: &mut State, now: u64) {
        s.due.order = None;
        if s.newest.0 == 0 {
            return;
        }
        let ahead = s.segs.iter().filter(|x| x.sacked).count();
        let wait = if !s.reordered && (s.recovery.is_some() || ahead >= 3) { 0 } else { (s.least_rtt / 4).min(s.srtt) };
        let (newest, rtt) = (s.newest, s.newest_rtt);
        let mut later = 0;
        let mut any = s.segs.front().is_some_and(|x| x.lost && !x.again) && !s.sack;
        for x in s.segs.iter_mut().filter(|x| !x.sacked && !x.lost) {
            if (x.sent, x.to) >= newest {
                continue;
            }
            let until = x.sent + rtt + wait;
            if until <= now {
                x.lost = true;
                any = true;
            } else {
                later = later.max(until - now);
            }
        }
        if later > 0 {
            s.due.order = Some(now + later);
        }
        if any && s.recovery.is_none() {
            s.recovery = Some(s.nxt);
            self.slower(s);
        }
    }
    fn slower(&self, s: &mut State) {
        let mss = self.mss(s);
        let w = (s.cwnd / mss) as u64;
        // Sooner than last time: somebody else needs room, too.
        s.top.most = if w < s.top.most { w * 17 / 20 } else { w };
        s.top.began = 0;
        s.ssthresh = (s.cwnd * 7 / 10).max(2 * mss);
        s.cwnd = s.ssthresh;
    }
    fn faster(&self, s: &mut State, arrived: usize, flight: usize, now: u64) {
        // Only if we really used what we had.
        if flight + 2 * self.mss(s) < s.cwnd / if s.cwnd < s.ssthresh { 2 } else { 1 } || s.cwnd >= 2 * MOST {
            return;
        }
        if s.cwnd < s.ssthresh {
            s.cwnd += arrived;
            return;
        }
        let mss = self.mss(s);
        let w = (s.cwnd / mss) as u64;
        let t = &mut s.top;
        if t.began == 0 {
            t.began = now;
            t.start = w;
            t.slow = w * 1000;
            // K = cube root of ((most - now) / 0.4), in milliseconds
            t.k = root((t.most.saturating_sub(w)) * 10 / 4 * 1_000_000_000);
            t.most = t.most.max(w);
        }
        let at = (now - t.began + s.srtt) / MS;
        let d = at.abs_diff(t.k).min(1_000_000);
        // 0.4 * d^3 in packets, d in seconds
        let step = d * d * d / 1000 * 4 / 10_000_000;
        let goal = if at >= t.k { t.most + step } else { t.most.saturating_sub(step) }.max(t.start).min(w * 3 / 2 + 1);
        t.slow += 529 * arrived as u64 / mss as u64 / w.max(1) + 529 * (arrived % mss) as u64 / mss as u64 / w.max(1);
        let goal = goal.max(t.slow / 1000);
        if goal > w {
            // In small steps, so that the goal is reached one round later.
            s.cwnd += ((goal - w) as usize * arrived / w.max(1) as usize).min(arrived);
        }
    }
    /// The part of a packet that is data.
    fn take(&self, s: &mut State, from: i64, h: &Head, now: u64) {
        let fin_at = from + h.data.len() as i64;
        if h.is(FIN) && s.receiving() && fin_at <= s.told as i64 {
            s.their_fin = Some(fin_at as u64);
        }
        if !h.data.is_empty() && s.receiving() {
            let cut = (s.rcv as i64 - from).max(0) as usize;
            let a = from.max(s.rcv as i64) as u64;
            let most = (s.told.max(s.rcv) - a.min(s.told)) as usize;
            let data = h.data.get(cut..).unwrap_or(&[]);
            let data = &data[..data.len().min(most)];
            let b = a + data.len() as u64;
            let at = s.unread + (a - s.rcv) as usize;
            // With memory short, what came early goes first: it comes again.
            let most = budget(s.cell);
            let full = kept(s.cell) > if a == s.rcv { most / 2 * 3 } else { most };
            if data.is_empty() || full || !s.data.put(at, data) {
                s.ack_now = true;
            } else if a == s.rcv {
                let hole = !s.later.is_empty();
                let mut to = b;
                // What came early may fit now.
                while let Some(i) = s.later.iter().position(|l| l.0 <= to) {
                    to = to.max(s.later.remove(i).1);
                }
                let n = (to - s.rcv) as usize;
                s.rcv = to;
                s.unread += n;
                s.ack_count += n;
                // Every second full packet. How full they are only shows:
                // options take some of it, and not everybody uses all.
                s.got = s.got.max(h.data.len().min(1460));
                if hole || s.ack_count >= 2 * s.got {
                    s.ack_now = true;
                }
            } else {
                // Early. Say at once what is missing.
                let (mut a, mut b) = (a, b);
                s.later.retain(|l| {
                    if l.0 <= b && a <= l.1 {
                        (a, b) = (a.min(l.0), b.max(l.1));
                        return false;
                    }
                    true
                });
                s.later.insert(0, (a, b));
                if s.later.len() > 512 {
                    s.later.pop();
                }
                s.ack_now = true;
            }
        }
        if s.their_fin.is_some_and(|f| f == s.rcv) && s.receiving() {
            s.rcv += 1;
            s.told = s.told.max(s.rcv);
            s.ack_now = true;
            match s.phase {
                Open => s.phase = CloseWait,
                FinWait1 => s.phase = Closing,
                _ => self.rest(s, now),
            }
        } else if h.is(FIN) {
            s.ack_now = true;
        }
    }
    /// Done. For a while packets may still be under way.
    fn rest(&self, s: &mut State, now: u64) {
        s.phase = TimeWait;
        s.segs.clear();
        s.due = Due { end: Some(now + TIME_WAIT), ..Default::default() };
    }

    // ---- time ----
    fn keep(&self, s: &mut State, now: u64) {
        s.due.alive = self.options.flag(1, 9).then(|| now + self.seconds(4, 7200));
    }
    fn seconds(&self, name: i32, usual: u64) -> u64 {
        self.options.number(6, name).map_or(usual, |n| n.clamp(1, 32767) as u64) * SECOND
    }
    /// An option was set that has to do with time or with waiting data.
    pub fn changed(&self) {
        let now = time::now();
        let mut s = self.s.lock();
        s.cork = self.options.flag(6, 3);
        if s.connected() {
            self.keep(&mut s, now);
            self.push(&mut s, now);
            self.arm(&s);
        }
    }
    /// One timer for all, set for the first of them. One that rings too early
    /// does no harm.
    fn arm(&self, s: &State) {
        let d = &s.due;
        let Some(next) = [d.resend, d.probe, d.order, d.window, d.ack, d.alive, d.end].into_iter().flatten().min() else { return };
        if self.timer.get().is_some_and(|t| t.0 <= next) {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        if let Some(old) = self.timer.replace(Some(time::add(next, What::Ring(me)))) {
            time::remove(old);
        }
    }
    fn expire(&self, s: &mut State, now: u64) {
        let past = |t: &mut Option<u64>| {
            if t.is_some_and(|t| t <= now) {
                *t = None;
                true
            } else {
                false
            }
        };
        if past(&mut s.due.end) {
            return self.finish(s, None);
        }
        if past(&mut s.due.ack) {
            s.ack_now = true;
        }
        if past(&mut s.due.order) {
            self.find_lost(s, now);
        }
        if past(&mut s.due.alive) {
            let (idle, every) = (self.seconds(4, 7200), self.seconds(5, 75));
            let most = self.options.number(6, 6).unwrap_or(9).max(1) as u32;
            if now < s.heard + idle {
                s.due.alive = Some(s.heard + idle);
            } else if s.keep_tries >= most {
                return self.finish(s, Some(ETIMEDOUT));
            } else {
                s.keep_tries += 1;
                s.due.alive = Some(now + every);
                self.ask(s, now);
            }
        }
        if past(&mut s.due.window) {
            // Nobody answers for a long time: then nobody is there.
            if now - s.heard > self.patience(s) {
                return self.finish(s, Some(ETIMEDOUT));
            }
            let wait = s.rto();
            s.backoff += 1;
            self.push(s, now);
            if s.segs.is_empty() {
                self.ask(s, now);
                s.due.window = Some(now + wait);
            }
        }
        if past(&mut s.due.probe) && !s.segs.is_empty() {
            // The end of what we sent may be lost, and nobody would tell us.
            s.probed = true;
            let old = s.nxt;
            let cwnd = s.cwnd;
            s.cwnd += self.mss(s);
            self.push(s, now);
            s.cwnd = cwnd;
            if s.nxt == old {
                let last = s.segs.iter().rposition(|x| !x.sacked);
                if let Some(i) = last {
                    self.resend(s, i, now);
                }
            }
            s.due.probe = None;
            s.due.resend = Some(now + s.rto());
        }
        if past(&mut s.due.resend) && !s.segs.is_empty() {
            if now - s.since > self.patience(s) {
                let e = if s.phase == SynReceived { None } else { Some(ETIMEDOUT) };
                return self.finish(s, e);
            }
            if s.backoff == 0 && s.connected() {
                let mss = self.mss(s);
                self.slower(s);
                (s.recovery, s.rescue) = (Some(s.nxt), true);
                s.newest = (0, 0);
                s.cwnd = mss;
            }
            s.backoff += 1;
            if s.backoff == 3 && s.shrunk > 1200 && s.mss > 1200 {
                s.shrunk = 1200; // perhaps large packets never arrive
            }
            for x in s.segs.iter_mut() {
                (x.lost, x.sacked) = (!x.sacked, x.sacked);
            }
            // They may have changed their mind about what they said to have.
            if s.backoff > 1 {
                s.segs.iter_mut().for_each(|x| (x.lost, x.sacked) = (true, false));
            }
            if let Some(i) = s.segs.iter().position(|x| x.lost) {
                self.resend(s, i, now);
            }
            s.due.probe = None;
            s.due.resend = Some(now + s.rto());
        }
    }
    /// How long we go on without any answer.
    fn patience(&self, s: &State) -> u64 {
        let own = self.options.number(6, 18).filter(|n| *n > 0);
        match (s.phase, own) {
            (SynReceived, _) => 30 * SECOND,
            (_, Some(ms)) => ms as u64 * MS,
            (SynSent, _) => 127 * SECOND,
            _ if s.alone => 100 * SECOND,
            _ => 900 * SECOND,
        }
    }
    /// A packet that has to be answered: from before the current place.
    fn ask(&self, s: &mut State, now: u64) {
        let at = s.nxt - 1;
        self.emit(s, at, 0, ACK, now);
    }

    // ---- for the program ----
    /// Ok when connected, EAGAIN while it is under way.
    pub fn ready(&self) -> Res<()> {
        let mut s = self.s.lock();
        if let Some(e) = s.error.take() {
            return Err(e);
        }
        match s.phase {
            SynSent | SynReceived => Err(EAGAIN),
            Closed if !s.told_connected => Err(ECONNABORTED),
            _ => {
                s.told_connected = true;
                Ok(())
            }
        }
    }
    pub fn connecting(&self) -> bool {
        matches!(self.s.lock().phase, SynSent | SynReceived)
    }
    /// Whether the program knows already how connecting went.
    pub fn known(&self) -> bool {
        self.s.lock().told_connected
    }
    pub fn error(&self) -> i32 {
        self.s.lock().error.take().map_or(0, |e| e.0)
    }
    pub fn send(&self, f: &File, buf: &mut Buf, m: &Message, timeout: Option<u64>) -> Res {
        let total = buf.left();
        let nonblock = f.nonblock() || m.flags & MSG_DONTWAIT != 0;
        let deadline = timeout.filter(|_| !nonblock).map(time::deadline);
        let mut done = 0;
        loop {
            let mut op = || -> Res {
                let mut s = self.s.lock();
                if let Some(e) = s.error.take() {
                    return Err(e);
                }
                match s.phase {
                    SynSent | SynReceived => return Err(EAGAIN),
                    Open | CloseWait if !s.fin => {}
                    _ => return Err(EPIPE),
                }
                if total == 0 {
                    return Ok(0);
                }
                let room = s.queue().saturating_sub(s.queued());
                if room == 0 {
                    return Err(EAGAIN);
                }
                let at = s.queued();
                let n = s.out.fill(at, buf, room)?;
                s.end += n as u64;
                let now = time::now();
                // After a long pause nobody knows how fast is good.
                if s.segs.is_empty() && s.srtt > 0 && now - s.since > s.rto() {
                    s.cwnd = s.cwnd.min(10 * self.mss(&s));
                    s.top.began = 0;
                }
                self.push(&mut s, now);
                self.arm(&s);
                Ok(n)
            };
            match wait::retry_for(nonblock, deadline, |a| a(&self.can_write), &mut op) {
                Ok(n) => {
                    done += n;
                    if done >= total {
                        return Ok(done);
                    }
                }
                Err(_) if done > 0 => return Ok(done),
                Err(EPIPE) if m.flags & MSG_NOSIGNAL == 0 => return Err(broken_pipe()),
                Err(e) => return Err(e),
            }
        }
    }
    pub fn recv(&self, f: &File, buf: &mut Buf, flags: u32, timeout: Option<u64>) -> Res<Received> {
        let nonblock = f.nonblock() || flags & MSG_DONTWAIT != 0;
        let deadline = timeout.filter(|_| !nonblock).map(time::deadline);
        let want = buf.left();
        let peek = flags & MSG_PEEK != 0;
        let mut out = Received::default();
        loop {
            let mut op = || -> Res<bool> {
                let mut s = self.s.lock();
                if s.unread == 0 {
                    if let Some(e) = s.error.take() {
                        return if e == EPIPE { Ok(true) } else { Err(e) };
                    }
                    let more = s.receiving() && !s.deaf;
                    return if matches!(s.phase, SynSent | SynReceived) || more && want > 0 { Err(EAGAIN) } else { Ok(true) };
                }
                let most = s.unread;
                let n = s.data.drain(0, buf, most)?;
                out.n += n;
                if !peek {
                    s.data.advance(n);
                    s.unread -= n;
                    // Tell them if that made much more room.
                    if s.receiving() && s.edge(&self.options) > s.told {
                        let at = s.nxt;
                        self.emit(&mut s, at, 0, ACK, time::now());
                    }
                }
                Ok(flags & MSG_WAITALL == 0 || peek || out.n >= want)
            };
            match wait::retry_for(nonblock, deadline, |a| a(&self.can_read), &mut op) {
                Ok(true) => break,
                Ok(false) => continue,
                Err(_) if out.n > 0 => break,
                Err(e) => return Err(e),
            }
        }
        out.full = out.n;
        Ok(out)
    }
    fn no_more(&self, s: &mut State, now: u64) {
        if s.fin {
            return;
        }
        match s.phase {
            Open => s.phase = FinWait1,
            CloseWait => s.phase = LastAck,
            _ => return,
        }
        s.fin = true;
        s.cork = false;
        self.push(s, now);
    }
    pub fn shutdown(&self, how: u32) -> Res<()> {
        {
            let mut s = self.s.lock();
            if !s.connected() {
                return Err(ENOTCONN);
            }
            if how != 1 {
                s.deaf = true;
            }
            if how != 0 {
                self.no_more(&mut s, time::now());
                self.arm(&s);
            }
        }
        self.wake();
        Ok(())
    }
    /// Ends it at once, and says so.
    pub fn abort(&self) {
        let mut s = self.s.lock();
        s.alone = true;
        if !matches!(s.phase, SynSent | Closed | TimeWait) {
            let at = s.nxt;
            self.emit(&mut s, at, 0, RST | ACK, time::now());
        }
        self.finish(&mut s, None);
    }
    /// The program is done with it. What it sent still goes out.
    pub fn close(&self) {
        let now = time::now();
        let linger = self.options.get(1, 13).filter(|v| v.len() >= 8 && v[..4] != [0; 4] && v[4..8] == [0; 4]).is_some();
        let mut s = self.s.lock();
        if s.unread > 0 || linger || matches!(s.phase, SynSent | SynReceived) {
            drop(s);
            return self.abort();
        }
        s.alone = true;
        self.no_more(&mut s, now);
        if s.phase == FinWait2 {
            s.due.end = Some(now + TIME_WAIT);
        }
        if s.phase != Closed {
            self.arm(&s);
        }
    }
    pub fn poll(&self) -> u32 {
        let s = self.s.lock();
        if s.error.is_some() {
            return POLLIN | POLLRDNORM | POLLOUT | POLLWRNORM | POLLERR | POLLHUP | POLLRDHUP;
        }
        if matches!(s.phase, SynSent | SynReceived) {
            return 0;
        }
        let mut e = 0;
        let done = !s.receiving();
        if s.unread > 0 || done || s.deaf {
            e |= POLLIN | POLLRDNORM;
        }
        if done || s.deaf {
            e |= POLLRDHUP;
        }
        if s.fin || s.phase == Closed || s.queued() < s.queue() / 3 * 2 {
            e |= POLLOUT | POLLWRNORM;
        }
        if s.phase == Closed || done && s.fin {
            e |= POLLHUP;
        }
        e
    }
    pub fn waiting(&self) -> usize {
        self.s.lock().unread
    }
    pub fn unsent(&self) -> usize {
        self.s.lock().queued()
    }
}
impl Alarm for Tcb {
    fn ring(self: Arc<Self>) {
        let now = time::now();
        self.timer.set(None);
        let mut s = self.s.lock();
        if s.phase == Closed {
            return;
        }
        self.expire(&mut s, now);
        if s.phase != Closed {
            self.push(&mut s, now);
            self.arm(&s);
        }
        let end = s.phase == Closed;
        drop(s);
        if end {
            self.wake();
        }
    }
}
/// The cube root, rounded down.
fn root(n: u64) -> u64 {
    let (mut lo, mut hi) = (0u64, 2_642_245);
    while lo < hi {
        let m = (lo + hi).div_ceil(2);
        if m * m * m <= n {
            lo = m;
        } else {
            hi = m - 1;
        }
    }
    lo
}
