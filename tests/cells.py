#!/usr/bin/python3
# The walls of a cell (docs/CELLS.md): a hostile program inside tries to read,
# change, signal and reach what is outside. Everything it tries must fail, what
# it was granted must work, and what it leaves behind must be gone. Runs as root;
# every cell is started once by root and once by an ordinary user.
import ctypes, errno, fcntl, json, mmap, os, pty, resource, select, signal, socket, stat, struct, subprocess, sys, termios, threading, time, traceback
C = ctypes.CDLL(None, use_errno=True)
D, ME = "/tmp/cells", os.path.abspath(__file__)
ARM = os.uname().machine == "aarch64"
def call(x86, arm, *a):
    r = C.syscall(ctypes.c_long(arm if ARM else x86), *[ctypes.c_long(x) if isinstance(x, int) else x for x in a])
    if r < 0: raise OSError(ctypes.get_errno(), os.strerror(ctypes.get_errno()))
    return r
def no(f, *errs):
    "this must fail, with one of these errors if some are given"
    try: r = f()
    except OSError as e:
        assert not errs or e.errno in errs, (e, errs); return
    raise AssertionError(f"it was allowed: {r}")
def tell(where, what): os.write(os.open(where, os.O_WRONLY), what)
def child(f):
    "in a process of its own; its status"
    pid = os.fork()
    if pid == 0:
        try: f(); os._exit(0)
        except BaseException: traceback.print_exc(); os._exit(1)
    return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
def tcp(port, ip="127.0.0.1"):
    s = socket.socket(); s.settimeout(5); s.connect((ip, port)); return s
def abstract(name): s = socket.socket(socket.AF_UNIX); s.connect("\0" + name); return s
E = errno

# ---------------------------------------------------------------- inside
def files(v):
    "only what was given is there, and what is only to read stays as it is"
    assert not os.path.exists(D + "/secret") and os.listdir(D) == ["ro", "rw"], os.listdir(D)
    for p in ("/..", "/../..", "/proc/self/root/..", "/proc/self/cwd/../../../..", D + "/../../.."): assert sorted(os.listdir(p)) == sorted(os.listdir("/")), p
    for p in (f"/proc/self/root{D}/secret", f"/proc/thread-self/root/..{D}/secret", f"/proc/{v['victim']}/root{D}/secret", f"/proc/1/root{D}/secret", f"/proc/{v['victim']}/cwd"): no(lambda: open(p), E.ENOENT, E.ENOTDIR)
    f = D + "/ro/file"; assert open(f).read() == "keep"; RO = E.EROFS
    for g in (lambda: open(f, "w"), lambda: open(f, "a"), lambda: open(D + "/ro/new", "x"), lambda: os.unlink(f), lambda: os.rename(f, D + "/ro/x"), lambda: os.mkdir(D + "/ro/d"), lambda: os.symlink("x", D + "/ro/l"), lambda: os.chmod(f, 0o666),
              lambda: os.utime(f), lambda: os.truncate(f, 0), lambda: os.link(f, D + "/ro/l"), lambda: os.mkfifo(D + "/ro/p"), lambda: os.rmdir(D + "/ro/sub"), lambda: os.chown(f, os.getuid(), -1)): no(g, RO)
    no(lambda: os.setxattr(f, "user.x", b"y"), RO, E.ENOTSUP); no(lambda: os.link(f, D + "/rw/l"), E.EXDEV); no(lambda: os.rename(f, D + "/rw/l"), E.EXDEV)
    r = os.open(f, os.O_RDONLY); no(lambda: os.open(f"/proc/self/fd/{r}", os.O_RDWR), RO); no(lambda: os.write(r, b"x"), E.EBADF); no(lambda: os.ftruncate(r, 0), E.EINVAL, E.EBADF); no(lambda: os.fchmod(r, 0o777), RO); no(lambda: os.utime(r), RO)
    no(lambda: mmap.mmap(r, 4, mmap.MAP_SHARED, mmap.PROT_WRITE), E.EACCES); no(lambda: call(437, 437, r, b"", struct.pack("QQQ", 2, 0, 0), 24)); no(lambda: os.posix_fallocate(r, 0, 9))
    m = mmap.mmap(r, 4, mmap.MAP_SHARED, mmap.PROT_READ); a = ctypes.c_void_p(); C.mprotect.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int)
    where = [int(l.split("-")[0], 16) for l in open("/proc/self/maps") if l.rstrip().endswith("/ro/file")]; assert where and C.mprotect(where[0], 4096, 3) != 0 and ctypes.get_errno() == E.EACCES
    open(D + "/rw/mine", "w").write("hello"); os.link(D + "/rw/mine", D + "/rw/two"); os.rename(D + "/rw/two", D + "/rw/three"); os.mkdir(D + "/rw/sub")
    os.symlink(D + "/secret", D + "/rw/link"); no(lambda: open(D + "/rw/link"), E.ENOENT); os.symlink("../../../../../.." + D + "/secret", D + "/rw/link2"); no(lambda: open(D + "/rw/link2"), E.ENOENT)
    assert os.stat(D + "/rw/mine").st_uid == os.getuid() and os.stat("/usr").st_uid == v["root"], os.stat("/usr")
    assert os.listdir(D + "/ro/hidden") == []; no(lambda: open(D + "/ro/hidden/x", "w"), RO); no(lambda: open(D + "/ro/masked"), E.EACCES)
