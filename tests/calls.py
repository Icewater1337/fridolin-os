#!/usr/bin/python3
# Asks the kernel for things Python's own tests do not cover, straight through
# the C library. Runs on Linux too: Linux is the reference.
import ctypes, errno, fcntl, mmap, os, platform, resource, select, signal, socket, struct, subprocess, sys, tempfile, threading, time, traceback
C = ctypes.CDLL(None, use_errno=True)
C.mmap.restype = C.mremap.restype = ctypes.c_void_p
C.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]
C.mremap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_size_t, ctypes.c_int, ctypes.c_void_p]
C.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
C.mprotect.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]
C.madvise.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]
C.sbrk.restype = ctypes.c_void_p; C.sbrk.argtypes = [ctypes.c_long]
X86 = platform.machine() == "x86_64"
NR = dict(futex=202, set_robust_list=273, tgkill=234, gettid=186, close_range=436, clone3=435, pidfd_open=434, renameat2=316, statx=332, membarrier=324, kill=62, wait4=61, tkill=200, queue=129) if X86 else \
     dict(futex=98, set_robust_list=99, tgkill=131, gettid=178, close_range=436, clone3=435, pidfd_open=434, renameat2=276, statx=291, membarrier=283, kill=129, wait4=260, tkill=130, queue=138)
P = 4096; R, W, X = 1, 2, 4; SHARED, PRIVATE, FIXED, ANON, NOREPLACE = 1, 2, 16, 32, 0x100000
FAILED = 2**64 - 1

def syscall(name, *a):
    r = C.syscall(NR[name], *[ctypes.c_long(x) if isinstance(x, int) else x for x in a])
    return -ctypes.get_errno() if r == -1 else r
def need(ok, what=""):
    if not ok: raise AssertionError(what)
def new(pages, prot=R | W, flags=PRIVATE | ANON, fd=-1, off=0, at=0):
    a = C.mmap(at, pages * P, prot, flags, fd, off)
    if a == FAILED: raise OSError(ctypes.get_errno(), "mmap")
    return a
def put(a, b): ctypes.memmove(a, b, len(b))
def get(a, n): return ctypes.string_at(a, n)
def refused(e, f, *a):
    try: f(*a)
    except OSError as x: need(x.errno == e, x)
    else: need(False, "allowed")
def child(f):
    """Runs f in a child; returns its exit status as wait gives it."""
    p = os.fork()
    if p == 0:
        signal.alarm(20)
        try: f(); os._exit(0)
        except BaseException: traceback.print_exc(); os._exit(99)
    return os.waitpid(p, 0)[1]
def dies(sig, f):
    s = child(f); need(os.WIFSIGNALED(s) and os.WTERMSIG(s) == sig, f"status {s:#x} instead of signal {sig}")

TESTS = []
def test(f): TESTS.append(f); return f

@test
def memory_moves_and_grows():
    a = new(4); put(a, b"one"); put(a + 3 * P, b"four")
    b = C.mremap(a, 4 * P, 64 * P, 1, None); need(b != FAILED)
    need(get(b, 3) == b"one" and get(b + 3 * P, 4) == b"four" and get(b + 63 * P, 4) == bytes(4))
    b2 = C.mremap(b, 64 * P, 2 * P, 0, None); need(b2 == b and get(b, 3) == b"one")
    hole = new(8); C.munmap(hole, 8 * P)
    c = C.mremap(b, 2 * P, 2 * P, 3, hole); need(c == hole and get(c, 3) == b"one")
    dies(signal.SIGSEGV, lambda: get(b, 1))
    C.munmap(c, 2 * P)
@test
def memory_protection():
    a = new(3); put(a + P, b"x"); need(C.mprotect(a + P, P, R) == 0)
    need(get(a + P, 1) == b"x"); dies(signal.SIGSEGV, lambda: put(a + P, b"y"))
    C.mprotect(a + P, P, 0); dies(signal.SIGSEGV, lambda: get(a + P, 1))
    C.mprotect(a + P, P, R | W); need(get(a + P, 1) == b"x"); put(a + P, b"z"); C.munmap(a, 3 * P)
    code = new(1); put(code, b"\xc3" if X86 else b"\xc0\x03\x5f\xd6")
    dies(signal.SIGSEGV, lambda: ctypes.CFUNCTYPE(None)(code)())
    C.mprotect(code, P, R | X); ctypes.CFUNCTYPE(None)(code)()
