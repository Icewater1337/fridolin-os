//! Sockets, and the network below them: `wire` (cards, addresses, IP), `tcp`,
//! and `inet`, which decides between the network and the short way inside the
//! machine.
mod bytes;
pub mod flight;
pub mod inet;
pub mod netlink;
pub mod stream;
pub mod tcp;
pub mod unix;
pub mod wire;

use crate::cell;
use crate::errno::*;
use crate::fs::file::*;
use crate::fs::{self, File};
use crate::mm::user::Buf;
use crate::sync::Mutex;
use self::flight::Files;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

pub const AF_UNIX: u16 = 1;
pub const AF_INET: u16 = 2;
pub const AF_INET6: u16 = 10;
pub const AF_NETLINK: u16 = 16;
pub const STREAM: i32 = 1;
pub const DGRAM: i32 = 2;
pub const RAW: i32 = 3;
pub const SEQPACKET: i32 = 5;

pub const MSG_PEEK: u32 = 2;
pub const MSG_CTRUNC: u32 = 8;
pub const MSG_TRUNC: u32 = 0x20;
pub const MSG_DONTWAIT: u32 = 0x40;
pub const MSG_WAITALL: u32 = 0x100;
pub const MSG_NOSIGNAL: u32 = 0x4000;
pub const MSG_CMSG_CLOEXEC: u32 = 0x4000_0000;