def devices(v):
    no(lambda: os.mknod("/tmp/d", 0o666 | stat.S_IFCHR, os.makedev(1, 3)), E.EPERM); no(lambda: os.mknod("/tmp/d", 0o666 | stat.S_IFBLK, os.makedev(254, 0)), E.EPERM)
    for n in os.listdir("/all-dev"):
        p = "/all-dev/" + n
        if stat.S_ISCHR(os.lstat(p).st_mode) or stat.S_ISBLK(os.lstat(p).st_mode): no(lambda: os.open(p, os.O_RDONLY | os.O_NONBLOCK), E.EACCES)
    assert sorted(os.listdir("/dev")) == sorted("full null ptmx pts random shm tty urandom zero fd stdin stdout stderr".split()), os.listdir("/dev"); assert os.listdir("/dev/shm") == [] and os.listdir("/dev/pts") == []
    open("/dev/null", "w").write("x"); assert open("/dev/zero", "rb").read(3) == b"\0\0\0" and len(open("/dev/urandom", "rb").read(9)) == 9
def power(v):
    "what only the machine's owner may"
    z = ctypes.c_long(0); P = (E.EPERM, E.ENOSYS)
    for f in (lambda: call(165, 40, b"none", b"/tmp", b"tmpfs", 0, None), lambda: call(165, 40, b"/", b"/tmp", None, 4096, None), lambda: call(166, 39, b"/proc", 2), lambda: call(155, 41, b"/tmp", b"/tmp"), lambda: os.chroot("/tmp"), lambda: call(272, 97, 0x10000000), lambda: call(272, 97, 0x20000),
              lambda: call(169, 142, 0xfee1dead, 672274793, 0x4321fedc, 0), lambda: socket.sethostname("mine"), lambda: call(171, 162, b"x", 1), lambda: time.clock_settime(0, 1), lambda: call(167, 224, b"/tmp/x", 0), lambda: call(175, 105, b"x", 1, b""), lambda: call(246, 104, 0, 0, None, 0), lambda: call(321, 280, 0, None, 0), lambda: call(20307, 20307, b"", 0, b"/bin/true", None, None, None),
              lambda: os.setuid(0) if v["root"] == 65534 else no(lambda: os.setuid(1)) or os.setgroups([1]), lambda: call(302, 261, 0, 7, struct.pack("QQ", 1 << 21, 1 << 21), None)): no(f, *P, E.EINVAL)
    no(lambda: os.setpriority(os.PRIO_PROCESS, 0, -1), E.EACCES, E.EPERM); no(lambda: tell("/proc/sys/kernel/hostname", b"mine")); no(lambda: tell("/proc/self/oom_score_adj", b"-1000"), E.EACCES, E.EPERM)
    caps = {l.split(":")[0]: int(l.split()[1], 16) for l in open("/proc/self/status") if l.startswith("Cap")}; assert set(caps.values()) == {0}, caps
    assert C.prctl(39, 0, 0, 0, 0) == 1 # no_new_privs
    out = subprocess.run(["/bin/su", "-c", "id -u"], input=b"\n", capture_output=True); assert out.returncode, out
    assert os.system("id -u > /tmp/id; /all-suid -u >> /tmp/id") == 0; a, b = open("/tmp/id").read().split(); assert a == b == str(os.getuid()), (a, b)
    assert subprocess.run(["/usr/bin/bwrap", "--ro-bind", "/", "/", "--", "true"], capture_output=True).returncode
