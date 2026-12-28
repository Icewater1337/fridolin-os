#![no_std]
#![no_main]
#![allow(clippy::missing_safety_doc, clippy::new_without_default, clippy::too_many_arguments)]
#[macro_use]
extern crate alloc;

#[macro_use]
mod print;
mod arch;
mod dev;
mod errno;
mod exec;
mod fs;
mod futex;
mod mm;
mod net;
mod proc;
mod sched;
mod signal;
mod sync;
mod syscall;
mod time;
mod tty;
mod wait;

/// What the machine tells us at start.
pub struct Boot {
    pub cmdline: alloc::string::String,
    pub image: &'static [u8],
}

/// Value of `key=` on the kernel's command line.
pub fn option(key: &str) -> Option<&'static str> {
    CMDLINE.get().split_ascii_whitespace().find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
}
pub static CMDLINE: sync::Global<alloc::string::String> = sync::Global::new(alloc::string::String::new());

/// Called by the processor's start code once memory works.
pub fn start(boot: Boot) -> ! {
    *CMDLINE.get() = boot.cmdline;
    println!("fridolin-os kernel {} ({})", env!("CARGO_PKG_VERSION"), arch::NAME);
    println!("memory: {} MB free, program image: {} MB", mm::frame::free_pages() / 256, boot.image.len() >> 20);
    time::init();
    if let Some(t) = option("trace") {
        syscall::TRACE.set(t.parse().unwrap_or(1));
    }
    fs::init(boot.image);
    sched::run_init();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    arch::irq_off();
    print::force();
    println!("\nKERNEL PANIC: {}", info);
    if let Some(t) = sched::try_current() {
        println!("in thread {} ({}), system call {}", t.tid.get(), alloc::string::String::from_utf8_lossy(&t.name.get()), t.last_call.get());
    }
    arch::backtrace();
    arch::power_off(101)
}
