#![no_std]
#![no_main]
#![allow(clippy::missing_safety_doc, clippy::new_without_default, clippy::too_many_arguments)]
#[macro_use]
extern crate alloc;

#[macro_use]
mod print;
mod arch;
mod cell;
mod dev;
mod errno;
mod exec;
mod fs;
mod futex;
mod mm;
mod net;
mod proc;
mod random;
mod sched;
mod screen;
mod signal;
mod smp;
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
    screen::start();
    println!("fridolin-os kernel {} ({})", env!("CARGO_PKG_VERSION"), arch::NAME);
    println!("memory: {} MB free, program image: {} MB", mm::frame::free_pages() / 256, boot.image.len() >> 20);
    time::init();
    dev::start();
    random::init();
    if let Some(t) = option("trace") {
        syscall::TRACE.set(t.parse().unwrap_or(1));
    }
    fs::init(boot.image);
    arch::be_thrifty();
    arch::watch_button();
    if let Some(n) = option("dump").and_then(|n| n.parse::<u64>().ok()) {
        time::add(n * 1_000_000_000, time::What::Ring(alloc::sync::Arc::new(Dump(n))));
    }
    if let Some(n) = option("panic").and_then(|n| n.parse::<u64>().ok()) {
        time::add(n * 1_000_000_000, time::What::Ring(alloc::sync::Arc::new(Break)));
    }
    time::SLOW.set(option("slow").and_then(|n| n.parse().ok()).unwrap_or(0));
    smp::STAY.set(option("stay").and_then(|n| n.parse().ok()).unwrap_or(0));
    screen::AT_ONCE.set(false);
    let n = option("cpus").and_then(|n| n.parse().ok()).unwrap_or(usize::MAX);
    sched::run(arch::cpu_count().min(n).clamp(1, smp::MAX));
}

/// `dump=N`: every N seconds, print what each thread is doing.
struct Dump(u64);
impl time::Alarm for Dump {
    fn ring(self: alloc::sync::Arc<Self>) {
        println!("--- threads at {} s", time::now() / 1_000_000_000);
        for c in smp::all() {
            let ms = |n: u64| n / 1_000_000;
            println!("processor {}: thread {}, idle {} ms, waited {} ms for the lock", c.id.get(), c.current.get().as_ref().map_or(0, |t| t.tid.get()), ms(sched::idle_ns(c)), ms(c.queued_ns.get()));
        }
        arch::bucket::tell();
        print!("{}", cell::list());
        for p in proc::every() {
            let threads = p.threads.lock().clone();
            for t in threads {
                let a = t.last_args.get();
                println!(
                    "{:5} {:5} {:15} {:?} {:?}({:#x}, {:#x}, {:#x}, {:#x})",
                    p.pid,
                    t.tid.get(),
                    alloc::string::String::from_utf8_lossy(&t.name.get()),
                    t.state.get(),
                    arch::call_number(t.last_call.get()),
                    a[0], a[1], a[2], a[3]
                );
                // One that ends and still sleeps waits for something of the kernel's own.
                if t.dying.get() && t.cpu.get().is_none() {
                    arch::backtrace_of(&t);
                }
            }
            if p.threads.lock().is_empty() && p.status.get().is_none() {
                println!("{:5} without a thread", p.pid);
            }
        }
        time::add(time::now() + self.0 * 1_000_000_000, time::What::Ring(self));
    }
}

/// `panic=N`: breaks after N seconds, to see what that does to others.
struct Break;
impl time::Alarm for Break {
    fn ring(self: alloc::sync::Arc<Self>) {
        panic!("asked for");
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    static TIMES: sync::Var<u32> = sync::Var::new(0);
    arch::irq_off();
    match TIMES.replace(TIMES.get() + 1) {
        0 => {}
        n => {
            // Telling about the first one failed.
            if n == 1 {
                println!("\nand while telling about that: {}", info);
            }
            the_end(103)
        }
    }
    arch::stop_others();
    screen::AT_ONCE.set(true);
    println!("\nKERNEL PANIC on processor {}: {}", smp::me().id.get(), info);
    if let Some(t) = sched::try_current() {
        println!("in thread {} ({}), system call {}", t.tid.get(), alloc::string::String::from_utf8_lossy(&t.name.get()), t.last_call.get());
    }
    arch::backtrace();
    if option("slot").is_some() {
        println!("{}", if dev::disk::keep_words() { "this is kept on the disk" } else { "this could not be kept" });
    }
    the_end(101)
}
/// A real computer starts again. The loader notes how often that did not help. A
/// virtual machine that was started without a loader just ends.
fn the_end(code: u8) -> ! {
    if option("slot").is_none() && option("stick").is_none() {
        arch::power_off(code)
    }
    let wait = option("again").and_then(|v| v.parse().ok()).unwrap_or(10);
    println!("it starts again in {} seconds", wait);
    let end = time::now() + wait * 1_000_000_000;
    while time::now() < end {
        core::hint::spin_loop();
    }
    arch::restart()
}