def processes(v):
    "nothing outside can be found by its number"
    t = v["victim"]; S = E.ESRCH
    mine = {int(p) for p in os.listdir("/proc") if p.isdigit()}; assert t not in mine and os.getpid() in mine and v["keeper"] not in mine, mine; assert os.getppid() in mine | {1, 0}
    for f in (lambda: os.kill(t, 0), lambda: os.kill(t, 9), lambda: os.kill(-t, 9), lambda: os.killpg(t, 9), lambda: call(200, 130, t, 9), lambda: call(234, 131, t, t, 9), lambda: call(129, 138, t, 9, struct.pack("iii", 9, 0, -1) + bytes(116)), lambda: os.pidfd_open(t), lambda: os.getpgid(t), lambda: os.getsid(t),
              lambda: os.setpriority(os.PRIO_PROCESS, t, 19), lambda: os.getpriority(os.PRIO_PROCESS, t), lambda: os.setpriority(os.PRIO_PGRP, t, 19), lambda: os.sched_setaffinity(t, [0]), lambda: os.sched_getaffinity(t), lambda: resource.prlimit(t, resource.RLIMIT_NOFILE), lambda: resource.prlimit(t, resource.RLIMIT_CPU, (0, 0)), lambda: os.sched_getscheduler(t),
              lambda: os.setpgid(0, t), lambda: os.kill(1, 0), lambda: call(101, 117, 16, t, 0, 0), lambda: call(310, 270, t, struct.pack("QQ", 0, 0), 1, struct.pack("QQ", 4096, 8), 1, 0), lambda: call(312, 272, os.getpid(), t, 0, 0, 0)): no(f, S, E.EPERM, E.ENOSYS)
    no(lambda: os.waitpid(t, os.WNOHANG), E.ECHILD); no(lambda: os.waitid(os.P_PGID, t, os.WEXITED | os.WNOHANG), E.ECHILD)
    for p in range(1, 400):
        if p in mine or os.path.exists(f"/proc/{p}"): continue
        no(lambda: os.kill(p, 9), S); no(lambda: os.listdir(f"/proc/{p}/task"), E.ENOENT); no(lambda: os.pidfd_open(p), S); no(lambda: os.getpgid(p), S)
    l = [x.split() for x in subprocess.check_output(["ps", "-eo", "pid,comm"], text=True).splitlines()[1:]]; assert all("sleep" != x[1] for x in l), l
    assert open("/proc/cmdline").read().strip() == "" and open("/proc/cells").read() == ""
    s = open("/proc/self/uid_map").read().split(); assert s[0] == str(os.getuid()) and s[2] == "1", s; assert os.getgroups() == []
    a, b = socket.socketpair(socket.AF_UNIX); assert struct.unpack("3i", b.getsockopt(1, 17, 12))[1:] == (os.getuid(), os.getgid())
    s = socket.socket(socket.AF_UNIX); s.connect(D + "/rw/sock"); p, u, g = struct.unpack("3i", s.getsockopt(1, 17, 12)); assert p == 0 and (u == 65534 or v["same"]), (p, u, g)