@test
def memory_fixed_places():
    a = new(4); put(a, b"old"); ctypes.set_errno(0)
    need(C.mmap(a, P, R | W, PRIVATE | ANON | NOREPLACE, -1, 0) == FAILED and ctypes.get_errno() == errno.EEXIST)
    need(new(1, at=a, flags=PRIVATE | ANON | FIXED) == a and get(a, 3) == bytes(3)); C.munmap(a, 4 * P)
@test
def memory_given_back():
    a = new(8); put(a, b"q" * 8 * P); need(C.madvise(a + P, 2 * P, 4) == 0)
    need(get(a, 1) == b"q" and get(a + P, 2 * P) == bytes(2 * P) and get(a + 3 * P, 1) == b"q")
    need(C.madvise(a, 8 * P, 18) == 0)                  # wipe on fork
    def f(): need(get(a, 1) == b"\0")
    need(child(f) == 0 and get(a, 1) == b"q"); C.madvise(a, 8 * P, 19)
    need(C.madvise(a, 8 * P, 10) == 0); dies(signal.SIGSEGV, lambda: get(a, 1)); C.munmap(a, 8 * P)
@test
def memory_copied_on_write():
    a = new(16); put(a, b"parent" * 1000); r, w = os.pipe()
    def f():
        put(a, b"child!"); os.write(w, get(a, 12))
        need(child(lambda: (need(get(a, 12) == b"child!parent"), put(a, b"grand!"))) == 0 and get(a, 6) == b"child!")
    need(child(f) == 0 and os.read(r, 99) == b"child!parent" and get(a, 12) == b"parentparent"); C.munmap(a, 16 * P)
@test
def memory_shared():
    a = new(2, flags=SHARED | ANON)
    need(child(lambda: put(a, b"seen")) == 0 and get(a, 4) == b"seen"); C.munmap(a, 2 * P)
@test
def files_in_memory():
    with tempfile.TemporaryFile() as f:
        f.write(b"a" * P + b"b" * 100); f.flush(); fd = f.fileno()
        s, p = new(2, flags=SHARED, fd=fd), new(2, flags=PRIVATE, fd=fd)
        put(s, b"S"); need(os.pread(fd, 2, 0) == b"Sa" and get(p, 2) == b"Sa")
        put(p, b"P"); need(os.pread(fd, 1, 0) == b"S" and get(s, 1) == b"S" and get(p, 1) == b"P")
        need(get(s + P + 100, 10) == bytes(10))
        os.pwrite(fd, b"W", 1); need(get(s + 1, 1) == b"W" and get(p + 1, 1) == b"a")
        os.ftruncate(fd, 10); dies(signal.SIGBUS, lambda: get(s + P, 1)); need(get(s + 10, 5) == bytes(5))
        C.munmap(s, 2 * P); C.munmap(p, 2 * P)
@test
def files_with_holes():
    with tempfile.TemporaryFile() as f:
        fd = f.fileno(); os.pwrite(fd, b"end", 10 << 20); need(os.stat(fd).st_size == (10 << 20) + 3)
        need(os.pread(fd, 100, 5 << 20) == bytes(100)); os.posix_fallocate(fd, 0, 20 << 20); need(os.stat(fd).st_size == 20 << 20)
        os.pwrite(fd, b"x" * 3 * P, 0); need(C.fallocate(fd, 3, ctypes.c_long(P), ctypes.c_long(P)) == 0)
        need(os.pread(fd, 3 * P, 0) == b"x" * P + bytes(P) + b"x" * P)
@test
def memory_ends():
    # A program that takes too much is told so or ended; the system goes on.
    def f():
        resource.setrlimit(resource.RLIMIT_AS, (1 << 30, 1 << 30))
        try: bytearray(2 << 30); os._exit(1)
        except MemoryError: pass
    need(child(f) == 0)
@test
def stack_grows():
    def f():
        def down(n): return 0 if n == 0 else 1 + down(n - 1)
        threading.stack_size(64 << 20); sys.setrecursionlimit(10**6); t = threading.Thread(target=down, args=(30000,)); t.start(); t.join()
    need(child(f) == 0)
    need(subprocess.run(["bash", "-c", "f() { [ $1 = 0 ] || f $(($1-1)); }; f 3000"]).returncode == 0)
