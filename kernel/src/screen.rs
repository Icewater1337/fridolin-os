//! The screen: text on the picture that the firmware has set up, as the terminal that
//! programs know as "xterm-256color", without what needs a mouse. Everything is kept
//! as characters; what has changed is drawn a few milliseconds later, a piece at a
//! time, because the picture's memory is slow.
use crate::sync::{Global, Var};
use crate::time::{self, Alarm, What};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

const WIDE: usize = 8;
const HIGH: usize = 16;

#[derive(Clone, Copy, PartialEq)]
struct Cell {
    c: u16, // 0 for the second half of a wide one
    fg: u8,
    bg: u8,
    style: u8,
}
const BOLD: u8 = 1;
const DIM: u8 = 2;
const UNDER: u8 = 4;
const TURNED: u8 = 8;
const HIDDEN: u8 = 16;
const EMPTY: Cell = Cell { c: 32, fg: 7, bg: 0, style: 0 };
/// What is on the glass where nobody knows it.
const UNKNOWN: Cell = Cell { c: 1, fg: 0, bg: 0, style: 255 };

#[derive(Clone, Copy, PartialEq)]
enum Read {
    Text,
    Escape,
    Set,          // ESC ( and the like: the next one names a set of characters
    Control,      // ESC [ numbers letter
    Words,        // ESC ] text, up to BEL or ESC \
    WordsEscape,
}
struct Screen {
    at: usize,
    row: usize, // bytes from one row of dots to the next
    red_first: bool,
    zoom: usize,
    cols: usize,
    rows: usize,
    now: Vec<Cell>,
    aside: Vec<Cell>, // the other of the two pages
    second: bool,     // the page of programs that fill the screen
    shown: Vec<Cell>,
    x: usize,
    y: usize,
    full: bool, // the last column is written; the next character goes to the next line
    top: usize,
    bottom: usize, // not included
    pen: Cell,
    saved: (usize, usize, Cell, bool),
    away: (usize, usize),
    cursor: bool,
    wraps: bool,
    lines: bool, // letters are pieces of frames
    moves: bool, // a program wants the arrow keys in its own way
    read: Read,
    first: u8, // a sign before the numbers
    numbers: Vec<u16>,
    rest: (u32, u8), // of a character in UTF-8: so far, bytes to come
    last: u16,
    answers: Vec<u8>,
    next: usize, // where drawing goes on
    waiting: bool,
    font: BTreeMap<u16, [u8; HIGH]>,
}
static SCREEN: Global<Option<Screen>> = Global::new(None);
/// Drawn at once: there is no clock yet, or nothing comes after this.
pub static AT_ONCE: Var<bool> = Var::new(true);