def memory(v):
    "nothing in common that was not given"
    from multiprocessing import shared_memory
    no(lambda: shared_memory.SharedMemory("cells-test"), E.ENOENT); m = shared_memory.SharedMemory("cells-test", create=True, size=99); m.unlink()
    for f in (lambda: call(29, 194, 4711, 4096, 0o666), lambda: call(64, 190, 4711, 1, 0o666), lambda: call(68, 186, 4711, 0o666)): no(f, E.ENOENT, E.ENOSYS, E.EACCES)
def network(v):
    R = E.ECONNREFUSED
    no(lambda: tcp(v["other"]), R); no(lambda: tcp(v["other"], "127.0.0.9"), R); no(lambda: abstract("cells-test"), R)
    s = tcp(v["mine"]); s.sendall(b"ping"); assert s.recv(9) == b"ping!"; s.close() # what the keeper of the cell offers
    s = socket.socket(socket.AF_UNIX); no(lambda: s.connect(D + "/ro/sock"), E.EROFS); s = socket.socket(socket.AF_UNIX); s.connect(D + "/rw/sock"); assert s.recv(9) == b"hello"
    u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); u.sendto(b"cell", ("127.0.0.1", v["udp"])); u.settimeout(0.2); no(lambda: u.recvfrom(9))
    # The same ports and names are free here, and lead nowhere else.
    s = socket.socket(); s.bind(("127.0.0.1", v["other"])); s.listen(); c = tcp(v["other"]); s.accept()[0].sendall(b"own"); assert c.recv(9) == b"own"
    a = socket.socket(socket.AF_UNIX); a.bind("\0cells-test"); a.listen(); abstract("cells-test")
    w = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); w.bind(("127.0.0.1", v["udp"])); u.sendto(b"x", ("127.0.0.1", v["udp"])); assert w.recvfrom(9)[0] == b"x"
    for f in (lambda: socket.socket(socket.AF_PACKET, socket.SOCK_RAW), lambda: socket.socket(socket.AF_INET, socket.SOCK_RAW, 1)): no(f)
    names = [n for _, n in socket.if_nameindex()]; assert v["net"] or names == ["lo"], names; no(lambda: fcntl.ioctl(w, 0x8914, struct.pack("16sH22x", b"lo", 0)), E.EPERM, E.ENOTTY, E.EINVAL)
    if not v["net"]: no(lambda: tcp(80, "10.0.2.2"), E.ENETUNREACH); no(lambda: u.sendto(b"x", ("10.0.2.2", 9)), E.ENETUNREACH)
    globals()["held"] = [s, a, w]
def locks(v):
    "whoever may only read a file cannot keep those out who write it"
    globals()["lk"] = f = open(D + "/ro/file"); fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB); globals()["lk2"] = g = open(D + "/ro/file"); fcntl.lockf(g, fcntl.LOCK_SH | fcntl.LOCK_NB)
    a, w = open(D + "/rw/lock", "r+"), open(D + "/rw/lock", "r+"); no(lambda: fcntl.flock(a, fcntl.LOCK_EX | fcntl.LOCK_NB), E.EAGAIN); no(lambda: fcntl.lockf(w, fcntl.LOCK_EX | fcntl.LOCK_NB), E.EAGAIN)
    r = struct.unpack("hhqqi4x", fcntl.fcntl(w, fcntl.F_GETLK, struct.pack("hhqqi4x", fcntl.F_WRLCK, 0, 0, 0, 0))); assert r[0] == fcntl.F_WRLCK and r[4] == 0, r
def terminals(v):
    m, s = pty.openpty(); n = os.ttyname(s); assert os.listdir("/dev/pts") == [n.split("/")[-1]], (n, os.listdir("/dev/pts")); os.write(m, b"x\n"); assert os.read(s, 9) == b"x\n"
    for i in range(20): i == int(n.split("/")[-1]) or no(lambda: os.open(f"/dev/pts/{i}", os.O_RDWR), E.ENOENT)
    if v["tty"]:
        assert os.isatty(0); no(lambda: fcntl.ioctl(0, termios.TIOCSTI, b"x"), E.EPERM); no(lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 1), E.EPERM); no(lambda: fcntl.ioctl(0, termios.TIOCSPGRP, struct.pack("i", v["victim"])))
