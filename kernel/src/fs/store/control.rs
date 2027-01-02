//! /dev/store: a program writes one command at a time, as text, and reads what
//! there is.
//!
//!   format vda [erase]      an empty file system on a disk
//!   open vda                look for one there
//!   close vda [drop]        save (or not) and forget it
//!   create vda:NAME         a volume
//!   snapshot vda:NAME vda:NAME@WHEN
//!   copy vda:NAME@WHEN vda:NEW
//!   rename vda:NAME vda:NEW
//!   delete vda:NAME
//!   mount vda:NAME /place
//!   unmount /place
//!   show /folder /place     the folder is at the second place too, only to be read
//!   hide /place
//!   check vda [data]        compare everything with everything
//!   unlock vda BLOCK KEY    what is encrypted from that block on becomes the disk
//!                           vda-clear; the key are 64 bytes, as 128 letters
//!
//! All that is for root. Other users can have volumes of their own, whose names
//! begin with the user's number and a dot, and mount them on folders of theirs.
use super::*;
use crate::dev::disk;
use crate::fs::file::{File, Ops};
use core::fmt::Write;

pub struct Control;
fn store(name: &str) -> Res<Arc<Store>> {
    STORES.lock().iter().find(|s| s.name == name).cloned().ok_or(ENODEV)
}
fn disk(name: &str) -> Res<Arc<dyn Disk>> {
    disk::all().into_iter().find(|d| d.name == name).map(|d| d.disk).ok_or(ENODEV)
}
/// Has the disk a file system of ours, or is it in use by one?
pub fn uses(d: &Arc<dyn Disk>) -> bool {
    STORES.lock().iter().any(|s| disk::touch(&s.disk, d))
}
fn volume(s: &str) -> Res<(Arc<Store>, &str)> {
    let (d, name) = s.split_once(':').ok_or(EINVAL)?;
    if name.is_empty() || name.len() > 100 || name.chars().any(|c| c.is_whitespace() || c.is_control() || c == '/') {
        return Err(EINVAL);
    }
    Ok((store(d)?, name))
}
/// Only a disk without anything on it is formatted without asking twice.
fn is_empty(d: &dyn Disk) -> Res<bool> {
    for b in (0..EDGE * 4).chain(d.blocks().saturating_sub(EDGE)..d.blocks()) {
        if bytes(&read_block(d, b)?).iter().any(|x| *x != 0) {
            return Ok(false);
        }
    }
    Ok(true)
}
/// May this user do that?
fn may(user: u32, w: &[&str]) -> Res<()> {
    let own = |v: &str| v.split_once(':').and_then(|(_, n)| n.split_once('.')).is_some_and(|(n, _)| *n == *format!("{user}"));
    let good = match w {
        ["create" | "delete", v] => own(v),
        ["snapshot" | "copy" | "rename", v, new] => own(v) && own(new),
        ["mount", v, place] => own(v) && at(place)?.inode.stat().uid == user,
        ["unmount", place] => {
            let v = at(place)?.inode.stored().ok_or(EINVAL)?.vol.clone();
            let name = v.store.core.lock().vols.get(&v.id).map(|r| format!(":{}", r.name));
            name.is_some_and(|n| own(&n))
        }
        _ => false,
    };
    if good && crate::proc::may_lead(user) && crate::cell::here() == 0 { Ok(()) } else { Err(EPERM) }
}
fn run(line: &str) -> Res<()> {
    // One at a time.
    static TURN: Turn = Turn::new();
    let _turn = TURN.take();
    let w: Vec<&str> = line.split_whitespace().collect();
    let c = crate::proc::cred();
    if !c.has(crate::proc::cap::SYS_ADMIN) {
        may(c.euid, &w)?;
    }
    match w[..] {
        ["unlock", d, first, key] => {
            let k = disk(d)?;
            if uses(&k) {
                return Err(EBUSY);
            }
            let hex: Vec<u8> = (0..64).map_while(|i| u8::from_str_radix(key.get(2 * i..2 * i + 2)?, 16).ok()).collect();
            let key: [u8; 64] = hex.try_into().map_err(|_| EINVAL)?;
            disk::unlock(d, k, first.parse().map_err(|_| EINVAL)?, &key)?;
            crate::dev::name_disks()
        }
        ["lock", d] => {
            let k = disk(d)?;
            if uses(&k) {
                return Err(EBUSY);
            }
            disk::lock(&k);
            crate::dev::name_disks()
        }
        ["format", d] | ["format", d, "erase"] => {
            let k = disk(d)?;
            if uses(&k) || disk::locks(&k).is_some() {
                return Err(EBUSY);
            }
            if w.len() < 3 && !is_empty(&*k)? {
                return Err(EEXIST);
            }
            Store::format(&k)
        }
        ["open", d] => {
            let k = disk(d)?;
            if uses(&k) || disk::locks(&k).is_some() {
                return Err(EBUSY);
            }
            let s = Store::open(k, d)?;
            STORES.lock().push(s);
            Ok(())
        }
        ["close", d] => store(d)?.close(false),
        ["close", d, "drop"] => store(d)?.close(true),
        ["create", v] if !v.contains('@') => volume(v).and_then(|(s, n)| s.create(n, (c.euid, c.egid))),
        ["snapshot", v, new] => {
            let ((s, n), (t, m)) = (volume(v)?, volume(new)?);
            if !Arc::ptr_eq(&s, &t) || m.split_once('@').is_none_or(|x| x.0 != n || x.1.is_empty()) {
                return Err(EINVAL);
            }
            s.snapshot(n, m)
        }
        ["copy", v, new] if !new.contains('@') => {
            let ((s, n), (t, m)) = (volume(v)?, volume(new)?);
            if !Arc::ptr_eq(&s, &t) {
                return Err(EINVAL);
            }
            s.copy(n, m)
        }
        ["rename", v, new] if !new.contains('@') => {
            let ((s, n), (t, m)) = (volume(v)?, volume(new)?);
            if !Arc::ptr_eq(&s, &t) {
                return Err(EINVAL);
            }
            s.rename(n, m)
        }
        ["delete", v] => volume(v).and_then(|(s, n)| s.delete(n)),
        ["mount", v, place] => {
            let (s, n) = volume(v)?;
            let at = at(place)?;
            if !at.is_dir() {
                return Err(ENOTDIR);
            }
            s.mount(n, &at)
        }
        ["unmount", place] => {
            let d = at(place)?;
            let vol = d.inode.stored().ok_or(EINVAL)?.vol.clone();
            if !vol.mounted_at(&d) {
                return Err(EINVAL);
            }
            vol.store.sync()?;
            {
                let _commit = vol.store.commit.take();
                if vol.in_use(&d.d) {
                    return Err(EBUSY);
                }
                unmount(&d.mnt)?;
            }
            vol.store.sync()?;
            let _commit = vol.store.commit.take();
            vol.store.mounted.lock().retain(|m| !Arc::ptr_eq(m, &vol));
            Ok(())
        }
        ["show", from, place] => show(&at(from)?, &at(place)?),
        ["hide", place] => hide(&at(place)?),
        ["root", place] => {
            let d = at(place)?;
            if !d.inode.stored().is_some_and(|i| i.vol.mounted_at(&d)) {
                return Err(EINVAL);
            }
            become_root(&d)
        }
        ["check", d] => store(d)?.check(false).map(|_| ()),
        ["check", d, "data"] => store(d)?.check(true).map(|_| ()),
        _ => Err(EINVAL),
    }
}
fn list() -> String {
    let mut out = String::new();
    for disk::Known { name, disk: d, .. } in disk::all() {
        let s = store(&name);
        let _ = write!(out, "disk {} blocks {}", name, d.blocks());
        let Ok(s) = s else {
            out.push_str(" closed\n");
            continue;
        };
        let _ = writeln!(out, " free {} held {} state {} {} mended {} forgot {}", s.counts.free.get(), s.counts.held.get(), s.safe.get(), if s.dead.get() { "failed" } else { "good" }, s.counts.mended.get(), s.counts.forgot.get());
        let _ = writeln!(out, "memory {} pages {} unsaved {}", name, s.pages.get(), s.unsaved.get());
        for v in s.core.lock().vols.values() {
            let _ = writeln!(out, "{} {}:{} used {} time {}", if v.state != 0 { "snapshot" } else { "volume" }, name, v.name, v.tree.used, v.time / 1_000_000_000);
        }
    }
    out
}
impl Ops for Control {
    fn read(&self, _: &File, buf: &mut Buf, off: u64) -> Res {
        let l = list();
        buf.put(l.as_bytes().get(off as usize..).unwrap_or(&[]))
    }
    fn write(&self, _: &File, buf: &mut Buf, _: u64) -> Res {
        if buf.left() > 4096 {
            return Err(EINVAL);
        }
        let b = buf.take_all()?;
        run(core::str::from_utf8(&b).map_err(|_| EINVAL)?)?;
        Ok(b.len())
    }
    fn seekable(&self) -> bool {
        true
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
