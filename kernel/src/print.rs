//! Kernel messages: on the console, and the last of them in memory.
use crate::sync::{Global, Var};
use core::fmt::{self, Write};

const ROOM: usize = 64 << 10;
static KEPT: Global<[u8; ROOM]> = Global::new([0; ROOM]);
static COUNT: Var<usize> = Var::new(0); // bytes since the start

/// To everybody who sits at this computer.
pub fn put(b: u8) {
    crate::arch::console_put(b);
    crate::screen::put(b);
}
pub fn flush() {
    crate::arch::console_flush();
    crate::screen::flush();
}
struct Out;
impl Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                put(b'\r');
            }
            put(b);
            KEPT.get()[COUNT.get() % ROOM] = b;
            COUNT.set(COUNT.get() + 1);
        }
        Ok(())
    }
}
pub fn print(a: fmt::Arguments) {
    let _ = Out.write_fmt(a);
    flush();
}
/// The end of what was said, up to `most` bytes.
pub fn kept(most: usize) -> alloc::vec::Vec<u8> {
    let end = COUNT.get();
    (end - end.min(ROOM).min(most)..end).map(|i| KEPT.get()[i % ROOM]).collect()
}
#[macro_export]
macro_rules! print { ($($a:tt)*) => { $crate::print::print(format_args!($($a)*)) } }
#[macro_export]
macro_rules! println { () => { $crate::print!("\n") }; ($($a:tt)*) => { $crate::print!("{}\n", format_args!($($a)*)) } }