@test
def signals_on_their_own_stack():
    import faulthandler
    r = subprocess.run([sys.executable, "-c", "import faulthandler; faulthandler.enable(); faulthandler._stack_overflow()"], capture_output=True)
    need(r.returncode == -signal.SIGSEGV and b"Fatal Python error" in r.stderr, r)
@test
def signals_keep_registers():
    # Interrupts a computation in floating point thousands of times.
    n = [0]
    def h(*a): n[0] += 1; sum(i * 0.1 for i in range(10))
    old = signal.signal(signal.SIGALRM, h); signal.setitimer(signal.ITIMER_REAL, 0.0005, 0.0005)
    first = sum(i * 1.1 for i in range(200000))
    for _ in range(12): need(sum(i * 1.1 for i in range(200000)) == first)
    signal.setitimer(signal.ITIMER_REAL, 0); signal.signal(signal.SIGALRM, old); need(n[0] > 20, n[0])
@test
def signals_with_values():
    signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGRTMIN, signal.SIGUSR1])
    for v in (7, 8, 9): need(C.sigqueue(os.getpid(), int(signal.SIGRTMIN), ctypes.c_void_p(v)) == 0)
    os.kill(os.getpid(), signal.SIGUSR1); os.kill(os.getpid(), signal.SIGUSR1)
    got = [signal.sigtimedwait([signal.SIGRTMIN, signal.SIGUSR1], 1) for _ in range(4)]
    need([g.si_signo for g in got].count(signal.SIGRTMIN) == 3 and got[0].si_pid == os.getpid())
    need(signal.sigtimedwait([signal.SIGRTMIN, signal.SIGUSR1], 0.01) is None)
    signal.pthread_sigmask(signal.SIG_UNBLOCK, [signal.SIGRTMIN, signal.SIGUSR1])
@test
def signals_refused():
    low = -2**31; me = os.getpid(); need(syscall("kill", low, 0) == -errno.ESRCH); need(syscall("wait4", low, 0, 1, 0) == -errno.ESRCH)
    need(syscall("tgkill", 0, me, 0) == -errno.EINVAL); need(syscall("tgkill", me, 0, 0) == -errno.EINVAL); need(syscall("tkill", 0, 0) == -errno.EINVAL)
    info = ctypes.create_string_buffer(128)
    def stranger():
        os.setresuid(65534, 65534, 65534)
        for code in (-1, 0, -6): struct.pack_into("iii", info, 0, 12, 0, code); need(syscall("queue", me, 12, info) == -errno.EPERM, f"code {code}")
        need(syscall("kill", me, 12) == -errno.EPERM)
    need(child(stranger) == 0)
    def forged(): struct.pack_into("iii", info, 0, 12, 0, 0); need(syscall("queue", me, 12, info) == -errno.EPERM)
    need(child(forged) == 0)
@test
def absurd_numbers():
    # None of these may do more than fail.
    big = [2**64 - 1, 2**64 - 4096, 2**63 - 1, 2**63, 2**63 - 4096, 2**64 - 17, 2**48]
    C.mremap.restype = ctypes.c_void_p; f = os.memfd_create("x"); os.ftruncate(f, 8192); a = new(2); s = socket.socket(socket.AF_UNIX); h = ctypes.create_string_buffer(256); at = ctypes.addressof(h)
    for x in big:
        need(C.mremap(a, x, P, 1, None) == FAILED); C.mmap(None, 2 * P, R, PRIVATE, f, ctypes.c_long(x)); C.mmap(None, x, R, PRIVATE | ANON, -1, 0); C.munmap(x & ~4095, x); C.mprotect(x & ~4095, x, R)
        struct.pack_into("QQQQQQQ", h, 0, 0, 0, 0, 0, at + 100, x, 0); struct.pack_into("Qii", h, 100, x, 1, 1); need(C.sendmsg(s.fileno(), h, 0) == -1)
        for l in big: struct.pack_into("hhqqi", h, 0, 0, 0, x - 2**64 if x >= 2**63 else x, l - 2**64 if l >= 2**63 else l, 0); C.fcntl(f, 5, h)
        def stack():
            signal.signal(signal.SIGUSR1, lambda *_: None); C.sigaltstack(struct.pack("QiQ", 4096, 0, x), None); C.sigaltstack(None, h); os.kill(os.getpid(), signal.SIGUSR1)
        child(stack)
        def times():
            for w in (0, 1, 2): C.setitimer(w, struct.pack("qqqq", x & (2**63 - 1), 999999, x & (2**63 - 1), 999999), None); C.setitimer(w, h, None)
        need(child(times) == 0)
    need(C.munmap(a, 2 * P) == 0)
    # A timer that is always due must leave time for others: a machine in a machine in a machine still makes some 180 rounds.
    def storm():
        signal.signal(signal.SIGALRM, signal.SIG_IGN); t = C.timerfd_create(1, 0); need(C.timerfd_settime(t, 0, struct.pack("qqqq", 0, 1, 0, 1), None) == 0)
        e = time.monotonic() + 0.1; n = 0
        while time.monotonic() < e: n += 1
        need(n > 20, f"only {n} rounds"); need(struct.unpack("Q", os.read(t, 8))[0] > 50_000_000)
    need(child(storm) == 0)