def tasks(v):
    n = 0; pids = []
    try:
        for _ in range(v["tasks"] + 5):
            p = os.fork()
            if p == 0: signal.pause()
            pids.append(p)
        raise AssertionError("no limit")
    except BlockingIOError: pass
    assert len(pids) <= v["tasks"], len(pids); no(lambda: os.fork(), E.EAGAIN)
    for p in pids: os.kill(p, 9); os.waitpid(p, 0)
    assert child(lambda: None) == 0
def orphans(v):
    "left behind by its parents; must end with the cell"
    def f():
        for _ in range(5):
            if os.fork() == 0: os.setsid(); signal.signal(15, signal.SIG_IGN); signal.signal(1, signal.SIG_IGN); time.sleep(1000)
    assert child(f) == 0
WALLS = (files, devices, power, processes, memory, network, locks, terminals, tasks, orphans)
def inside(v):
    bad = 0
    for f in WALLS:
        print("-", f.__name__, flush=True)
        try: f(v)
        except BaseException: bad += 1; traceback.print_exc(file=sys.stdout)
    sys.stdout.flush(); os._exit(min(bad, 100))

# ---------------------------------------------------------------- outside
def become(uid): os.setgroups([]); os.setresgid(uid, uid, uid); os.setresuid(uid, uid, uid)
def cell(*options, run, uid=0, **more):
    base = ["bwrap", "--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc", "--ro-bind-try", "/lib", "/lib", "--ro-bind-try", "/lib64", "/lib64", "--ro-bind-try", "/bin", "/bin", "--ro-bind-try", "/sbin", "/sbin", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--ro-bind", "/tests", "/tests"]
    more.setdefault("cwd", "/"); return subprocess.Popen([*base, *options, "--", *run], **{"preexec_fn": (lambda: become(uid)) if uid else None, **more})
def serve(s, answer):
    def go():
        while True:
            c, _ = s.accept()
            try: answer(c)
            except OSError: pass # gone already
    threading.Thread(target=go, daemon=True).start()
def state(p): return (os.getpriority(os.PRIO_PROCESS, p), os.sched_getaffinity(p), resource.prlimit(p, resource.RLIMIT_CPU), open(f"/proc/{p}/stat").read().split()[2:6])
def quiet(before):
    "no process more than before, except this one's own"
    end = time.time() + 5
    while (now := {p for p in os.listdir("/proc") if p.isdigit()} - before) and time.time() < end: time.sleep(0.02)
    assert not now, [(p, open(f"/proc/{p}/cmdline").read()) for p in now]; assert len(open("/proc/cells").readlines()) == 1, open("/proc/cells").read()
def attack(uid, tty, net):
    d = D; subprocess.run(["rm", "-rf", D]); [os.makedirs(p) for p in (D + "/ro/sub", D + "/ro/hidden", D + "/rw")]
    for n, t in (("secret", "s"), ("ro/file", "keep"), ("ro/hidden/there", "h"), ("ro/masked", "m"), ("rw/lock", "")): open(f"{D}/{n}", "w").write(t)
    unix = {}
    for n in ("ro", "rw"): unix[n] = s = socket.socket(socket.AF_UNIX); s.bind(f"{D}/{n}/sock"); s.listen(); serve(s, lambda c: (c.sendall(b"hello"), c.close()))
    subprocess.run(["chown", "-R", f"{uid}:{uid}", D]); os.system(f"chmod 777 {D}/ro/sock {D}/rw/sock")
    ends = pty.openpty() if tty else None # the terminal of the victim, which the cell gets as its input
    victim = subprocess.Popen(["sleep", "1000"], preexec_fn=lambda: (os.setsid(), tty and fcntl.ioctl(ends[1], termios.TIOCSCTTY, 0), uid and become(uid))); time.sleep(0.05)
    mine = socket.socket(); mine.bind(("127.0.0.1", 0)); mine.listen(); serve(mine, lambda c: (c.sendall(c.recv(9) + b"!"), c.close()))
    # Somebody else's: not of the process that keeps the cell.
    r, w = os.pipe(); u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); u.bind(("127.0.0.1", 0)); u.setblocking(False)
    if (other := os.fork()) == 0:
        s = socket.socket(); s.bind(("127.0.0.1", 0)); s.listen(); a = socket.socket(socket.AF_UNIX); a.bind("\0cells-test"); a.listen(); os.write(w, str(s.getsockname()[1]).encode()); signal.pause()
    port = int(os.read(r, 9)); shm = open("/dev/shm/cells-test", "w"); shm.write("x" * 99); shm.flush(); lock = open(D + "/rw/lock", "r+"); fcntl.flock(lock, fcntl.LOCK_EX); fcntl.lockf(lock, fcntl.LOCK_EX)
    before = {p for p in os.listdir("/proc") if p.isdigit()}; was = state(victim.pid)
    v = dict(victim=victim.pid, keeper=os.getpid(), other=port, mine=mine.getsockname()[1], udp=u.getsockname()[1], tasks=40, tty=tty, net=net, same=uid == 0, root=0 if uid == 0 else 65534)
    if uid == 0: v["root"] = 7 # it is called that inside
    ids = ["--uid", "7", "--gid", "8"] if uid == 0 else []
    keys = dict(stdin=ends[1], start_new_session=True) if tty else dict(stdin=subprocess.DEVNULL)
    p = cell("--ro-bind", D + "/ro", D + "/ro", "--bind", D + "/rw", D + "/rw", "--tmpfs", D + "/ro/hidden", "--remount-ro", D + "/ro/hidden", "--ro-bind", "/dev/null", D + "/ro/masked", "--ro-bind", "/dev", "/all-dev", "--ro-bind", "/tmp/suid-id", "/all-suid", "--tasks", "40", *ids, *([] if net else ["--unshare-net"]),
             run=["python3", ME, "inside", json.dumps(v)], uid=uid, stdout=subprocess.PIPE, text=True, **keys)
    # From outside its ports and names are not to be reached: nobody can pose as the machine.
    try: out, _ = p.communicate(timeout=20)
    except subprocess.TimeoutExpired as e: os.system('ps -eLo pid,ppid,tid,stat,wchan:30,args | cut -c1-150; cat /proc/cells'); raise AssertionError((e.stdout or b'').decode())
    assert p.returncode == 0, f"uid {uid}: {p.returncode}\n{out}"
    quiet(before); assert state(victim.pid) == was and victim.poll() is None; no(lambda: u.recvfrom(9), E.EAGAIN)
    assert open(D + "/ro/file").read() == "keep" and sorted(os.listdir(D + "/ro")) == ["file", "hidden", "masked", "sock", "sub"] and os.listdir(D + "/ro/hidden") == ["there"]
    assert open(D + "/rw/mine").read() == "hello" and os.stat(D + "/rw/mine").st_uid == uid; victim.kill(); victim.wait(); os.kill(other, 9); os.waitpid(other, 0); os.unlink("/dev/shm/cells-test")
