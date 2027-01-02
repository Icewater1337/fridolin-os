//! The calls programs make. Names and meaning are Linux's, as its manual
//! pages describe them; the numbers come from the processor's own table.
mod files;
mod io;
mod memory;
mod process;
pub mod shm;
mod signals;
mod sockets;

use crate::arch::{self, TrapFrame};
use crate::errno::*;
use crate::fs::file::*;
use crate::fs::File;
use crate::mm::user;
use crate::proc::cap;
use crate::sched;
use crate::sync::{Mutex, Var};
use crate::time;
use alloc::string::String;
use alloc::sync::Arc;

/// The version programs see. High enough for current programs.
pub const RELEASE: &str = "6.12.0-fridolin";
static HOSTNAME: Mutex<String> = Mutex::new(String::new());
/// The name of this machine, or the one that a cell was given.
pub fn hostname() -> String {
    if let Some(h) = crate::cell::mine().and_then(|c| c.host.clone()) {
        return h;
    }
    let h = HOSTNAME.lock().clone();
    if h.is_empty() { String::from("fridolin") } else { h }
}
/// 1: print failed calls, 2: print all calls.
pub static TRACE: Var<u32> = Var::new(0);

macro_rules! calls { ($($n:ident)*) => { #[allow(non_camel_case_types, dead_code)] #[derive(Clone, Copy, Debug, PartialEq)] pub enum Nr { $($n),* } } }
calls! {
    read write open close stat fstat lstat poll lseek mmap mprotect munmap brk rt_sigaction rt_sigprocmask rt_sigreturn
    ioctl pread64 pwrite64 readv writev access pipe select sched_yield mremap msync mincore madvise dup dup2 pause nanosleep
    getitimer alarm setitimer getpid sendfile socket connect accept sendto recvfrom sendmsg recvmsg shutdown bind listen
    getsockname getpeername socketpair setsockopt getsockopt clone fork vfork execve exit wait4 kill uname fcntl flock fsync
    fdatasync truncate ftruncate getdents getcwd chdir fchdir rename mkdir rmdir creat link unlink symlink readlink chmod
    fchmod chown fchown lchown umask gettimeofday getrlimit getrusage sysinfo times getuid getgid setuid setgid geteuid
    getegid setpgid getppid getpgrp setsid setreuid setregid getgroups setgroups setresuid getresuid setresgid getresgid
    getpgid setfsuid setfsgid getsid capget capset rt_sigpending rt_sigtimedwait rt_sigqueueinfo rt_sigsuspend sigaltstack
    utime mknod personality statfs fstatfs getpriority setpriority sched_setparam sched_getparam sched_setscheduler
    sched_getscheduler sched_get_priority_max sched_get_priority_min sched_rr_get_interval mlock munlock mlockall munlockall
    prctl arch_prctl setrlimit chroot sync reboot sethostname gettid readahead setxattr lsetxattr fsetxattr getxattr lgetxattr
    fgetxattr listxattr llistxattr flistxattr removexattr lremovexattr fremovexattr tkill time futex sched_setaffinity
    sched_getaffinity epoll_create getdents64 set_tid_address restart_syscall fadvise64 timer_create timer_settime
    timer_gettime timer_getoverrun timer_delete clock_settime clock_gettime clock_getres clock_nanosleep exit_group
    epoll_wait epoll_ctl tgkill utimes waitid ioprio_set ioprio_get inotify_init inotify_add_watch inotify_rm_watch openat
    mkdirat mknodat fchownat futimesat newfstatat unlinkat renameat linkat symlinkat readlinkat fchmodat faccessat pselect6
    ppoll unshare set_robust_list get_robust_list splice utimensat epoll_pwait signalfd timerfd_create eventfd fallocate
    timerfd_settime timerfd_gettime accept4 signalfd4 eventfd2 epoll_create1 dup3 pipe2 inotify_init1 preadv pwritev
    rt_tgsigqueueinfo recvmmsg prlimit64 syncfs sendmmsg getcpu renameat2 seccomp getrandom memfd_create execveat shmget shmat shmdt shmctl membarrier
    mlock2 copy_file_range preadv2 pwritev2 statx rseq pidfd_send_signal io_uring_setup pidfd_open clone3 close_range openat2
    faccessat2 epoll_pwait2 fchmodat2
    cell
}

pub const AT_FDCWD: i32 = -100;

pub use process::strings;
pub fn file(fd: usize) -> Res<Arc<File>> {
    sched::current().files().lock().get(fd as i32).cloned()
}
fn new_fd(f: Arc<File>, flags: u32) -> Res {
    let r = sched::current().files().lock().add(f, 0, flags & O_CLOEXEC != 0);
    r.map(|n| n as usize)
}

pub fn handle(f: &mut TrapFrame) {
    let t = sched::current();
    if !t.restarted.replace(false) {
        t.deadline.set(None);
    }
    let raw = f.call();
    t.last_call.set(raw);
    let a = f.args();
    t.last_args.set(a);
    if crate::mm::frame::too_much() {
        crate::cell::relief();
        if t.dying.get() {
            return;
        }
    }
    let nr = match raw {
        crate::cell::CALL => Some(Nr::cell),
        0..1024 => arch::call_number(arch::below(raw, 1024)),
        _ => None,
    };
    let trace = TRACE.get();
    if trace > 1 {
        println!("[{}] {:?}({:#x}, {:#x}, {:#x}, {:#x}, {:#x}, {:#x})", t.tid.get(), nr, a[0], a[1], a[2], a[3], a[4], a[5]);
    }
    let r = match nr {
        Some(Nr::rt_sigreturn) => {
            crate::signal::finish(f);
            return;
        }
        Some(Nr::execve) => process::execve(f, AT_FDCWD, a[0], a[1], a[2], 0).map(|_| None),
        Some(Nr::execveat) => process::execve(f, a[0] as i32, a[1], a[2], a[3], a[4] as u32).map(|_| None),
        Some(Nr::cell) => crate::cell::enter(f, a).map(|_| None),
        Some(n) => call(f, n, a).map(Some),
        None => {
            if trace > 0 {
                println!("[{} {}] unknown system call {}", t.tid.get(), String::from_utf8_lossy(&t.name.get()), raw);
            }
            Err(ENOSYS)
        }
    };
    let r = match r {
        Err(EABSENT) => {
            println!("{:?}: a copy with a lock held was not repeated", nr);
            Err(EFAULT)
        }
        r => r,
    };
    if trace > 0 {
        match r {
            Err(e) if trace > 1 || !matches!(e, ENOENT | EAGAIN | ERESTART | ERESTARTSURE | ETIMEDOUT) => {
                println!("[{} {}] {:?}({:#x}, {:#x}, {:#x}) = error {}", t.tid.get(), String::from_utf8_lossy(&t.name.get()), nr, a[0], a[1], a[2], e.0)
            }
            Ok(Some(v)) if trace > 1 => println!("[{}] {:?} = {:#x}", t.tid.get(), nr, v),
            _ => {}
        }
    }
    match r {
        Ok(Some(v)) => f.set_ret(v),
        Ok(None) => {} // a new program runs
        Err(e @ (ERESTART | ERESTARTSURE | ERESTARTNOHAND)) => {
            t.restart.set(Some(e));
            t.attention.set(true);
        }
        Err(e) => {
            // The mask of sigsuspend-like calls holds until a handler has run.
            if e != EINTR {
                crate::signal::restore_mask(t);
            }
            f.set_ret((-(e.0 as isize)) as usize);
        }
    }
}

fn call(f: &mut TrapFrame, n: Nr, a: [usize; 6]) -> Res {
    use crate::time; // not the call of that name
    use Nr::*;
    let t = sched::current();
    match n {
        // ---- files ----
        read => file(a[0])?.read(&mut user::Buf::user(a[1], a[2])?, None),
        write => file(a[0])?.write(&mut user::Buf::user(a[1], a[2])?, None),
        pread64 => file(a[0])?.read(&mut user::Buf::user(a[1], a[2])?, Some(io::offset(a[3])?)),
        pwrite64 => file(a[0])?.write(&mut user::Buf::user(a[1], a[2])?, Some(io::offset(a[3])?)),
        readv => file(a[0])?.read(&mut user::Buf::iov(a[1], a[2])?, None),
        writev => file(a[0])?.write(&mut user::Buf::iov(a[1], a[2])?, None),
        preadv => file(a[0])?.read(&mut user::Buf::iov(a[1], a[2])?, Some(io::offset(a[3])?)),
        pwritev => file(a[0])?.write(&mut user::Buf::iov(a[1], a[2])?, Some(io::offset(a[3])?)),
        preadv2 => io::preadv2(a, false),
        pwritev2 => io::preadv2(a, true),
        open => files::open(AT_FDCWD, a[0], a[1] as u32, a[2] as u32),
        creat => files::open(AT_FDCWD, a[0], O_CREAT | O_WRONLY | O_TRUNC, a[1] as u32),
        openat => files::open(a[0] as i32, a[1], a[2] as u32, a[3] as u32),
        openat2 => files::openat2(a[0] as i32, a[1], a[2], a[3]),
        close => files::close(a[0] as i32),
        close_range => files::close_range(a[0], a[1], a[2] as u32),
        lseek => files::lseek(&*file(a[0])?, a[1] as i64, a[2] as u32),
        dup => files::dup(a[0], None, 0),
        dup2 => files::dup(a[0], Some(a[1] as i32), 1 << 31),
        dup3 => files::dup(a[0], Some(a[1] as i32), a[2] as u32),
        fcntl => files::fcntl(a[0], a[1] as i32, a[2]),
        flock => files::flock(a[0], a[1] as i32),
        ioctl => files::ioctl(a[0], a[1] as u32, a[2]),
        pipe => files::pipe(a[0], 0),
        pipe2 => files::pipe(a[0], a[1] as u32),
        stat => files::stat(AT_FDCWD, a[0], a[1], 0),
        lstat => files::stat(AT_FDCWD, a[0], a[1], 0x100),
        fstat => files::fstat(a[0], a[1]),
        newfstatat => files::stat(a[0] as i32, a[1], a[2], a[3] as u32),
        statx => files::statx(a[0] as i32, a[1], a[2] as u32, a[3] as u32, a[4]),
        statfs => files::statfs(Some(a[0]), 0, a[1]),
        fstatfs => files::statfs(None, a[0], a[1]),
        access => files::access(AT_FDCWD, a[0], a[1] as u32, 0),
        faccessat => files::access(a[0] as i32, a[1], a[2] as u32, 0),
        faccessat2 => files::access(a[0] as i32, a[1], a[2] as u32, a[3] as u32),
        getdents64 => files::getdents(a[0], a[1], a[2], true),
        getdents => files::getdents(a[0], a[1], a[2], false),
        getcwd => files::getcwd(a[0], a[1]),
        chdir => files::chdir(a[0]),
        fchdir => files::fchdir(a[0]),
        chroot => files::chroot(a[0]),
        umask => files::umask(a[0] as u32),
        mkdir => files::mkdir(AT_FDCWD, a[0], a[1] as u32),
        mkdirat => files::mkdir(a[0] as i32, a[1], a[2] as u32),
        mknod => files::mknod(AT_FDCWD, a[0], a[1] as u32, a[2] as u64),
        mknodat => files::mknod(a[0] as i32, a[1], a[2] as u32, a[3] as u64),
        rmdir => files::unlink(AT_FDCWD, a[0], 0x200),
        unlink => files::unlink(AT_FDCWD, a[0], 0),
        unlinkat => files::unlink(a[0] as i32, a[1], a[2] as u32),
        rename => files::rename(AT_FDCWD, a[0], AT_FDCWD, a[1], 0),
        renameat => files::rename(a[0] as i32, a[1], a[2] as i32, a[3], 0),
        renameat2 => files::rename(a[0] as i32, a[1], a[2] as i32, a[3], a[4] as u32),
        link => files::link(AT_FDCWD, a[0], AT_FDCWD, a[1], 0),
        linkat => files::link(a[0] as i32, a[1], a[2] as i32, a[3], a[4] as u32),
        symlink => files::symlink(a[0], AT_FDCWD, a[1]),
        symlinkat => files::symlink(a[0], a[1] as i32, a[2]),
        readlink => files::readlink(AT_FDCWD, a[0], a[1], a[2]),
        readlinkat => files::readlink(a[0] as i32, a[1], a[2], a[3]),
        chmod => files::chmod(AT_FDCWD, a[0], a[1] as u32, 0),
        fchmodat => files::chmod(a[0] as i32, a[1], a[2] as u32, 0),
        fchmodat2 => files::chmod(a[0] as i32, a[1], a[2] as u32, a[3] as u32),
        fchmod => files::fchmod(a[0], a[1] as u32),
        chown => files::chown(AT_FDCWD, a[0], a[1] as u32, a[2] as u32, 0),
        lchown => files::chown(AT_FDCWD, a[0], a[1] as u32, a[2] as u32, 0x100),
        fchownat => files::chown(a[0] as i32, a[1], a[2] as u32, a[3] as u32, a[4] as u32),
        fchown => files::fchown(a[0], a[1] as u32, a[2] as u32),
        utimensat => files::utimens(a[0] as i32, a[1], a[2], a[3] as u32, 1),
        utimes => files::utimens(AT_FDCWD, a[0], a[1], 0, 1000),
        futimesat => files::utimens(a[0] as i32, a[1], a[2], 0, 1000),
        utime => files::utime(a[0], a[1]),
        truncate => files::truncate(a[0], a[1] as i64),
        ftruncate => files::ftruncate(a[0], a[1] as i64),
        fallocate => files::fallocate(a[0], a[1] as u32, a[2] as i64, a[3] as i64),
        fsync | fdatasync | syncfs => {
            let f = file(a[0])?;
            f.ops.sync(&f).map(|_| 0)
        }
        sync => {
            let _ = crate::fs::store::sync_all();
            Ok(0)
        }
        fadvise64 | readahead => file(a[0]).map(|_| 0),
        getxattr => files::getxattr(a[0], a[1], true),
        lgetxattr => files::getxattr(a[0], a[1], false),
        fgetxattr => file(a[0]).map_or_else(Err, |_| Err(ENODATA)),
        listxattr => files::path_only(a[0]).map(|_| 0),
        llistxattr => files::getxattr(a[0], 0, false).or_else(|e| if e == ENODATA { Ok(0) } else { Err(e) }),
        flistxattr => file(a[0]).map(|_| 0),
        setxattr | lsetxattr | fsetxattr => Err(EOPNOTSUPP),
        removexattr | lremovexattr | fremovexattr => Err(ENODATA),
        inotify_init => new_fd(crate::fs::notify::create(0), 0),
        inotify_init1 => new_fd(crate::fs::notify::create(a[0] as u32), a[0] as u32),
        inotify_add_watch => files::watch(a[0], a[1], a[2] as u32),
        inotify_rm_watch => crate::fs::notify::remove(&*file(a[0])?, a[1] as i32),
        memfd_create => files::memfd(a[0], a[1] as u32),
        sendfile => io::sendfile(a[0], a[1], a[2], a[3]),
        copy_file_range => io::copy_range(a),
        splice => io::splice(a),
        // ---- waiting ----
        poll => io::poll(a[0], a[1], if (a[2] as i32) < 0 { None } else { Some(time::deadline(a[2] as i32 as u64 * 1_000_000)) }),
        ppoll => {
            let d = time::opt_deadline(a[2])?;
            io::with_mask(a[3], a[4], || io::poll(a[0], a[1], d))
        }
        select => io::select(a, io::timeval_deadline(a[4])?),
        pselect6 => {
            let d = time::opt_deadline(a[4])?;
            let [m, s] = if a[5] != 0 { user::get::<[usize; 2]>(a[5])? } else { [0, 0] };
            io::with_mask(m, s, || io::select(a, d))
        }
        epoll_create => new_fd(crate::fs::epoll::create(0), 0),
        epoll_create1 => new_fd(crate::fs::epoll::create(0), a[0] as u32),
        epoll_ctl => io::epoll_ctl(a[0], a[1] as i32, a[2], a[3]),
        epoll_wait | epoll_pwait => {
            let d = if (a[3] as i32) < 0 { None } else { Some(time::deadline(a[3] as i32 as u64 * 1_000_000)) };
            let (m, s) = if n == epoll_wait { (0, 0) } else { (a[4], a[5]) };
            io::with_mask(m, s, || io::epoll_wait(a[0], a[1], a[2] as i32, d))
        }
        epoll_pwait2 => {
            let d = time::opt_deadline(a[3])?;
            io::with_mask(a[4], a[5], || io::epoll_wait(a[0], a[1], a[2] as i32, d))
        }
        eventfd => new_fd(crate::fs::events::eventfd(a[0] as u32 as u64, false, 0), 0),
        eventfd2 => new_fd(crate::fs::events::eventfd(a[0] as u32 as u64, a[1] & 1 != 0, a[1] as u32 & O_NONBLOCK), a[1] as u32),
        timerfd_create => new_fd(crate::fs::events::timerfd(a[0] as i32, a[1] as u32 & O_NONBLOCK)?, a[1] as u32),
        timerfd_settime => io::timerfd_settime(a),
        timerfd_gettime => {
            let (l, e) = crate::fs::events::timerfd_set(&*file(a[0])?, None)?;
            signals::put_itimer(a[1], l, e)
        }
        // ---- sockets ----
        socket => sockets::socket(a[0] as i32, a[1] as i32, a[2] as i32),
        socketpair => sockets::socketpair(a[0] as i32, a[1] as i32, a[2] as i32, a[3]),
        bind => sockets::bind(a[0], a[1], a[2]),
        listen => sockets::listen(a[0], a[1]),
        accept => sockets::accept(a[0], a[1], a[2], 0),
        accept4 => sockets::accept(a[0], a[1], a[2], a[3] as u32),
        connect => sockets::connect(a[0], a[1], a[2]),
        getsockname => sockets::name(a[0], a[1], a[2], false),
        getpeername => sockets::name(a[0], a[1], a[2], true),
        sendto => sockets::sendto(a),
        recvfrom => sockets::recvfrom(a),
        sendmsg => sockets::sendmsg(&file(a[0])?, a[1], a[2] as u32),
        recvmsg => sockets::recvmsg(&file(a[0])?, a[1], a[2] as u32),
        sendmmsg => sockets::sendmmsg(a),
        recvmmsg => sockets::recvmmsg(a),
        shutdown => sockets::shutdown(a[0], a[1] as u32),
        setsockopt => sockets::setsockopt(a[0], a[1] as i32, a[2] as i32, a[3], a[4]),
        getsockopt => sockets::getsockopt(a[0], a[1] as i32, a[2] as i32, a[3], a[4]),
        // ---- memory ----
        mmap => memory::mmap(a),
        munmap => t.space().ok_or(EINVAL)?.unmap(a[0], a[1]),
        mprotect => t.space().ok_or(EINVAL)?.protect(a[0], a[1], (a[2] & 7) as u8),
        madvise => memory::madvise(a[0], a[1], a[2] as i32),
        mremap => memory::mremap(a),
        brk => memory::brk(a[0]),
        msync => {
            if a[0] % crate::mm::PAGE != 0 || a[2] & !7 != 0 || a[2] & 5 == 5 {
                return Err(EINVAL);
            }
            if a[2] & 4 != 0 {
                memory::msync(a[0], a[1])
            } else {
                memory::mapped(a[0], a[1]).map(|_| 0)
            }
        }
        mincore => memory::mincore(a[0], a[1], a[2]),
        shmget => shm::get(a[0] as i32, a[1], a[2] as u32),
        shmat => shm::attach(a[0] as i32, a[1], a[2] as u32),
        shmdt => shm::detach(a[0]),
        shmctl => shm::control(a[0] as i32, a[1] as u32, a[2]),
        mlock | munlock | mlockall | munlockall | mlock2 => Ok(0),
        membarrier => process::membarrier(a[0], a[1]),
        // ---- processes ----
        clone | clone3 | fork | vfork => process::clone(f, n, a),
        exit => {
            crate::proc::exit((a[0] as i32 & 0xff) << 8);
            Ok(0)
        }
        exit_group => {
            crate::proc::exit_group(&t.proc, (a[0] as i32 & 0xff) << 8);
            Ok(0)
        }
        wait4 => process::wait4(a[0] as i32, a[1], a[2] as u32, a[3]),
        waitid => process::waitid(a[0] as i32, a[1] as i32, a[2], a[3] as u32, a[4]),
        futex => process::futex(a),
        set_tid_address => {
            t.clear_tid.set(a[0]);
            Ok(crate::cell::seen(t.tid.get()) as usize)
        }
        set_robust_list => {
            if a[1] != 24 {
                return Err(EINVAL);
            }
            t.robust.set(a[0]);
            Ok(0)
        }
        get_robust_list => {
            user::put(a[1], t.robust.get())?;
            user::put(a[2], 24usize)?;
            Ok(0)
        }
        rseq => process::rseq(a[0], a[1] as u32, a[2] as u32, a[3] as u32),
        getpid => Ok(crate::cell::seen(t.proc.pid) as usize),
        gettid => Ok(crate::cell::seen(t.tid.get()) as usize),
        getppid => Ok(crate::cell::seen(t.proc.parent_pid()) as usize),
        getpgrp => Ok(crate::cell::seen(t.proc.pgid.get()) as usize),
        getpgid => Ok(crate::cell::seen(process::other(a[0] as i32)?.pgid.get()) as usize),
        getsid => Ok(crate::cell::seen(process::other(a[0] as i32)?.sid.get()) as usize),
        setpgid => process::setpgid(a[0] as i32, a[1] as i32),
        setsid => process::setsid(),
        getuid => Ok(crate::cell::uid(crate::proc::cred().uid) as usize),
        geteuid => Ok(crate::cell::uid(crate::proc::cred().euid) as usize),
        getgid => Ok(crate::cell::gid(crate::proc::cred().gid) as usize),
        getegid => Ok(crate::cell::gid(crate::proc::cred().egid) as usize),
        setuid | setgid | setreuid | setregid | setresuid | setresgid | setfsuid | setfsgid => process::set_ids(n, a),
        getresuid | getresgid => process::get_ids(n, a),
        getgroups => process::getgroups(a[0], a[1]),
        setgroups => process::setgroups(a[0], a[1]),
        capget => process::capget(a[0], a[1]),
        capset => process::capset(a[0], a[1]),
        getrlimit => process::rlimit(0, a[0], 0, a[1]),
        setrlimit => process::rlimit(0, a[0], a[1], 0),
        prlimit64 => process::rlimit(a[0] as i32, a[1], a[2], a[3]),
        getrusage => process::getrusage(a[0] as i32, a[1]),
        times => process::times(a[0]),
        prctl => process::prctl(a),
        arch_prctl => process::arch_prctl(a[0], a[1]),
        personality => Ok(0),
        getpriority => process::priority(a[0], a[1] as i32, None),
        setpriority => process::priority(a[0], a[1] as i32, Some(a[2] as i32)),
        ioprio_set => Ok(0),
        ioprio_get => Ok(0),
        sched_yield => {
            sched::yield_now(true);
            Ok(0)
        }
        sched_getscheduler => Ok(process::by_tid(a[0] as i32)?.policy.get().0 as usize),
        sched_getparam => user::put(a[1], process::by_tid(a[0] as i32)?.policy.get().1).map(|_| 0),
        sched_setscheduler => process::policy(a[0] as i32, Some(a[1] as i32), a[2]),
        sched_setparam => process::policy(a[0] as i32, None, a[1]),
        sched_get_priority_max | sched_get_priority_min => match a[0] {
            1 | 2 => Ok(if n == sched_get_priority_max { 99 } else { 1 }),
            0 | 3 | 5 | 6 => Ok(0),
            _ => Err(EINVAL),
        },
        sched_rr_get_interval => user::put(a[1], [0i64, 4_000_000]).map(|_| 0),
        sched_getaffinity => process::affinity(a[0] as i32, a[1] as u32 as usize, a[2]),
        sched_setaffinity => process::set_affinity(a[0] as i32, a[1] as u32 as usize, a[2]),
        getcpu => {
            for (p, v) in [(a[0], crate::smp::me().id.get() as u32), (a[1], 0)] {
                if p != 0 {
                    user::put(p, v)?;
                }
            }
            Ok(0)
        }
        pidfd_open => process::pidfd_open(a[0] as i32, a[1] as u32),
        unshare => {
            if a[0] & 0x7e020080 != 0 {
                return Err(EPERM);
            }
            process::unshare(a[0] as u64)
        }
        seccomp | io_uring_setup => Err(ENOSYS),
        // ---- signals ----
        rt_sigaction => signals::action(a),
        rt_sigprocmask => signals::procmask(a),
        rt_sigpending => signals::pending(a[0]),
        rt_sigsuspend => signals::suspend(a[0]),
        rt_sigtimedwait => signals::timedwait(a),
        rt_sigqueueinfo => signals::queue(a[0] as i32, None, a[1] as i32, a[2]),
        rt_tgsigqueueinfo => signals::queue(a[0] as i32, Some(a[1] as i32), a[2] as i32, a[3]),
        sigaltstack => signals::altstack(f.sp(), a[0], a[1]),
        kill => signals::kill(a[0] as i32, a[1] as i32),
        tkill => signals::tgkill(None, a[0] as i32, a[1] as i32),
        tgkill => signals::tgkill(Some(a[0] as i32), a[1] as i32, a[2] as i32),
        pidfd_send_signal => signals::pidfd_send(a[0], a[1] as i32),
        signalfd => signals::signalfd(a[0] as i32, a[1], 0),
        signalfd4 => signals::signalfd(a[0] as i32, a[1], a[3] as u32),
        pause => signals::suspend_now(),
        alarm => signals::alarm(a[0]),
        getitimer => signals::getitimer(a[0], a[1]),
        setitimer => signals::setitimer(a[0], a[1], a[2]),
        timer_create => signals::timer_create(a[0] as i32, a[1], a[2]),
        timer_settime => signals::timer_settime(a[0] as i32, a[1] as u32, a[2], a[3]),
        timer_gettime => signals::timer_gettime(a[0] as i32, a[1]),
        timer_getoverrun => signals::timer_overrun(a[0] as i32),
        timer_delete => signals::timer_delete(a[0] as i32),
        // ---- time and system ----
        clock_gettime => {
            user::put(a[1], time::to_spec(time::clock(a[0] as i32)?))?;
            Ok(0)
        }
        clock_getres => {
            time::clock(a[0] as i32)?;
            if a[1] != 0 {
                user::put(a[1], [0i64, if matches!(a[0], 5 | 6) { 4_000_000 } else { 1 }])?;
            }
            Ok(0)
        }
        clock_settime => {
            if a[0] != 0 {
                return Err(EINVAL);
            }
            crate::proc::right(cap::SYS_TIME)?;
            // Far enough from the end of the count that it never gets there.
            let t = time::get_spec(a[1])?;
            if t > i64::MAX as u64 / 2 {
                return Err(EINVAL);
            }
            time::set_real(t as i64);
            Ok(0)
        }
        gettimeofday => {
            if a[0] != 0 {
                let r = time::real();
                user::put(a[0], [r / 1_000_000_000, r % 1_000_000_000 / 1000])?;
            }
            if a[1] != 0 {
                user::put(a[1], 0u64)?;
            }
            Ok(0)
        }
        Nr::time => {
            let s = crate::time::real() / 1_000_000_000;
            if a[0] != 0 {
                user::put(a[0], s)?;
            }
            Ok(s as usize)
        }
        nanosleep => process::sleep(1, 0, a[0], a[1]),
        clock_nanosleep => process::sleep(a[0] as i32, a[1] as u32, a[2], a[3]),
        uname => process::uname(a[0]),
        sysinfo => process::sysinfo(a[0]),
        sethostname => {
            crate::proc::right(cap::SYS_ADMIN)?;
            let mut b = vec![0u8; a[1].min(64)];
            user::read(a[0], &mut b)?;
            *HOSTNAME.lock() = String::from_utf8_lossy(&b).into_owned();
            Ok(0)
        }
        getrandom => {
            if a[2] & !7 != 0 {
                return Err(EINVAL);
            }
            crate::random::read(&mut user::Buf::user(a[0], a[1])?)
        }
        reboot => match a[2] as u32 {
            _ if a[0] as u32 != 0xfee1_dead => Err(EINVAL),
            _ if !crate::proc::cred().has(cap::SYS_BOOT) => Err(EPERM),
            0x4321_fedc => arch::power_off(a[3] as u8), // our own use of the last argument: a test's result
            0xcdef_0123 => arch::power_off(0),
            0x0123_4567 => arch::restart(),
            0 | 0x89ab_cdef => Ok(0),
            _ => Err(EINVAL),
        },
        restart_syscall => Err(EINTR),
        execve | execveat | rt_sigreturn | cell => unreachable!(),
    }
}