@test
def futexes():
    m = mmap.mmap(-1, P); a = ctypes.addressof(ctypes.c_int.from_buffer(m)); ctypes.c_int.from_address(a).value = 5
    need(syscall("futex", a, 0, 4, None, None, 0) == -errno.EAGAIN)
    t = struct.pack("qq", 0, 20_000_000); s = time.monotonic()
    need(syscall("futex", a, 0, 5, t, None, 0) == -errno.ETIMEDOUT and time.monotonic() - s >= 0.02)
    p = os.fork()
    if p == 0: os._exit(0 if syscall("futex", a, 0, 5, struct.pack("qq", 5, 0), None, 0) == 0 else 1)
    while syscall("futex", a, 1, 1, None, None, 0) == 0: time.sleep(0.001)
    need(os.waitpid(p, 0)[1] == 0)
    # A robust one: its owner dies, the kernel says so.
    def f():
        head = (ctypes.c_long * 3)(); node = a + 64
        ctypes.c_long.from_address(node).value = ctypes.addressof(head); head[0] = node; head[1] = 8; head[2] = 0
        ctypes.c_uint.from_address(node + 8).value = os.getpid(); need(syscall("set_robust_list", ctypes.addressof(head), 24) == 0); os.kill(os.getpid(), 9)
    pid_was = child(f); need(os.WTERMSIG(pid_was) == 9 and ctypes.c_uint.from_address(a + 72).value & 0x40000000, "owner died")
    # And whoever waits for it is told at once. A number is changed exactly once, too, before others are woken.
    r, w = os.pipe(); p = os.fork()
    if p == 0:
        lock = ctypes.c_uint.from_address(a + 72)
        while not (v := lock.value) or v & 0x40000000: time.sleep(.001)
        lock.value = v | 0x80000000; os.write(w, b"x"); os._exit(0 if syscall("futex", a + 72, 0, v | 0x80000000, struct.pack("qq", 20, 0), None, 0) == 0 else 1)
    def g():
        head = (ctypes.c_long * 3)(); node = a + 64; ctypes.c_long.from_address(node).value = ctypes.addressof(head); head[0] = node; head[1] = 8; head[2] = 0
        syscall("set_robust_list", ctypes.addressof(head), 24); ctypes.c_uint.from_address(node + 8).value = os.getpid(); os.read(r, 1); time.sleep(.05); os.kill(os.getpid(), 9)
    s = time.monotonic(); child(g); need(os.waitpid(p, 0)[1] == 0 and time.monotonic() - s < 10, "the one who waited was not told")
    n = ctypes.c_uint.from_address(a + 128); n.value = 7
    for op, arg, now in ((0, 40, 40), (1, 2, 42), (2, 5, 47), (3, 8, 39), (4, 1, 38)): need(syscall("futex", a, 5, 1, ctypes.c_long(1), a + 128, op << 28 | arg << 12) == 0 and n.value == now, (op, n.value))
@test
def files_renamed_and_kept():
    d = tempfile.mkdtemp().encode(); a, b = d + b"/a", d + b"/b"; open(a, "w").write("A"); open(b, "w").write("B")
    need(syscall("renameat2", -100, a, -100, b, 1) == -errno.EEXIST); need(syscall("renameat2", -100, a, -100, b, 2) == 0)
    need(open(a).read() == "B" and open(b).read() == "A")
    f = open(a); os.rename(b, a); need(f.read() == "B" and os.fstat(f.fileno()).st_nlink == 0 and os.listdir(d) == [b"a"])
    fd = os.open(d, os.O_TMPFILE | os.O_RDWR, 0o600); os.write(fd, b"later"); need(C.linkat(-100, b"/proc/self/fd/%d" % fd, -100, d + b"/c", 0x400) == 0); need(open(d + b"/c").read() == "later")
