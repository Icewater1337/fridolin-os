//! Error numbers as programs know them.
#![allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Errno(pub i32);
pub type Res<T = usize> = Result<T, Errno>;

macro_rules! errnos { ($($n:ident = $v:expr),* $(,)?) => { $(pub const $n: Errno = Errno($v);)* } }
errnos! {
    EPERM = 1, ENOENT = 2, ESRCH = 3, EINTR = 4, EIO = 5, ENXIO = 6, E2BIG = 7, ENOEXEC = 8, EBADF = 9,
    ECHILD = 10, EAGAIN = 11, ENOMEM = 12, EACCES = 13, EFAULT = 14, EBUSY = 16, EEXIST = 17, EXDEV = 18,
    ENODEV = 19, ENOTDIR = 20, EISDIR = 21, EINVAL = 22, EMFILE = 24, ENOTTY = 25, ETXTBSY = 26, EFBIG = 27,
    ENOSPC = 28, ESPIPE = 29, EROFS = 30, EMLINK = 31, EPIPE = 32, ERANGE = 34, EDEADLK = 35, ENAMETOOLONG = 36,
    ENOLCK = 37,
    ENOSYS = 38, ENOTEMPTY = 39, ELOOP = 40, ENODATA = 61, EOVERFLOW = 75, ENOTSOCK = 88, EDESTADDRREQ = 89,
    EMSGSIZE = 90, EPROTOTYPE = 91, ENOPROTOOPT = 92, EPROTONOSUPPORT = 93, ESOCKTNOSUPPORT = 94, EOPNOTSUPP = 95,
    EAFNOSUPPORT = 97, EADDRINUSE = 98, EADDRNOTAVAIL = 99, ENETUNREACH = 101, ECONNABORTED = 103, ECONNRESET = 104, ENOBUFS = 105,
    EISCONN = 106, ENOTCONN = 107, ETOOMANYREFS = 109, ETIMEDOUT = 110, ECONNREFUSED = 111, EHOSTUNREACH = 113, EALREADY = 114, EINPROGRESS = 115,
    // Only inside the kernel: a signal interrupted the call. The code that
    // delivers signals turns these into a restart or into EINTR.
    ERESTART = 512,      // restart if the handler asks for it, else EINTR
    ERESTARTSURE = 513,  // restart in any case
    ERESTARTNOHAND = 514, // restart only if no handler ran, else EINTR
    // Only inside the kernel: a copy from or to a program met memory that has
    // to come from a disk first, and could not wait because of a lock. See
    // `wait::retry`.
    EABSENT = 600,
}
