//! Kernel messages on the serial port.
use core::fmt::{self, Write};
struct Out;
impl Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                crate::arch::console_put(b'\r');
            }
            crate::arch::console_put(b);
        }
        Ok(())
    }
}
pub fn print(a: fmt::Arguments) {
    let _ = Out.write_fmt(a);
    crate::arch::console_flush();
}
#[macro_export]
macro_rules! print { ($($a:tt)*) => { $crate::print::print(format_args!($($a)*)) } }
#[macro_export]
macro_rules! println { () => { $crate::print!("\n") }; ($($a:tt)*) => { $crate::print!("{}\n", format_args!($($a)*)) } }