@test
def files_passed_between_processes():
    a, b = socket.socketpair(); r, w = os.pipe()
    def f(): socket.send_fds(b, [b"take"], [w]); 
    need(child(f) == 0); os.close(w); m, fds, _, _ = socket.recv_fds(a, 10, 4); need(m == b"take" and len(fds) == 1)
    os.write(fds[0], b"through"); need(os.read(r, 10) == b"through"); os.close(fds[0]); need(os.read(r, 1) == b"")
@test
def nothing_lost_on_the_way():
    "what a pipe gives and the other end does not take, stays in the pipe"
    def splice(a, b, n, flags=0, x=None, y=None):
        r = C.splice(a, None if x is None else ctypes.byref(x), b, None if y is None else ctypes.byref(y), ctypes.c_size_t(n), flags)
        if r < 0: raise OSError(ctypes.get_errno(), "splice")
        return r
    data = os.urandom(3 << 20); r, w = os.pipe(); a, b = socket.socketpair(); a.setblocking(False); got = []
    refused(errno.EINVAL, os.sendfile, a.fileno(), r, None, 100); refused(errno.EINVAL, splice, a.fileno(), b.fileno(), 5); refused(errno.EINVAL, splice, r, w, 5)
    refused(errno.EAGAIN, splice, r, a.fileno(), 5, 2); refused(errno.EBADF, splice, w, a.fileno(), 5); refused(errno.ESPIPE, splice, r, a.fileno(), 5, 0, ctypes.c_long(1))
    # From a pipe into a socket that is often full, and back out into a small pipe.
    def feed(): [os.write(w, data[i:i + 50000]) for i in range(0, len(data), 50000)]; os.close(w)
    def pass_on():
        n = full = 0
        while True:
            try: k = splice(r, a.fileno(), 1 << 20)
            except BlockingIOError: full += 1; select.select([], [a], [], 20); continue
            if k == 0: break
            n += k
        a.shutdown(socket.SHUT_WR); got.append((n, full))
    x, y = os.pipe(); fcntl.fcntl(y, 1031, 8192)
    def small():
        while splice(b.fileno(), y, 1 << 20): time.sleep(.0002)
        os.close(y)
    t = [threading.Thread(target=f) for f in (feed, pass_on, small)]; [i.start() for i in t]; back = b""
    while p := os.read(x, 100000): back += p
    [i.join() for i in t]; need(got[0][0] == len(data) and got[0][1] > 0, got); need(back == data, (len(back), len(data)))
    # Files, at their own place and at another.
    f = os.memfd_create("f"); os.write(f, data[:200000]); r, w = os.pipe(); at, to = ctypes.c_long(1000), ctypes.c_long(150000)
    need(splice(f, w, 5000, 0, at) == 5000 and at.value == 6000); need(splice(r, f, 9000, 0, None, to) == 5000 and to.value == 155000); need(os.pread(f, 5000, 150000) == data[1000:6000])
    os.close(r); signal.signal(signal.SIGPIPE, signal.SIG_IGN); refused(errno.EPIPE, splice, f, w, 5, 0, at); signal.signal(signal.SIGPIPE, signal.SIG_DFL); [os.close(i) for i in (f, w, x)]
@test
def files_closed_in_a_range():
    def f():
        l = [os.dup(1) for _ in range(20)]; need(syscall("close_range", l[3], l[9], 0) == 0)
        for i, x in enumerate(l):
            try: os.fstat(x); need(not 3 <= i <= 9)
            except OSError: need(3 <= i <= 9)
    need(child(f) == 0)
@test
def processes_as_files():
    p = os.fork()
    if p == 0: time.sleep(0.05); os._exit(3)
    fd = os.pidfd_open(p); q = select.poll(); q.register(fd, select.POLLIN); need(q.poll(5) == [] and len(q.poll(5000)) == 1)
    i = os.waitid(os.P_PIDFD, fd, os.WEXITED); need(i.si_status == 3 and i.si_pid == p); os.close(fd)