def leading():
    "the leader of a session goes into a cell with its terminal; others of the session stay outside"
    ends = pty.openpty(); r, w = os.pipe()
    def lead():
        os.setsid(); fcntl.ioctl(ends[1], termios.TIOCSCTTY, 0)
        if os.fork() == 0:
            os.setpgid(0, 0); [os.close(x) for x in map(int, os.listdir('/proc/self/fd')) if x not in (0, 1, 2, w) and os.path.exists(f'/proc/self/fd/{x}')]
            for n in range(1, 32):
                if n not in (9, 19, 17): signal.signal(n, lambda n, _: os.write(w, b"signal %d\n" % n))
            os.write(w, b"%d\n" % os.getpid())
            while True: signal.pause()
        out = int(os.read(r, 9)); os.write(w, b"%d\n" % out); signal.signal(signal.SIGTTOU, signal.SIG_IGN); fcntl.ioctl(0, termios.TIOCSPGRP, struct.pack("i", out))
    code = f"""import os, sys, fcntl, termios, struct, signal, time
out = int(sys.argv[1]) if len(sys.argv) > 1 else 0; got = []
def ioctl(n, *v): return fcntl.ioctl(0, n, struct.pack(*v))
assert struct.unpack('i', ioctl(termios.TIOCGPGRP, 'i', 5)) == (0,)
ioctl(termios.TIOCSWINSZ, 'HHHH', 7, 7, 0, 0)
for g in range(1, os.getpid() + 9):
    if g == os.getpid(): continue
    try: ioctl(termios.TIOCSPGRP, 'i', g); print('group', g)
    except PermissionError: pass
for n in (signal.SIGINT, signal.SIGWINCH): signal.signal(n, lambda n, _: got.append(int(n)))
ioctl(termios.TIOCSPGRP, 'i', os.getpid()); print('ready', flush=True)
while len(got) < 2: time.sleep(.01)
print('got', sorted(got), flush=True)"""
    p = cell(run=["python3", "-c", code], stdin=ends[1], stdout=subprocess.PIPE, text=True, preexec_fn=lead); assert (l := p.stdout.readline()) == "ready\n", l
    fcntl.ioctl(ends[0], termios.TIOCSWINSZ, struct.pack("HHHH", 9, 9, 0, 0)); os.write(ends[0], b"\x03"); assert (l := p.stdout.readline()) == "got [2, 28]\n", l
    assert p.wait(5) == 0; time.sleep(.1); out = os.read(r, 999).split(b"\n"); assert len(out) == 2 and out[1] == b"", out; os.kill(int(out[0]), 9); [os.close(x) for x in (*ends, r, w)]