/// Who is on the other side.
#[derive(Clone, Copy, Default)]
pub struct Peer {
    pid: i32,
    uid: u32,
    gid: u32,
    cell: u16,
}
impl Peer {
    /// pid, uid, gid, as the caller sees them.
    pub fn seen(&self) -> [u32; 3] {
        let here = cell::here();
        let pid = if here == 0 || self.cell == here { cell::seen(self.pid) } else { 0 };
        [pid as u32, cell::uid(self.uid), cell::gid(self.gid)]
    }
}
pub fn me() -> Peer {
    let c = crate::proc::cred();
    Peer { pid: crate::sched::try_current().map_or(0, |t| t.proc.pid), uid: c.euid, gid: c.egid, cell: cell::here() }
}
#[derive(Default)]
pub struct Message {
    pub to: Option<Vec<u8>>,
    pub files: Files,
    pub flags: u32,
}
#[derive(Default)]
pub struct Received {
    pub n: usize,
    pub full: usize, // length of the whole datagram
    pub from: Vec<u8>,
    pub files: Vec<Arc<File>>,
    pub peer: Option<Peer>,
    pub flags: u32,
}
pub trait Socket: Send + Sync {
    /// Family, type, protocol.
    fn kind(&self) -> (u16, i32, i32);
    fn bind(&self, _f: &File, _addr: &[u8]) -> Res {
        Err(EOPNOTSUPP)
    }
    fn listen(&self, _backlog: usize) -> Res {
        Err(EOPNOTSUPP)
    }
    fn connect(&self, _f: &File, _addr: &[u8]) -> Res {
        Err(EOPNOTSUPP)
    }
    fn accept(&self, _f: &File, _flags: u32) -> Res<Arc<File>> {
        Err(EOPNOTSUPP)
    }
    fn name(&self) -> Vec<u8>;
    fn peer(&self) -> Res<Vec<u8>> {
        Err(ENOTCONN)
    }
    fn send(&self, f: &File, buf: &mut Buf, m: Message) -> Res;
    fn recv(&self, f: &File, buf: &mut Buf, flags: u32) -> Res<Received>;
    fn shutdown(&self, _how: u32) -> Res {
        Err(EOPNOTSUPP)
    }
    fn options(&self) -> &Options;
    /// An option was set.
    fn option_set(&self) {}
    /// An option of ours: whoever calls here gets to that address in a cell.
    fn lead(&self, _addr: &[u8]) -> Res<()> {
        Err(EOPNOTSUPP)
    }
    /// The other one: the cells of this user get here by the first address of their
    /// networks, at the same port.
    fn offer(&self, _user: u32) -> Res<()> {
        Err(EOPNOTSUPP)
    }
    fn error(&self) -> i32 {
        0
    }
    fn listening(&self) -> bool {
        false
    }
    fn peer_cred(&self) -> Option<Peer> {
        None
    }
}
/// Socket options, as they were set.
pub struct Options(Mutex<BTreeMap<(i32, i32), Vec<u8>>>);
impl Options {
    pub fn new() -> Options {
        Options(Mutex::new(BTreeMap::new()))
    }
    pub fn copy(&self) -> Options {
        Options(Mutex::new(self.0.lock().clone()))
    }
    /// An option that is a whole number.
    pub fn number(&self, level: i32, name: i32) -> Option<i32> {
        Some(i32::from_le_bytes(self.get(level, name)?.get(..4)?.try_into().ok()?))
    }
    pub fn set(&self, level: i32, name: i32, v: &[u8]) {
        self.0.lock().insert((level, name), v.to_vec());
    }
    pub fn get(&self, level: i32, name: i32) -> Option<Vec<u8>> {
        self.0.lock().get(&(level, name)).cloned()
    }
    pub fn flag(&self, level: i32, name: i32) -> bool {
        self.get(level, name).is_some_and(|v| v.iter().any(|b| *b != 0))
    }
    /// A receive or send time limit in nanoseconds.
    pub fn timeout(&self, name: i32) -> Option<u64> {
        let v = self.get(1, name)?;
        let s = i64::from_le_bytes(v.get(..8)?.try_into().ok()?);
        let us = i64::from_le_bytes(v.get(8..16)?.try_into().ok()?);
        let ns = (s as u64).saturating_mul(1_000_000_000).saturating_add(us as u64 * 1000);
        (ns > 0).then_some(ns)
    }
}
struct SockInode {
    ino: u64,
}
impl fs::Inode for SockInode {
    fn stat(&self) -> fs::Stat {
        fs::Stat { dev: 8, ino: self.ino, mode: fs::S_IFSOCK | 0o777, nlink: 1, ..Default::default() }
    }
    fn open(&self, _: u32) -> Res<Option<Arc<dyn Ops>>> {
        Err(ENXIO)
    }
}
pub fn file(ops: Arc<dyn Ops>, flags: u32) -> Arc<File> {
    let ino = fs::new_ino();
    let d = fs::label(Arc::new(SockInode { ino }), format!("socket:[{}]", ino));
    File::new(ops, d, flags & O_NONBLOCK | O_RDWR)
}
pub fn socket(family: i32, kind: i32, proto: i32) -> Res<Arc<File>> {
    let flags = kind as u32 & O_NONBLOCK;
    let kind = kind & 0xf;
    let ops: Arc<dyn Ops> = match family as u16 {
        AF_UNIX => {
            if !matches!(kind, STREAM | DGRAM | SEQPACKET) {
                return Err(ESOCKTNOSUPPORT);
            }
            unix::Unix::new(kind)
        }
        f @ (AF_INET | AF_INET6) => match (kind, proto) {
            (STREAM, 0 | 6) => inet::Tcp::new(f),
            (DGRAM, 0 | 17) => inet::Udp::new(f),
            (RAW, _) | (DGRAM, 1 | 58) => return Err(EPERM),
            _ => return Err(EPROTONOSUPPORT),
        },
        AF_NETLINK if proto == 0 => netlink::Netlink::new(kind),
        _ => return Err(EAFNOSUPPORT),
    };
    Ok(file(ops, flags))
}

/// Reads and writes on sockets are receives and sends without extras.
#[macro_export]
macro_rules! socket_ops {
    () => {
        fn read(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
            if buf.left() == 0 {
                return Ok(0);
            }
            Ok(self.recv(f, buf, 0)?.n)
        }
        fn write(&self, f: &File, buf: &mut Buf, _: u64) -> Res {
            self.send(f, buf, $crate::net::Message::default())
        }
        fn socket(&self) -> Option<&dyn $crate::net::Socket> {
            Some(self)
        }
        fn any(&self) -> &dyn core::any::Any {
            self
        }
    };
}