@test
def orphans_and_groups():
    r, w = os.pipe()
    def f():
        if os.fork() == 0:
            while os.getppid() != 1 and os.path.exists(f"/proc/{os.getppid()}") and time.monotonic() < end: time.sleep(0.005)
            os.write(w, b"%d" % os.getppid()); os._exit(0)
    end = time.monotonic() + 1; need(child(f) == 0); need(int(os.read(r, 9)) >= 1)
    p = subprocess.Popen(["sh", "-c", "sleep 50 & sleep 50 & wait"], start_new_session=True); time.sleep(0.1)
    os.killpg(p.pid, signal.SIGTERM); need(p.wait(5) == -signal.SIGTERM)
@test
def stop_and_continue():
    p = subprocess.Popen(["sleep", "0.2"]); os.kill(p.pid, signal.SIGSTOP)
    need(os.WIFSTOPPED(os.waitpid(p.pid, os.WUNTRACED)[1])); os.kill(p.pid, signal.SIGCONT)
    need(os.WIFCONTINUED(os.waitpid(p.pid, os.WCONTINUED)[1]) and p.wait(5) == 0)
@test
def groups_without_a_shell():
    # A group that nobody outside can bring back: a stopped member is no reason to hang up when another one ends.
    def alone():
        os.setsid(); x = os.fork()
        if x == 0: os.kill(os.getpid(), signal.SIGSTOP); os._exit(0)
        os.waitpid(x, os.WUNTRACED); y = os.fork()
        if y == 0: os._exit(0)
        os.waitpid(y, 0); time.sleep(.01); need(os.waitpid(x, os.WNOHANG | os.WCONTINUED)[0] == 0, "brought back"); os.kill(x, signal.SIGKILL)
    need(child(alone) == 0); r, w = os.pipe()
    # Stopped by a key it does not get at all: nobody could bring it back.
    def keys():
        os.setsid()
        for s in (signal.SIGTSTP, signal.SIGTTIN, signal.SIGTTOU): os.kill(os.getpid(), s)
    need(child(keys) == 0)
    # And a stopped job whose shell ends hears of it.
    def shell():
        os.setsid(); x = os.fork()
        if x == 0:
            os.setpgid(0, 0); signal.signal(signal.SIGHUP, lambda *a: os.write(w, b"h")); signal.signal(signal.SIGCONT, lambda *a: os.write(w, b"c"))
            os.kill(os.getpid(), signal.SIGSTOP); time.sleep(.05); os._exit(0)
        os.waitpid(x, os.WUNTRACED)
    need(child(shell) == 0); os.close(w); got = b""
    while select.select([r], [], [], 3)[0] and (b := os.read(r, 9)): got += b
    os.close(r); need(sorted(got) == sorted(b"hc"), got)
@test
def folders_watched():
    d = tempfile.mkdtemp(); fd = C.inotify_init1(0o4000); need(C.inotify_add_watch(fd, d.encode(), 0xfff) > 0)
    open(d + "/new", "w").write("x"); os.rename(d + "/new", d + "/newer"); os.unlink(d + "/newer")
    b = os.read(fd, 4096); seen = []
    while b:
        _, mask, cookie, n = struct.unpack("iIII", b[:16]); seen.append((mask, b[16:16 + n].rstrip(b"\0"))); b = b[16 + n:]
    masks = [m for m, _ in seen]; need([m for m in masks if m not in (0x20,)] == [0x100, 2, 8, 0x40, 0x80, 0x200], seen)
@test
def waiting_with_edges():
    e = select.epoll(); a, b = socket.socketpair(); a.setblocking(False); e.register(a, select.EPOLLIN | select.EPOLLOUT | select.EPOLLET)
    need(e.poll(0) == [(a.fileno(), select.EPOLLOUT)] and e.poll(0) == []); b.send(b"1"); need(e.poll(1) == [(a.fileno(), 5)] and e.poll(0) == [])
    b.send(b"2"); need(e.poll(1)[0][1] & 1); b.close(); need(e.poll(1)[0][1] & select.EPOLLHUP)