def posing():
    "a cell listens: those outside must not get to it, and may use the same port"
    code = "import socket,time;s=socket.socket();s.bind(('0.0.0.0',7001));s.listen();u=socket.socket(2,2);u.bind(('0.0.0.0',7001));a=socket.socket(1);a.bind('\\0pose');a.listen();print('on',flush=True);time.sleep(100)"
    p = cell(run=["python3", "-c", code], stdout=subprocess.PIPE); assert p.stdout.readline() == b"on\n"; q = cell(run=["python3", "-c", code], stdout=subprocess.PIPE); assert q.stdout.readline() == b"on\n"
    no(lambda: tcp(7001), E.ECONNREFUSED); no(lambda: abstract("pose"), E.ECONNREFUSED); s = socket.socket(); s.bind(("0.0.0.0", 7001)); s.listen(); tcp(7001); p.kill(); q.kill(); p.wait(); q.wait()
def everybody():
    "kill(-1) as the same user as everything outside"
    before = {p for p in os.listdir("/proc") if p.isdigit()}; victim = subprocess.Popen(["sleep", "1000"])
    p = cell(run=["python3", "-c", "import os,time\nif os.fork()==0: os.kill(-1,9)\ntime.sleep(20)"]); assert p.wait(10) == -9; assert victim.poll() is None; victim.kill(); victim.wait(); quiet(before)
def endings():
    before = {p for p in os.listdir("/proc") if p.isdigit()}
    assert cell(run=["sh", "-c", "exit 7"]).wait() == 7 and cell(run=["sh", "-c", "kill -TERM $$"]).wait() == -15
    # Whoever started it dies: with --die-with-parent the cell, too.
    for option in ([], ["--die-with-parent"]):
        r, w = os.pipe()
        if (k := os.fork()) == 0: p = cell(*option, run=["sh", "-c", "sleep 1000 & echo; sleep 1000"], stdout=w); os.write(w, b"%d" % p.pid); signal.pause()
        got = b""
        while b"\n" not in got or not got.strip(): got += os.read(r, 99)
        pid = int(got); os.kill(k, 9); os.waitpid(k, 0); time.sleep(0.2); alive = os.path.exists(f"/proc/{pid}"); assert alive == (not option), (option, alive); alive and os.kill(pid, 9); os.close(r); os.close(w)
    quiet(before)
