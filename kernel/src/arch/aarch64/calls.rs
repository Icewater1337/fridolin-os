//! Numbers and layouts of system calls that differ between processors.
use crate::fs::Stat;
use crate::syscall::Nr;

pub const O_DIRECT: u32 = 0o200000;
pub const O_LARGEFILE: u32 = 0o400000;
pub const O_DIRECTORY: u32 = 0o40000;
pub const O_NOFOLLOW: u32 = 0o100000;

pub const EPOLL_EVENT_SIZE: usize = 16;
pub fn epoll_event(events: u32, data: u64) -> [u8; EPOLL_EVENT_SIZE] {
    let mut b = [0; 16];
    b[..4].copy_from_slice(&events.to_le_bytes());
    b[8..].copy_from_slice(&data.to_le_bytes());
    b
}
pub fn epoll_event_from(b: &[u8; EPOLL_EVENT_SIZE]) -> (u32, u64) {
    (u32::from_le_bytes(b[..4].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()))
}
pub fn stat_bytes(s: &Stat) -> [u64; 16] {
    let t = |n: i64| [n.div_euclid(1_000_000_000) as u64, n.rem_euclid(1_000_000_000) as u64];
    let (a, m, c) = (t(s.atime), t(s.mtime), t(s.ctime));
    [
        s.dev, s.ino, s.mode as u64 | (s.nlink as u64) << 32, s.uid as u64 | (s.gid as u64) << 32, s.rdev, 0, s.size, 4096, s.blocks,
        a[0], a[1], m[0], m[1], c[0], c[1], 0,
    ]
}
macro_rules! table { ($n:expr; $($num:literal $name:ident,)*) => { match $n { $($num => Some(Nr::$name),)* _ => None } } }
#[rustfmt::skip]
pub fn call_number(n: usize) -> Option<Nr> {
    table!(n;
        5 setxattr, 6 lsetxattr, 7 fsetxattr, 8 getxattr, 9 lgetxattr, 10 fgetxattr, 11 listxattr, 12 llistxattr, 13 flistxattr,
        14 removexattr, 15 lremovexattr, 16 fremovexattr, 17 getcwd, 19 eventfd2, 20 epoll_create1, 21 epoll_ctl, 22 epoll_pwait,
        23 dup, 24 dup3, 25 fcntl, 26 inotify_init1, 27 inotify_add_watch, 28 inotify_rm_watch, 29 ioctl, 30 ioprio_set,
        31 ioprio_get, 32 flock, 33 mknodat, 34 mkdirat, 35 unlinkat, 36 symlinkat, 37 linkat, 38 renameat, 43 statfs, 44 fstatfs,
        45 truncate, 46 ftruncate, 47 fallocate, 48 faccessat, 49 chdir, 50 fchdir, 51 chroot, 52 fchmod, 53 fchmodat, 54 fchownat,
        55 fchown, 56 openat, 57 close, 59 pipe2, 61 getdents64, 62 lseek, 63 read, 64 write, 65 readv, 66 writev, 67 pread64,
        68 pwrite64, 69 preadv, 70 pwritev, 71 sendfile, 72 pselect6, 73 ppoll, 74 signalfd4, 76 splice, 78 readlinkat,
        79 newfstatat, 80 fstat, 81 sync, 82 fsync, 83 fdatasync, 85 timerfd_create, 86 timerfd_settime, 87 timerfd_gettime,
        88 utimensat, 90 capget, 91 capset, 92 personality, 93 exit, 94 exit_group, 95 waitid, 96 set_tid_address, 97 unshare,
        98 futex, 99 set_robust_list, 100 get_robust_list, 101 nanosleep, 102 getitimer, 103 setitimer, 107 timer_create,
        108 timer_gettime, 109 timer_getoverrun, 110 timer_settime, 111 timer_delete, 112 clock_settime, 113 clock_gettime,
        114 clock_getres, 115 clock_nanosleep, 118 sched_setparam, 119 sched_setscheduler, 120 sched_getscheduler,
        121 sched_getparam, 122 sched_setaffinity, 123 sched_getaffinity, 124 sched_yield, 125 sched_get_priority_max,
        126 sched_get_priority_min, 127 sched_rr_get_interval, 128 restart_syscall, 129 kill, 130 tkill, 131 tgkill,
        132 sigaltstack, 133 rt_sigsuspend, 134 rt_sigaction, 135 rt_sigprocmask, 136 rt_sigpending, 137 rt_sigtimedwait,
        138 rt_sigqueueinfo, 139 rt_sigreturn, 140 setpriority, 141 getpriority, 142 reboot, 143 setregid, 144 setgid,
        145 setreuid, 146 setuid, 147 setresuid, 148 getresuid, 149 setresgid, 150 getresgid, 151 setfsuid, 152 setfsgid,
        153 times, 154 setpgid, 155 getpgid, 156 getsid, 157 setsid, 158 getgroups, 159 setgroups, 160 uname, 161 sethostname,
        163 getrlimit, 164 setrlimit, 165 getrusage, 166 umask, 167 prctl, 168 getcpu, 169 gettimeofday, 172 getpid, 173 getppid,
        174 getuid, 175 geteuid, 176 getgid, 177 getegid, 178 gettid, 179 sysinfo, 194 shmget, 195 shmctl, 196 shmat, 197 shmdt, 198 socket, 199 socketpair, 200 bind,
        201 listen, 202 accept, 203 connect, 204 getsockname, 205 getpeername, 206 sendto, 207 recvfrom, 208 setsockopt,
        209 getsockopt, 210 shutdown, 211 sendmsg, 212 recvmsg, 213 readahead, 214 brk, 215 munmap, 216 mremap, 220 clone,
        221 execve, 222 mmap, 223 fadvise64, 226 mprotect, 227 msync, 228 mlock, 229 munlock, 230 mlockall, 231 munlockall,
        232 mincore, 233 madvise, 240 rt_tgsigqueueinfo, 242 accept4, 243 recvmmsg, 260 wait4, 261 prlimit64, 267 syncfs,
        269 sendmmsg, 276 renameat2, 277 seccomp, 278 getrandom, 279 memfd_create, 281 execveat, 283 membarrier, 284 mlock2,
        285 copy_file_range, 286 preadv2, 287 pwritev2, 291 statx, 293 rseq, 424 pidfd_send_signal, 425 io_uring_setup,
        434 pidfd_open, 435 clone3, 436 close_range, 437 openat2, 439 faccessat2, 441 epoll_pwait2, 452 fchmodat2,
    )
}