@test
def watched_before_connected():
    # As nginx does it: the socket is watched first and connected then. What comes later must be heard of.
    d = tempfile.mkdtemp()
    for n, (family, kind) in enumerate([(socket.AF_INET, socket.SOCK_STREAM), (socket.AF_INET6, socket.SOCK_STREAM), (socket.AF_UNIX, socket.SOCK_STREAM), (socket.AF_UNIX, socket.SOCK_SEQPACKET)]):
        for blocking in False, True:
            l = socket.socket(family, kind); l.bind(f"{d}/{n}{blocking}" if family == socket.AF_UNIX else ("127.0.0.1" if family == socket.AF_INET else "::1", 0)); l.listen(); e = select.epoll()
            c = socket.socket(family, kind); c.setblocking(blocking); e.register(c, select.EPOLLIN | select.EPOLLOUT | select.EPOLLRDHUP | select.EPOLLET); c.connect_ex(l.getsockname()); s, _ = l.accept()
            need(e.poll(1) == [(c.fileno(), select.EPOLLOUT)] and e.poll(0) == [], (n, blocking)); s.send(b"1"); got = e.poll(1); need(got and got[0][1] & 1, (n, blocking, got))
            need(c.recv(9) == b"1" and e.poll(0) == []); t = threading.Timer(.05, s.send, [b"2"]); t.start(); got = e.poll(2); need(got and got[0][1] & 1, (n, blocking, got)); t.join(); need(c.recv(9) == b"2")
            s.close(); need(e.poll(1)[0][1] & select.EPOLLRDHUP); [x.close() for x in (e, c, l)]
@test
def terminals():
    import pty, tty, termios
    m, s = pty.openpty(); need(os.ttyname(s).startswith("/dev/pts/")); os.write(m, b"abc\x7fd\r"); need(os.read(s, 99) == b"abd\n")
    os.write(s, b"x\n"); got = b""
    while not got.endswith(b"x\r\n"): got += os.read(m, 99)
    need(got == b"abc\b \bd\r\nx\r\n", got)
    tty.setraw(s); os.write(m, b"\x03"); need(os.read(s, 9) == b"\x03")
    p, fd = pty.fork()
    if p == 0: signal.signal(signal.SIGWINCH, lambda *a: os._exit(5)); os.write(1, b"up"); time.sleep(10); os._exit(1)
    need(os.read(fd, 9) == b"up"); fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 9, 9, 0, 0)); need(os.WEXITSTATUS(os.waitpid(p, 0)[1]) == 5)
@test
def many_processes():
    l = [os.fork() or os._exit(i % 100) for i in range(300)]
    need(sorted(os.WEXITSTATUS(os.waitpid(p, 0)[1]) for p in l) == sorted(i % 100 for i in range(300)))
@test
def many_threads():
    n = 200; b = threading.Barrier(n + 1); l = [threading.Thread(target=b.wait) for _ in range(n)]
    for t in l: t.start()
    b.wait(); [t.join() for t in l]
@test
def holes_in_empty_files():
    f = os.memfd_create("x"); os.ftruncate(f, 1 << 45); os.pwrite(f, b"abc" * 4096, 1 << 30); C.fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_long, ctypes.c_long]
    need(C.fallocate(f, 3, (1 << 30) + 1, 1 << 44) == 0 and os.pread(f, 3, 1 << 30) == b"a\0\0" and os.pread(f, 2, (1 << 30) + 12286) == b"\0\0" and os.fstat(f).st_size == 1 << 45)
@test
def moved_while_in_use():
    # Another thread reads what is being moved, replaced and given back.
    n = 2048; a = new(n); [put(a + i * P, b"%04d" % i) for i in range(n)]; stop = []
    def look():
        while not stop: [bytes((ctypes.c_char * 4).from_address(b + i * P)) for i in range(0, n, 64)]
    b = new(n); t = threading.Thread(target=look); t.start()
    for _ in range(50): need(C.mmap(b, n * P, 3, PRIVATE | ANON | FIXED, -1, 0) == b and C.madvise(b, n * P, 4) == 0 and C.mprotect(b, n * P, 1) == 0 and C.mprotect(b, n * P, 3) == 0)
    stop.append(1); t.join()
    for _ in range(5):
        a = C.mremap(a, n * P, (n + 1) * P, 1, None); need(a not in (None, FAILED)); C.munmap(a + n * P, P)
    need(all(get(a + i * P, 4) == b"%04d" % i for i in range(n)))
    pid = os.fork()
    if pid == 0: os._exit(0 if all(get(a + i * P, 4) == b"%04d" % i for i in range(n)) else 1)
    need(os.waitpid(pid, 0)[1] == 0)