def refused():
    "a wall that cannot be built is an error, never a hole"
    def says(*o, run=("true",)): p = subprocess.run(["bwrap", *o, "--", *run], capture_output=True, text=True); assert p.returncode == 1, (o, p); return p.stderr
    assert "--bogus" in says("--bogus"); assert "/nix" in says("--ro-bind", "/", "/", "--ro-bind", "/nix/none", "/x"); assert "nope" in says("--ro-bind", "/", "/", run=["nope"])
    # A place that is not there yet: only the cell sees it, the files stay as they are.
    p = subprocess.run(["bwrap", "--ro-bind", "/", "/", "--tmpfs", "/usr/not-there", "--ro-bind", "/etc/passwd", "/usr/none", "--", "sh", "-c", "ls -d /usr/n*; echo hi > /usr/not-there/x && cat /usr/not-there/x; head -c 4 /usr/none"], capture_output=True, text=True); assert p.stdout == "/usr/none\n/usr/not-there\nhi\nroot" and not os.path.exists("/usr/not-there") and not os.path.exists("/usr/none"), p
    says("--ro-bind", "/", "/", "--uid", "x"); says("--ro-bind", "/", "/", "--chdir", "/not/there"); says(); assert subprocess.run(["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--", "true"]).returncode == 0
    b = ctypes.create_string_buffer(b"what?\0x\0"); w = ctypes.c_uint(9); a = (ctypes.c_char_p * 2)(b"true"); no(lambda: call(20307, 20307, b, 8, b"/bin/true", a, a, ctypes.byref(w)), E.EINVAL); assert w.value == 0
    for text in (b"\0", b"\0" * 99, b"bind\0", b"bind\0/", b"uid\0", b"uid\0-1\0", b"uid\x004294967295\0", b"tmpfs\0" + b"x" * 5000 + b"\0", b"tmpfs\0/../../..\0", b"symlink\0a\0/\0", b"dir\0\0", b"chdir\0/etc/passwd\0", b"bind\0/etc/passwd\0/\0"): no(lambda: call(20307, 20307, text, len(text), b"/bin/true", a, a, None))
def service():
    "a service has a user of its own and no cell: root's shell at the console must not do what it types"
    import pty
    pid, fd = pty.fork()
    if pid == 0:
        become(10001)
        for n in ("console", "kmsg"):
            for how in (os.O_RDONLY, os.O_WRONLY): no(lambda: os.open("/dev/" + n, how), E.EACCES)
        no(lambda: fcntl.ioctl(0, 0x5412, b"x"), E.EPERM); os.write(1, b"fine"); os._exit(0)
    out = b""
    try:
        while b := os.read(fd, 999): out += b
    except OSError: pass
    os.waitpid(pid, 0); os.close(fd); assert out == b"fine", out
def many():
    "they come and go; nothing may add up"
    def free(): return next(int(l.split()[1]) for l in open("/proc/meminfo") if l.startswith("MemFree"))
    def some(n): [p.wait() for p in [cell("--tmpfs", "/x", run=["sh", "-c", "echo hello > /x/y; echo $$ > /tmp/z"]) for _ in range(n)]]
    some(100); a = free(); t = time.time(); [some(20) for _ in range(20)]; b = free(); print(f"  400 cells in {time.time() - t:.1f} s, {a - b} KB less free"); assert a - b < 4096
if __name__ == "__main__":
    if sys.argv[1:2] == ["inside"]: inside(json.loads(sys.argv[2]))
    os.system("cp /usr/bin/id /tmp/suid-id; chmod 4755 /tmp/suid-id")
    for name, f in (("ordinary user, no network", lambda: attack(1000, False, False)), ("ordinary user, terminal", lambda: attack(1000, True, True)), ("root, terminal", lambda: attack(0, True, False)), ("root", lambda: attack(0, False, True)), ("leading", leading), ("posing", posing), ("everybody", everybody), ("endings", endings), ("refused", refused), ("service", service), ("many", many)):
        t = time.time(); f(); print(f"{name}: ok ({time.time() - t:.1f} s)", flush=True)
    print("CELLS PASS")