/// From the loader's words: address, width, height, dots in a row, which color first.
pub fn start() {
    let Some(o) = crate::option("screen") else { return };
    let w: Vec<&str> = o.split(',').collect();
    let num = |i: usize| w.get(i).and_then(|s: &&str| s.parse::<usize>().ok()).unwrap_or(0);
    let Some(at) = w[0].strip_prefix("0x").and_then(|s| usize::from_str_radix(s, 16).ok()) else { return };
    let (wide, high, row) = (num(1), num(2), num(3) * 4);
    if at == 0 || wide < 640 || high < 400 || row < wide * 4 || row > 1 << 16 || high > 1 << 14 {
        return;
    }
    let zoom = (wide / 1280).clamp(1, 4).min((high / 400).max(1));
    let (mut cols, mut rows) = (wide / WIDE / zoom, high / HIGH / zoom);
    if let Some((c, r)) = crate::option("term").and_then(|s| s.split_once('x')) {
        cols = cols.min(c.parse().unwrap_or(cols)).max(2);
        rows = rows.min(r.parse().unwrap_or(rows)).max(2);
    }
    let n = cols * rows;
    *SCREEN.get() = Some(Screen {
        at: crate::arch::map_picture(at, row * high),
        row,
        red_first: w.get(4) == Some(&"rgb"),
        zoom,
        cols,
        rows,
        now: vec![EMPTY; n],
        aside: vec![EMPTY; n],
        second: false,
        shown: vec![UNKNOWN; n],
        x: 0,
        y: 0,
        full: false,
        top: 0,
        bottom: rows,
        pen: EMPTY,
        saved: (0, 0, EMPTY, false),
        away: (0, 0),
        cursor: true,
        wraps: true,
        lines: false,
        moves: false,
        read: Read::Text,
        first: 0,
        numbers: Vec::new(),
        rest: (0, 0),
        last: 32,
        answers: Vec::new(),
        next: 0,
        waiting: false,
        font: font(),
    });
    let s = SCREEN.get().as_mut().unwrap();
    // What the firmware has left at the edges.
    for y in 0..high {
        unsafe { core::ptr::write_bytes((s.at + y * row) as *mut u8, 0, wide * 4) };
    }
}
/// Columns and rows.
pub fn size() -> Option<(u16, u16)> {
    SCREEN.get().as_ref().map(|s| (s.cols as u16, s.rows as u16))
}
pub fn programs_keys() -> bool {
    SCREEN.get().as_ref().is_some_and(|s| s.moves)
}
/// The letter with that accent, if there is one.
pub fn with_accent(letter: char, accent: char) -> Option<char> {
    let mut l = ACCENTED.chars();
    while let (Some(c), Some(base), Some(a)) = (l.next(), l.next(), l.next()) {
        if (base, a) == (if letter == 'i' { 'ı' } else { letter }, accent) {
            return Some(c);
        }
    }
    None
}
pub fn put(b: u8) {
    if let Some(s) = SCREEN.get() {
        s.take(b);
    }
}
/// That was all for now.
pub fn flush() {
    let Some(s) = SCREEN.get() else { return };
    if AT_ONCE.get() {
        while s.draw(usize::MAX) {}
    } else if !s.waiting {
        s.waiting = true;
        time::add(time::now() + 4_000_000, What::Ring(Arc::new(Draw)));
    }
}
struct Draw;
impl Alarm for Draw {
    fn ring(self: Arc<Self>) {
        let Some(s) = SCREEN.get() else { return };
        for b in core::mem::take(&mut s.answers) {
            crate::tty::console_input(b);
        }
        if s.draw(1500) {
            time::add(time::now() + 300_000, What::Ring(self));
        } else {
            s.waiting = false;
        }
    }
}

/// The 256 colors: 16 of our own, a cube of 6 x 6 x 6, and 24 grays.
fn color(n: u8) -> [u8; 3] {
    const OWN: [u32; 16] = [
        0x000000, 0xd0453b, 0x4fa64b, 0xc79a2e, 0x4c7fd6, 0xb060bd, 0x3aa3ad, 0xcfcfca, 0x6e6e6e, 0xff7568, 0x7ed477, 0xf0c95a, 0x86b1ff, 0xdc92e6, 0x6fd6df, 0xffffff,
    ];
    let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
    match n {
        0..=15 => [(OWN[n as usize] >> 16) as u8, (OWN[n as usize] >> 8) as u8, OWN[n as usize] as u8],
        16..=231 => [level((n - 16) / 36), level((n - 16) / 6 % 6), level((n - 16) % 6)],
        _ => [8 + 10 * (n - 232); 3],
    }
}
/// The nearest of them.
fn nearest(r: u16, g: u16, b: u16) -> u8 {
    let step = |v: u16| if v < 48 { 0 } else if v < 115 { 1 } else { ((v.min(255) - 35) / 40) as u8 };
    if r.abs_diff(g) < 8 && g.abs_diff(b) < 8 && (8..=243).contains(&g) {
        return 232 + ((g - 3) / 10).min(23) as u8;
    }
    16 + 36 * step(r) + 6 * step(g) + step(b)
}
/// How many places a character takes.
fn width(c: u32) -> usize {
    match c {
        0x300..=0x36f | 0x200b..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfeff | 0xe0000..=0xe01ff => 0,
        0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6 => 2,
        0x1f300..=0x1f64f | 0x1f680..=0x1f6ff | 0x1f900..=0x1faff | 0x20000..=0x3fffd => 2,
        0x231a | 0x231b | 0x23e9..=0x23ec | 0x23f0 | 0x23f3 | 0x25fd | 0x25fe | 0x2614 | 0x2615 | 0x2705 | 0x274c | 0x274e | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x2b1b | 0x2b1c | 0x2b50 => 2,
        _ => 1,
    }
}