@test
def files_too_large():
    with tempfile.TemporaryDirectory() as d:
        def f():
            signal.signal(signal.SIGXFSZ, signal.SIG_IGN); resource.setrlimit(resource.RLIMIT_FSIZE, (1000, 1000)); f = os.open(d + "/x", os.O_RDWR | os.O_CREAT)
            need(os.write(f, b"a" * 600) == 600 and os.writev(f, [b"b" * 300, b"c" * 300]) == 400 and os.pread(f, 9999, 0) == b"a" * 600 + b"b" * 300 + b"c" * 100)
            for g in (lambda: os.write(f, b"d"), lambda: os.ftruncate(f, 1001), lambda: os.truncate(d + "/x", 1001), lambda: os.posix_fallocate(f, 0, 2000), lambda: os.write(os.open(d + "/x", os.O_WRONLY | os.O_APPEND), b"d")): refused(errno.EFBIG, g)
            os.ftruncate(f, 10); need(os.fstat(f).st_size == 10); signal.signal(signal.SIGXFSZ, signal.SIG_DFL); os.ftruncate(f, 1001)
        need(child(f) == signal.SIGXFSZ)
@test
def moving_needs_rights():
    with tempfile.TemporaryDirectory() as d:
        os.chmod(d, 0o755); os.mkdir(d + "/s"); os.chmod(d + "/s", 0o1777); os.mkdir(d + "/mine"); os.chown(d + "/mine", 1000, 1000); open(d + "/s/theirs", "w"); open(d + "/s/other", "w"); os.mkdir(d + "/mine/fixed", 0o500); os.chown(d + "/mine/fixed", 1000, 1000)
        def f():
            os.setgid(1000); os.setuid(1000); open(d + "/s/mine", "w"); os.mkdir(d + "/mine/a")
            for a, b in (("/s/theirs", "/s/x"), ("/s/theirs", "/mine/x"), ("/s/mine", "/s/theirs")): refused(errno.EPERM, os.rename, d + a, d + b)
            refused(errno.EACCES, os.rename, d + "/mine/fixed", d + "/mine/a/fixed"); os.rename(d + "/mine/fixed", d + "/mine/still-fixed"); os.rename(d + "/s/mine", d + "/s/mine2"); os.rename(d + "/s/mine2", d + "/mine/m")
        need(child(f) == 0)
@test
def names_of_scripts():
    with tempfile.TemporaryDirectory() as d:
        f = d + "/a-script"; open(f, "w").write("#!/bin/sh\ncat /proc/$$/comm; readlink /proc/$$/exe; tr '\\0' ' ' < /proc/$$/cmdline\n"); os.chmod(f, 0o755)
        r = subprocess.run([f, "x"], capture_output=True, text=True).stdout.split("\n"); need(r[0] == "a-script" and r[1] == os.path.realpath("/bin/sh") and r[2] == f"/bin/sh {f} x ", r)
@test
def what_proc_tells():
    s = dict(l.split(":", 1) for l in open("/proc/self/status")); need(int(s["Pid"]) == os.getpid() and int(s["VmRSS"].split()[0]) > 1000)
    need(os.readlink("/proc/self/exe") == os.path.realpath(sys.executable) and b"calls.py" in open("/proc/self/cmdline", "rb").read())
    a = new(5, prot=R); need(any(l.startswith("%x-" % a) or int(l.split("-")[0], 16) <= a < int(l.split("-")[1].split()[0], 16) for l in open("/proc/self/maps")))
    need(int(open("/proc/meminfo").readline().split()[1]) > 100000 and len(open("/proc/self/stat").read().rsplit(")")[1].split()) == 50)

only = sys.argv[1:]; bad = 0
for f in TESTS:
    if only and f.__name__ not in only: continue
    sys.stdout.flush(); t = time.monotonic()
    try: signal.alarm(100); f(); signal.alarm(0); print("ok   %-34s %4.0f ms" % (f.__name__, (time.monotonic() - t) * 1000))
    except Exception as e: bad += 1; print("FAIL", f.__name__); traceback.print_exc(file=sys.stdout)
print("CALLS PASS" if not bad else f"CALLS FAIL {bad}"); sys.exit(bool(bad))
