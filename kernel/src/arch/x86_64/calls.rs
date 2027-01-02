//! Numbers and layouts of system calls that differ between processors.
use crate::fs::Stat;
use crate::syscall::Nr;

pub const O_DIRECT: u32 = 0o40000;
pub const O_LARGEFILE: u32 = 0o100000;
pub const O_DIRECTORY: u32 = 0o200000;
pub const O_NOFOLLOW: u32 = 0o400000;

/// struct epoll_event is packed on this processor.
pub const EPOLL_EVENT_SIZE: usize = 12;
pub fn epoll_event(events: u32, data: u64) -> [u8; EPOLL_EVENT_SIZE] {
    let mut b = [0; 12];
    b[..4].copy_from_slice(&events.to_le_bytes());
    b[4..].copy_from_slice(&data.to_le_bytes());
    b
}
pub fn epoll_event_from(b: &[u8; EPOLL_EVENT_SIZE]) -> (u32, u64) {
    (u32::from_le_bytes(b[..4].try_into().unwrap()), u64::from_le_bytes(b[4..].try_into().unwrap()))
}
pub fn stat_bytes(s: &Stat) -> [u64; 18] {
    let t = |n: i64| [n.div_euclid(1_000_000_000) as u64, n.rem_euclid(1_000_000_000) as u64];
    let (a, m, c) = (t(s.atime), t(s.mtime), t(s.ctime));
    [
        s.dev, s.ino, s.nlink as u64, s.mode as u64 | (s.uid as u64) << 32, s.gid as u64, s.rdev, s.size, 4096, s.blocks,
        a[0], a[1], m[0], m[1], c[0], c[1], 0, 0, 0,
    ]
}
macro_rules! table { ($n:expr; $($num:literal $name:ident,)*) => { match $n { $($num => Some(Nr::$name),)* _ => None } } }
#[rustfmt::skip]
pub fn call_number(n: usize) -> Option<Nr> {
    table!(n;
        0 read, 1 write, 2 open, 3 close, 4 stat, 5 fstat, 6 lstat, 7 poll, 8 lseek, 9 mmap, 10 mprotect, 11 munmap, 12 brk,
        13 rt_sigaction, 14 rt_sigprocmask, 15 rt_sigreturn, 16 ioctl, 17 pread64, 18 pwrite64, 19 readv, 20 writev, 21 access,
        22 pipe, 23 select, 24 sched_yield, 25 mremap, 26 msync, 27 mincore, 28 madvise, 32 dup, 33 dup2, 34 pause, 35 nanosleep,
        29 shmget, 30 shmat, 31 shmctl, 36 getitimer, 37 alarm, 38 setitimer, 39 getpid, 40 sendfile, 41 socket, 42 connect, 43 accept, 44 sendto, 45 recvfrom,
        46 sendmsg, 47 recvmsg, 48 shutdown, 49 bind, 50 listen, 51 getsockname, 52 getpeername, 53 socketpair, 54 setsockopt,
        55 getsockopt, 56 clone, 57 fork, 58 vfork, 59 execve, 60 exit, 61 wait4, 62 kill, 63 uname, 67 shmdt, 72 fcntl, 73 flock, 74 fsync,
        75 fdatasync, 76 truncate, 77 ftruncate, 78 getdents, 79 getcwd, 80 chdir, 81 fchdir, 82 rename, 83 mkdir, 84 rmdir,
        85 creat, 86 link, 87 unlink, 88 symlink, 89 readlink, 90 chmod, 91 fchmod, 92 chown, 93 fchown, 94 lchown, 95 umask,
        96 gettimeofday, 97 getrlimit, 98 getrusage, 99 sysinfo, 100 times, 102 getuid, 104 getgid, 105 setuid, 106 setgid,
        107 geteuid, 108 getegid, 109 setpgid, 110 getppid, 111 getpgrp, 112 setsid, 113 setreuid, 114 setregid, 115 getgroups,
        116 setgroups, 117 setresuid, 118 getresuid, 119 setresgid, 120 getresgid, 121 getpgid, 122 setfsuid, 123 setfsgid,
        124 getsid, 125 capget, 126 capset, 127 rt_sigpending, 128 rt_sigtimedwait, 129 rt_sigqueueinfo, 130 rt_sigsuspend,
        131 sigaltstack, 132 utime, 133 mknod, 135 personality, 137 statfs, 138 fstatfs, 140 getpriority, 141 setpriority,
        142 sched_setparam, 143 sched_getparam, 144 sched_setscheduler, 145 sched_getscheduler, 146 sched_get_priority_max,
        147 sched_get_priority_min, 148 sched_rr_get_interval, 149 mlock, 150 munlock, 151 mlockall, 152 munlockall, 157 prctl,
        158 arch_prctl, 160 setrlimit, 161 chroot, 162 sync, 169 reboot, 170 sethostname, 186 gettid, 187 readahead, 188 setxattr,
        189 lsetxattr, 190 fsetxattr, 191 getxattr, 192 lgetxattr, 193 fgetxattr, 194 listxattr, 195 llistxattr, 196 flistxattr,
        197 removexattr, 198 lremovexattr, 199 fremovexattr, 200 tkill, 201 time, 202 futex, 203 sched_setaffinity,
        204 sched_getaffinity, 213 epoll_create, 217 getdents64, 218 set_tid_address, 219 restart_syscall, 221 fadvise64,
        222 timer_create, 223 timer_settime, 224 timer_gettime, 225 timer_getoverrun, 226 timer_delete, 227 clock_settime,
        228 clock_gettime, 229 clock_getres, 230 clock_nanosleep, 231 exit_group, 232 epoll_wait, 233 epoll_ctl, 234 tgkill,
        235 utimes, 247 waitid, 251 ioprio_set, 252 ioprio_get, 253 inotify_init, 254 inotify_add_watch, 255 inotify_rm_watch,
        257 openat, 258 mkdirat, 259 mknodat, 260 fchownat, 261 futimesat, 262 newfstatat, 263 unlinkat, 264 renameat, 265 linkat,
        266 symlinkat, 267 readlinkat, 268 fchmodat, 269 faccessat, 270 pselect6, 271 ppoll, 272 unshare, 273 set_robust_list,
        274 get_robust_list, 275 splice, 280 utimensat, 281 epoll_pwait, 282 signalfd, 283 timerfd_create, 284 eventfd,
        285 fallocate, 286 timerfd_settime, 287 timerfd_gettime, 288 accept4, 289 signalfd4, 290 eventfd2, 291 epoll_create1,
        292 dup3, 293 pipe2, 294 inotify_init1, 295 preadv, 296 pwritev, 297 rt_tgsigqueueinfo, 299 recvmmsg, 302 prlimit64,
        306 syncfs, 307 sendmmsg, 309 getcpu, 316 renameat2, 317 seccomp, 318 getrandom, 319 memfd_create, 322 execveat,
        324 membarrier, 325 mlock2, 326 copy_file_range, 327 preadv2, 328 pwritev2, 332 statx, 334 rseq, 424 pidfd_send_signal,
        425 io_uring_setup, 434 pidfd_open, 435 clone3, 436 close_range, 437 openat2, 439 faccessat2, 441 epoll_pwait2, 452 fchmodat2,
    )
}