impl Screen {
    fn take(&mut self, b: u8) {
        match self.read {
            Read::Text => match b {
                0x1b => {
                    self.read = Read::Escape;
                    self.rest = (0, 0);
                }
                0..=31 | 127 => self.control(b),
                32..=126 => {
                    self.rest = (0, 0);
                    let c = if self.lines { frame_piece(b) } else { b as u32 };
                    self.write(c);
                }
                _ => self.wide_byte(b),
            },
            Read::Escape => {
                self.read = Read::Text;
                match b {
                    b'[' => {
                        self.read = Read::Control;
                        self.first = 0;
                        self.numbers.clear();
                    }
                    b']' | b'P' | b'X' | b'^' | b'_' => self.read = Read::Words,
                    b'(' => {
                        self.read = Read::Set;
                        self.first = 1;
                    }
                    b')' | b'*' | b'+' | b'#' | b'%' | b' ' => {
                        self.read = Read::Set;
                        self.first = 0;
                    }
                    b'7' => self.saved = (self.x, self.y, self.pen, self.lines),
                    b'8' => self.back(),
                    b'D' => self.down(),
                    b'E' => {
                        self.x = 0;
                        self.down();
                    }
                    b'M' if self.y == self.top => self.roll_down(self.top, 1),
                    b'M' => self.go(self.x, self.y.saturating_sub(1)),
                    b'c' => {
                        self.pen = EMPTY;
                        self.lines = false;
                        (self.top, self.bottom, self.cursor, self.wraps, self.moves) = (0, self.rows, true, true, false);
                        self.now.fill(EMPTY);
                        self.go(0, 0);
                    }
                    _ => {}
                }
            }
            Read::Set => {
                if self.first == 1 {
                    self.lines = b == b'0';
                }
                self.read = Read::Text;
            }
            Read::Words => match b {
                7 => self.read = Read::Text,
                0x1b => self.read = Read::WordsEscape,
                _ => {}
            },
            Read::WordsEscape => self.read = if b == b'\\' { Read::Text } else { Read::Words },
            Read::Control => match b {
                b'0'..=b'9' => {
                    if self.numbers.is_empty() {
                        self.numbers.push(0);
                    }
                    let n = self.numbers.last_mut().unwrap();
                    *n = n.saturating_mul(10).saturating_add((b - b'0') as u16);
                }
                b';' | b':' if self.numbers.len() < 32 => {
                    if self.numbers.is_empty() {
                        self.numbers.push(0);
                    }
                    self.numbers.push(0);
                }
                b'<'..=b'?' | b' '..=b'/' => self.first = b,
                0x40..=0x7e => {
                    self.read = Read::Text;
                    self.order(b);
                }
                0x1b => self.read = Read::Escape,
                0..=31 => self.control(b),
                _ => {}
            },
        }
    }
    fn control(&mut self, b: u8) {
        match b {
            8 => self.go(self.x.saturating_sub(1), self.y),
            9 => self.go((self.x / 8 + 1) * 8, self.y),
            10..=12 => self.down(),
            13 => self.go(0, self.y),
            _ => {}
        }
    }
    fn wide_byte(&mut self, b: u8) {
        match b {
            0x80..=0xbf if self.rest.1 > 0 => {
                self.rest = (self.rest.0 << 6 | (b & 63) as u32, self.rest.1 - 1);
                if self.rest.1 == 0 {
                    self.write(self.rest.0);
                }
            }
            0xc2..=0xdf => self.rest = ((b & 31) as u32, 1),
            0xe0..=0xef => self.rest = ((b & 15) as u32, 2),
            0xf0..=0xf4 => self.rest = ((b & 7) as u32, 3),
            _ => self.write(0xfffd),
        }
    }
    fn write(&mut self, c: u32) {
        let n = width(c);
        if n == 0 {
            return;
        }
        if self.full && self.wraps || self.x + n > self.cols {
            self.x = 0;
            self.down();
        }
        self.full = false;
        let at = self.y * self.cols + self.x;
        let c = u16::try_from(c).unwrap_or(0xfffd);
        self.last = c;
        self.now[at] = Cell { c, ..self.pen };
        if n == 2 {
            self.now[at + 1] = Cell { c: 0, ..self.pen };
        }
        self.x += n;
        if self.x >= self.cols {
            self.x = self.cols - 1;
            self.full = true;
        }
    }
    fn go(&mut self, x: usize, y: usize) {
        self.x = x.min(self.cols - 1);
        self.y = y.min(self.rows - 1);
        self.full = false;
    }
    fn back(&mut self) {
        let (x, y, pen, lines) = self.saved;
        (self.pen, self.lines) = (pen, lines);
        self.go(x, y);
    }
    fn down(&mut self) {
        self.full = false;
        if self.y + 1 == self.bottom {
            self.roll_up(self.top, 1);
        } else {
            self.y = (self.y + 1).min(self.rows - 1);
        }
    }
    fn blank(&self) -> Cell {
        Cell { bg: self.pen.bg, ..EMPTY }
    }
    /// The lines from `from` on, as far as they move, go up by n.
    fn roll_up(&mut self, from: usize, n: usize) {
        let n = n.min(self.bottom - from);
        let (a, b, c) = (from * self.cols, self.bottom * self.cols, self.blank());
        self.now.copy_within(a + n * self.cols..b, a);
        self.now[b - n * self.cols..b].fill(c);
    }
    fn roll_down(&mut self, from: usize, n: usize) {
        let n = n.min(self.bottom - from);
        let (a, b, c) = (from * self.cols, self.bottom * self.cols, self.blank());
        self.now.copy_within(a..b - n * self.cols, a + n * self.cols);
        self.now[a..a + n * self.cols].fill(c);
    }
    fn wipe(&mut self, from: usize, to: usize) {
        let c = self.blank();
        self.now[from..to].fill(c);
    }
    fn page(&mut self, second: bool, clear: bool) {
        if second != self.second {
            self.second = second;
            core::mem::swap(&mut self.now, &mut self.aside);
            let away = core::mem::replace(&mut self.away, (self.x, self.y));
            (self.x, self.y) = away;
        }
        if second && clear {
            self.wipe(0, self.cols * self.rows);
        }
    }
    /// An order: ESC [ numbers and a letter.
    fn order(&mut self, b: u8) {
        let l = core::mem::take(&mut self.numbers);
        let num = |i: usize| l.get(i).copied().unwrap_or(0) as usize;
        let n = num(0).max(1);
        let (x, y, cols, line) = (self.x, self.y, self.cols, self.y * self.cols);
        match (self.first, b) {
            (0, b'A') => self.go(x, y.saturating_sub(n).max(if y >= self.top { self.top } else { 0 })),
            (0, b'B' | b'e') => self.go(x, (y + n).min(if y < self.bottom { self.bottom - 1 } else { self.rows - 1 })),
            (0, b'C' | b'a') => self.go(x + n, y),
            (0, b'D') => self.go(x.saturating_sub(n), y),
            (0, b'E') => self.go(0, y + n),
            (0, b'F') => self.go(0, y.saturating_sub(n)),
            (0, b'G' | b'`') => self.go(n - 1, y),
            (0, b'd') => self.go(x, n - 1),
            (0, b'H' | b'f') => self.go(num(1).max(1) - 1, n - 1),
            (0 | b'?', b'J') => match num(0) {
                0 => self.wipe(line + x, cols * self.rows),
                1 => self.wipe(0, line + x + 1),
                2 => self.wipe(0, cols * self.rows),
                _ => {}
            },
            (0 | b'?', b'K') => match num(0) {
                0 => self.wipe(line + x, line + cols),
                1 => self.wipe(line, line + x + 1),
                _ => self.wipe(line, line + cols),
            },
            (0, b'X') => self.wipe(line + x, line + (x + n).min(cols)),
            (0, b'P') => {
                let n = n.min(cols - x);
                self.now.copy_within(line + x + n..line + cols, line + x);
                self.wipe(line + cols - n, line + cols);
            }
            (0, b'@') => {
                let n = n.min(cols - x);
                self.now.copy_within(line + x..line + cols - n, line + x + n);
                self.wipe(line + x, line + x + n);
            }
            (0, b'L') if (self.top..self.bottom).contains(&y) => self.roll_down(y, n),
            (0, b'M') if (self.top..self.bottom).contains(&y) => self.roll_up(y, n),
            (0, b'S') => self.roll_up(self.top, n),
            (0, b'T') => self.roll_down(self.top, n),
            (0, b'b') => (0..n.min(cols * self.rows)).for_each(|_| self.write(self.last as u32)),
            (0, b'r') => {
                let (a, b) = (n - 1, if num(1) == 0 { self.rows } else { num(1).min(self.rows) });
                if a + 1 < b {
                    (self.top, self.bottom) = (a, b);
                    self.go(0, 0);
                }
            }
            (0, b's') => self.saved = (x, y, self.pen, self.lines),
            (0, b'u') => self.back(),
            (0, b'm') => self.paint(&l),
            // Questions. Whoever sits at a serial line has a terminal that answers.
            (0, b'n') if crate::tty::at_screen() => match num(0) {
                5 => self.answers.extend_from_slice(b"\x1b[0n"),
                6 => self.answers.extend_from_slice(format!("\x1b[{};{}R", y + 1, x + 1).as_bytes()),
                _ => {}
            },
            (0, b'c') if crate::tty::at_screen() => self.answers.extend_from_slice(b"\x1b[?6c"),
            (b'?', b'h' | b'l') => {
                let on = b == b'h';
                for m in &l {
                    match m {
                        1 => self.moves = on,
                        7 => self.wraps = on,
                        25 => self.cursor = on,
                        47 | 1047 => self.page(on, true),
                        1048 if on => self.saved = (self.x, self.y, self.pen, self.lines),
                        1048 => self.back(),
                        1049 if on => {
                            self.saved = (self.x, self.y, self.pen, self.lines);
                            self.page(true, true);
                        }
                        1049 => {
                            self.page(false, false);
                            self.back();
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    /// Colors and styles.
    fn paint(&mut self, l: &[u16]) {
        let p = &mut self.pen;
        let mut i = 0;
        while i < l.len().max(1) {
            let n = l.get(i).copied().unwrap_or(0);
            match n {
                0 => *p = EMPTY,
                1 => p.style |= BOLD,
                2 => p.style |= DIM,
                4 => p.style |= UNDER,
                7 => p.style |= TURNED,
                8 => p.style |= HIDDEN,
                22 => p.style &= !(BOLD | DIM),
                24 => p.style &= !UNDER,
                27 => p.style &= !TURNED,
                28 => p.style &= !HIDDEN,
                30..=37 => p.fg = n as u8 - 30,
                39 => p.fg = EMPTY.fg,
                40..=47 => p.bg = n as u8 - 40,
                49 => p.bg = EMPTY.bg,
                90..=97 => p.fg = n as u8 - 82,
                100..=107 => p.bg = n as u8 - 92,
                38 | 48 => {
                    let c = match l.get(i + 1) {
                        Some(5) if i + 2 < l.len() => {
                            i += 2;
                            l[i] as u8
                        }
                        Some(2) if i + 4 < l.len() => {
                            i += 4;
                            nearest(l[i - 2], l[i - 1], l[i])
                        }
                        _ => return,
                    };
                    *(if n == 38 { &mut p.fg } else { &mut p.bg }) = c;
                }
                _ => {}
            }
            i += 1;
        }
    }
    /// Draws up to so many characters. Is there more?
    fn draw(&mut self, most: usize) -> bool {
        let n = self.now.len();
        let mut left = most;
        let cursor = if self.cursor { self.y * self.cols + self.x } else { usize::MAX };
        for i in 0..n {
            let at = (self.next + i) % n;
            let mut c = self.now[at];
            if at == cursor {
                c.style ^= TURNED;
            }
            if c != self.shown[at] {
                if left == 0 {
                    self.next = at;
                    return true;
                }
                left -= 1;
                self.shown[at] = c;
                self.draw_one(at % self.cols, at / self.cols, c);
            }
        }
        self.next = 0;
        false
    }
    fn draw_one(&self, x: usize, y: usize, c: Cell) {
        let mut dots = if c.style & HIDDEN != 0 { [0; HIGH] } else { self.glyph(c.c) };
        if c.style & BOLD != 0 && !(0x2500..0x2900).contains(&c.c) {
            dots.iter_mut().for_each(|d| *d |= *d >> 1);
        }
        if c.style & UNDER != 0 {
            dots[HIGH - 2] = 255;
        }
        let bright = c.style & BOLD != 0 && c.fg < 8;
        let (mut fg, mut bg) = (color(if bright { c.fg + 8 } else { c.fg }), color(c.bg));
        if c.style & DIM != 0 {
            fg = core::array::from_fn(|i| ((fg[i] as u16 * 3 + bg[i] as u16 * 2) / 5) as u8);
        }
        if c.style & TURNED != 0 {
            core::mem::swap(&mut fg, &mut bg);
        }
        let dot = |c: [u8; 3]| if self.red_first { u32::from_le_bytes([c[0], c[1], c[2], 0]) } else { u32::from_le_bytes([c[2], c[1], c[0], 0]) };
        let (fg, bg, z) = (dot(fg), dot(bg), self.zoom);
        let mut line = [0u32; WIDE * 4];
        for (i, d) in dots.iter().enumerate() {
            for (j, p) in line[..WIDE * z].iter_mut().enumerate() {
                *p = if d & 0x80 >> (j / z) != 0 { fg } else { bg };
            }
            for k in 0..z {
                let to = self.at + ((y * HIGH + i) * z + k) * self.row + x * WIDE * z * 4;
                unsafe { core::ptr::copy_nonoverlapping(line.as_ptr(), to as *mut u32, WIDE * z) };
            }
        }
    }
    fn glyph(&self, c: u16) -> [u8; HIGH] {
        match c {
            0 | 32 | 0xa0 => [0; HIGH],
            0x2500..=0x257f => frame(c),
            0x2580..=0x259f => block(c),
            0x2800..=0x28ff => {
                // Eight dots, one for each bit.
                let mut b = [0; HIGH];
                for (i, (x, y)) in [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)].into_iter().enumerate() {
                    if c >> i & 1 != 0 {
                        b[1 + 4 * y] |= 0x60 >> (4 * x);
                        b[2 + 4 * y] |= 0x60 >> (4 * x);
                    }
                }
                b
            }
            _ => self.font.get(&c).copied().unwrap_or([0, 0, 0x7e, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7e, 0, 0, 0, 0]),
        }
    }
}

/// Letters that stand for pieces of frames after ESC ( 0.
fn frame_piece(b: u8) -> u32 {
    const FROM: &[u8] = b"`afgijklmnopqrstuvwxyz{|}~";
    const TO: &str = "◆▒°±␉┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·";
    FROM.iter().position(|x| *x == b).and_then(|i| TO.chars().nth(i)).map_or(b as u32, |c| c as u32)
}
/// Pieces of frames: each has up to four arms, to the left, right, up and down, two
/// bits each: none, thin, thick, double.
fn frame(c: u16) -> [u8; HIGH] {
    const ARMS: [u8; 128] = [
        5, 10, 80, 160, 5, 10, 80, 160, 5, 10, 80, 160, 68, 72, 132, 136, 65, 66, 129, 130, 20, 24, 36, 40, 17, 18, 33, 34, 84, 88, 100, 148,
        164, 104, 152, 168, 81, 82, 97, 145, 161, 98, 146, 162, 69, 70, 73, 74, 133, 134, 137, 138, 21, 22, 25, 26, 37, 38, 41, 42, 85, 86, 89, 90,
        101, 149, 165, 102, 105, 150, 153, 106, 154, 166, 169, 170, 5, 10, 80, 160, 15, 240, 76, 196, 204, 67, 193, 195, 28, 52, 60, 19, 49, 51, 92, 244,
        252, 83, 241, 243, 79, 197, 207, 31, 53, 63, 95, 245, 255, 68, 65, 17, 20, 0, 0, 0, 1, 16, 4, 64, 2, 32, 8, 128, 9, 144, 6, 96,
    ];
    let mut b = [0u8; HIGH];
    if (0x2571..=0x2573).contains(&c) {
        for (y, r) in b.iter_mut().enumerate() {
            *r = if c != 0x2572 { 1 << (y / 2) } else { 0 } | if c != 0x2571 { 0x80 >> (y / 2) } else { 0 };
        }
        return b;
    }
    let a = ARMS[(c - 0x2500) as usize];
    let arm = |i: u8| (a >> (2 * i) & 3) as usize;
    // Rows or columns of dots of a stroke, around its middle, and how far it reaches.
    const STROKE: [&[i32]; 4] = [&[], &[0], &[-1, 0, 1], &[-2, 2]];
    let reach = |a: usize, b: usize| a.max(b).saturating_sub(1) as i32;
    let (mx, my) = (3, 7);
    let mut dot = |x: i32, y: i32| b[y as usize] |= 0x80 >> x;
    let (across, along) = (reach(arm(2), arm(3)), reach(arm(0), arm(1)));
    for o in STROKE[arm(0)] {
        (0..=mx + across).for_each(|x| dot(x, my + o));
    }
    for o in STROKE[arm(1)] {
        (mx - across..8).for_each(|x| dot(x, my + o));
    }
    for o in STROKE[arm(2)] {
        (0..=my + along).for_each(|y| dot(mx + o, y));
    }
    for o in STROKE[arm(3)] {
        (my - along..16).for_each(|y| dot(mx + o, y));
    }
    if (0x256d..=0x2570).contains(&c) {
        b[my as usize] &= !(0x80 >> mx); // a round corner
    }
    b
}
fn block(c: u16) -> [u8; HIGH] {
    let mut b = [0u8; HIGH];
    for (y, r) in b.iter_mut().enumerate() {
        // Quarters: upper left, upper right, lower left, lower right.
        let quarter = |q: u8| if q >> (y / 8 * 2) & 1 != 0 { 0xf0 } else { 0 } | if q >> (y / 8 * 2 + 1) & 1 != 0 { 15 } else { 0 };
        *r = match c {
            0x2580 => quarter(3),
            0x2581..=0x2588 if y >= 16 - 2 * (c as usize - 0x2580) => 255,
            0x2589..=0x258f => (0xff00u32 >> (0x2590 - c)) as u8,
            0x2590 => 15,
            0x2591 => [0x88, 0, 0x22, 0][y % 4],
            0x2592 => [0xaa, 0x55][y % 2],
            0x2593 => [0x77, 255, 0xdd, 255][y % 4],
            0x2594 if y < 2 => 255,
            0x2595 => 1,
            0x2596..=0x259f => quarter([4, 8, 1, 13, 9, 7, 11, 2, 6, 14][c as usize - 0x2596]),
            _ => 0,
        };
    }
    b
}

/// Letters with accents: the whole, the letter, the accent.
const ACCENTED: &str = "àa`áa´âa^ãa~äa¨åa°èe`ée´êe^ëe¨ìı`íı´îı^ïı¨ñn~òo`óo´ôo^õo~öo¨ùu`úu´ûu^üu¨ýy´ÿy¨čcˇďdˇěeˇňnˇřrˇšsˇžzˇćc´śs´źz´żz˙\
    ÀA`ÁA´ÂA^ÃA~ÄA¨ÅA°ÈE`ÉE´ÊE^ËE¨ÌI`ÍI´ÎI^ÏI¨ÑN~ÒO`ÓO´ÔO^ÕO~ÖO¨ÙU`ÚU´ÛU^ÜU¨ÝY´ČCˇŠSˇŽZˇŘRˇĚEˇÇC¸";

/// The font, drawn for this system: rows of up to 14 characters of 6 x 13 dots, with a
/// line above that names them. Letters with accents are put together.
fn font() -> BTreeMap<u16, [u8; HIGH]> {
    let mut f = BTreeMap::new();
    let mut lines = include_str!("font.txt").lines();
    while let Some(names) = lines.next() {
        let rows: Vec<&[u8]> = lines.by_ref().take(13).map(|l| l.as_bytes()).collect();
        for (i, c) in names.chars().step_by(7).enumerate() {
            let mut b = [0; HIGH];
            for (y, r) in rows.iter().enumerate() {
                for x in 0..6 {
                    if r.get(7 * i + x) == Some(&b'#') {
                        b[2 + y] |= 0x40 >> x;
                    }
                }
            }
            f.insert(c as u16, b);
        }
    }
    const ACCENTS: [(char, u8, u8); 9] = [('`', 0x20, 0x10), ('´', 0x08, 0x10), ('^', 0x10, 0x28), ('¨', 0x24, 0), ('~', 0x32, 0x4c), ('°', 0x18, 0x18), ('ˇ', 0x28, 0x10), ('˙', 0x10, 0), ('¸', 0x10, 0x30)];
    let mut l = ACCENTED.chars();
    while let (Some(c), Some(base), Some(a)) = (l.next(), l.next(), l.next()) {
        let (_, r0, r1) = ACCENTS.into_iter().find(|x| x.0 == a).unwrap();
        let mut b = f[&(base as u16)];
        if a == '¸' {
            (b[12], b[13]) = (r0, r1);
        } else if base.is_uppercase() {
            // One row lower, and one of its rows less.
            b.copy_within(2..5, 3);
            (b[0], b[1], b[2]) = (r0, r1, 0);
        } else {
            (b[2], b[3]) = (b[2] | r0, b[3] | r1);
        }
        f.insert(c as u16, b);
    }
    f
}
