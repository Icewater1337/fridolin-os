//! What a keyboard says, as the bytes that a terminal gets from it.
use crate::errno::*;
use crate::fs::file::*;
use crate::mm::user::Buf;
use crate::sync::{Mutex, Var};
use crate::time::{self, Alarm, What};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// A layout: what the keys 30 to 56 and 100 give (by their numbers in USB), alone, with
/// shift, and with the right Alt key. A dot in a circle is a key that waits for the next
/// one: it follows the sign it stands for. "·" is nothing.
struct Layout {
    name: &'static str,
    swapped: bool, // y and z
    keys: [&'static str; 3],
    more: &'static str, // letters with the right Alt key: the letter, what it gives
}
// In this order:  1234567890, the two to its right, the two right of P, the one at
// Enter twice, the two right of L, the one below Esc, the three right of M, the one
// right of the left shift key.
const LAYOUTS: [Layout; 4] = [
    Layout { name: "us", swapped: false, keys: ["1234567890-=[]\\\\;'`,./\\", "!@#$%^&*()_+{}||:\"~<>?|", ""], more: "" },
    Layout { name: "uk", swapped: false, keys: ["1234567890-=[]##;'`,./\\", "!\"£$%^&*()_+{}~~:@¬<>?|", "···€···················"], more: "" },
    Layout { name: "de", swapped: true, keys: ["1234567890ß´⊙ü+##öä^⊙,.-<", "!\"§$%&/()=?`⊙Ü*''ÖÄ°;:_>", "·²³···{[]}\\··~·········|"], more: "q@e€mµ" },
    Layout { name: "ch", swapped: true, keys: ["1234567890'^⊙ü¨⊙$$öä§,.-<", "+\"*ç%&/()=?`⊙è!££éà°;:_>", "¦@#°§¬|¢··´⊙~⊙[]}}·{····\\"], more: "e€" },
];
static LAYOUT: Var<usize> = Var::new(0);

/// The sign, and whether it waits for a letter.
fn sign(l: &Layout, level: usize, n: usize) -> Option<(char, bool)> {
    let mut i = l.keys[level].chars().peekable();
    let mut at = 0;
    while let Some(c) = i.next() {
        let waits = i.next_if_eq(&'⊙').is_some();
        if at == n {
            return (c != '·').then_some((c, waits));
        }
        at += 1;
    }
    None
}
pub struct Keyboard {
    down: Var<[u8; 8]>,
    caps: Var<bool>,
    number: Var<bool>,
    lights: Var<bool>, // to be told to the keyboards
    dead: Var<Option<char>>,
    held: Arc<Held>,
}
/// The last key, as long as it is down.
struct Held(Mutex<(Vec<u8>, u64)>);
impl Alarm for Held {
    fn ring(self: Arc<Self>) {
        let (b, due) = self.0.lock().clone();
        if b.is_empty() {
            return;
        }
        if time::now() >= due {
            crate::tty::key_input(&b);
            self.0.lock().1 = time::now() + 33_000_000;
        }
        let due = self.0.lock().1;
        time::add(due, What::Ring(self));
    }
}
impl Keyboard {
    pub fn new() -> Keyboard {
        Keyboard { down: Var::new([0; 8]), caps: Var::new(false), number: Var::new(true), lights: Var::new(false), dead: Var::new(None), held: Arc::new(Held(Mutex::new((Vec::new(), 0)))) }
    }
    pub fn lights(&self) -> u8 {
        self.number.get() as u8 | (self.caps.get() as u8) << 1
    }
    pub fn lights_changed(&self) -> bool {
        self.lights.get()
    }
    pub fn lights_done(&self) {
        self.lights.set(false);
    }
    /// The keys that are down now: first the ones for shift and the like, then up to
    /// six others from the third byte on.
    pub fn report(&self, now: &[u8; 8]) {
        let before = self.down.get();
        if now[2..].contains(&1) {
            return; // too many at once: it does not know which
        }
        self.down.set(*now);
        for k in now[2..].iter().filter(|k| **k > 3 && !before[2..].contains(k)) {
            let b = self.press(*k, now[0]);
            let idle = self.held.0.lock().0.is_empty();
            if b.is_empty() {
                continue;
            }
            crate::tty::key_input(&b);
            *self.held.0.lock() = (b, time::now() + 400_000_000);
            if idle {
                time::add(time::now() + 400_000_000, What::Ring(self.held.clone()));
            }
        }
        if before[2..].iter().any(|k| *k > 3 && !now[2..].contains(k)) {
            self.held.0.lock().0.clear();
        }
    }
    fn press(&self, k: u8, with: u8) -> Vec<u8> {
        let l = &LAYOUTS[LAYOUT.get()];
        let (shift, control) = (with & 0x22 != 0, with & 0x11 != 0);
        let third = with & 0x40 != 0 && !l.keys[2].is_empty();
        let alt = with & 4 != 0 || with & 0x40 != 0 && !third;
        let mut out = Vec::new();
        if alt {
            out.push(0x1b);
        }
        // Keys that stand for a movement carry what else is down in a number.
        let extra = 1 + shift as u8 + 2 * alt as u8 + 4 * control as u8;
        let special = |last: u8| match extra {
            1 if crate::screen::programs_keys() => vec![0x1b, b'O', last],
            1 => vec![0x1b, b'[', last],
            _ => format!("\x1b[1;{}{}", extra, last as char).into_bytes(),
        };
        let numbered = |n: u8| if extra == 1 { format!("\x1b[{}~", n) } else { format!("\x1b[{};{}~", n, extra) }.into_bytes();
        let c = match k {
            4..=29 => {
                let mut c = b'a' + k - 4;
                if l.swapped {
                    c = b"zy".get((c as usize).wrapping_sub(b'y' as usize)).copied().unwrap_or(c);
                }
                if third {
                    let mut m = l.more.chars();
                    loop {
                        match (m.next(), m.next()) {
                            (Some(a), Some(b)) if a == c as char => break (b, false),
                            (Some(_), Some(_)) => {}
                            _ => return Vec::new(),
                        }
                    }
                } else {
                    (if shift != self.caps.get() { c.to_ascii_uppercase() } else { c } as char, false)
                }
            }
            30..=39 | 45..=56 | 100 => {
                let n = match k {
                    30..=39 => k - 30,
                    45..=56 => k - 35,
                    _ => 22,
                } as usize;
                let mut level = if third { 2 } else { shift as usize };
                if !third && self.caps.get() && sign(l, 0, n).is_some_and(|s| s.0.is_alphabetic() && s.0.to_uppercase().next() == sign(l, 1, n).map(|s| s.0)) {
                    level ^= 1;
                }
                match sign(l, level, n) {
                    Some(s) => s,
                    None => return Vec::new(),
                }
            }
            44 => (' ', false),
            40 | 88 => ('\r', false),
            41 => ('\x1b', false),
            42 => ('\x7f', false),
            43 if shift => return b"\x1b[Z".to_vec(),
            43 => ('\t', false),
            57 | 83 => {
                let f = if k == 57 { &self.caps } else { &self.number };
                f.set(!f.get());
                self.lights.set(true);
                return Vec::new();
            }
            58..=61 if extra == 1 => return vec![0x1b, b'O', b'P' + k - 58],
            58..=61 => return format!("\x1b[1;{}{}", extra, (b'P' + k - 58) as char).into_bytes(),
            62..=69 => return numbered([15, 17, 18, 19, 20, 21, 23, 24][k as usize - 62]),
            73 => return numbered(2),
            74 => return special(b'H'),
            75 => return numbered(5),
            76 if control && with & 0x44 != 0 => {
                println!("control, alt and delete: the computer starts anew");
                crate::proc::ask_first(crate::signal::SIGINT);
                return Vec::new();
            }
            76 => return numbered(3),
            77 => return special(b'F'),
            78 => return numbered(6),
            79..=82 => return special(b"CDBA"[k as usize - 79]),
            84..=87 => (['/', '*', '-', '+'][k as usize - 84], false),
            89..=99 if self.number.get() => (b"1234567890."[k as usize - 89] as char, false),
            89..=99 => return self.press([77, 81, 78, 80, 0, 79, 74, 82, 75, 73, 76][k as usize - 89], with),
            _ => return Vec::new(),
        };
        let mut c = match (self.dead.get(), c) {
            (None, (c, true)) => {
                self.dead.set(Some(c));
                return Vec::new();
            }
            (None, (c, _)) => c,
            (Some(a), (c, _)) => {
                self.dead.set(None);
                match crate::screen::with_accent(c, a) {
                    Some(c) => c,
                    None if c == ' ' || c == a => a,
                    None => {
                        out.extend_from_slice(String::from(a).as_bytes());
                        c
                    }
                }
            }
        };
        if control {
            c = match c {
                'a'..='z' => (c as u8 & 31) as char,
                '@'..='_' => (c as u8 & 31) as char,
                ' ' | '2' => '\0',
                '/' | '-' => '\x1f',
                '\x7f' => '\x08',
                c => c,
            };
        }
        out.extend_from_slice(String::from(c).as_bytes());
        out
    }
}
fn choose(name: &str) -> bool {
    let i = LAYOUTS.iter().position(|l| l.name == name);
    if let Some(i) = i {
        LAYOUT.set(i);
    }
    i.is_some()
}
/// The layout that was chosen for this computer.
pub fn start() {
    if crate::option("keys").is_some_and(|o| !choose(o)) {
        println!("there is no keyboard layout of that name");
    }
}
/// /dev/keys: the layout, and all there are after it. Write a name to choose it.
pub struct Choice;
impl Ops for Choice {
    fn read(&self, _: &File, buf: &mut Buf, off: u64) -> Res {
        let mut s = String::from(LAYOUTS[LAYOUT.get()].name);
        LAYOUTS.iter().for_each(|l| s += &format!(" {}", l.name));
        s.push('\n');
        buf.put(s.as_bytes().get(off as usize..).unwrap_or(&[]))
    }
    fn write(&self, _: &File, buf: &mut Buf, _: u64) -> Res {
        crate::proc::right(crate::proc::cap::SYS_ADMIN)?;
        let b = buf.take_all()?;
        if choose(String::from_utf8_lossy(&b).trim()) { Ok(b.len()) } else { Err(EINVAL) }
    }
    fn seekable(&self) -> bool {
        true
    }
    fn any(&self) -> &dyn core::any::Any {
        self
    }
}
