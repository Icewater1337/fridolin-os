#!/usr/bin/python3
# What a cell may take (docs/CELLS.md): greedy programs try to use up memory in
# every way there is, processes, ports, the processors, the disk. The cell's own
# programs may suffer; those outside must go on as if nothing was, and all of it
# must come back in the end. Runs as root. usage: greedy.py [NAME...]
import ctypes, errno, mmap, os, resource, select, signal, socket, struct, subprocess, sys, threading, time, traceback
C = ctypes.CDLL(None, use_errno=True); ME = os.path.abspath(__file__); MB = 1 << 20
def keep(f, n=1 << 30):
    "as many as there are"
    l = []
    try:
        for _ in range(n): l.append(f())
    except OSError: pass
    return l
def nofile(): _, h = resource.getrlimit(resource.RLIMIT_NOFILE); resource.setrlimit(resource.RLIMIT_NOFILE, (h, h))
def procs(f, n=200):
    "in many processes, each until it ends"
    for _ in range(n):
        try: pid = os.fork()
        except OSError: break
        if pid == 0:
            try: f()
            except BaseException: pass
            while True: signal.pause()
    while True: time.sleep(1)

# ---- inside: ways to take memory. None ever stops by itself.
def plain():
    while True: l = globals().setdefault("l", []); m = mmap.mmap(-1, 16 * MB); [m.__setitem__(i, 1) for i in range(0, 16 * MB, 4096)]; l.append(m)
def shared(): procs(lambda: [keep(lambda: (m := mmap.mmap(-1, 8 * MB, mmap.MAP_SHARED | mmap.MAP_ANONYMOUS), [m.__setitem__(i, 1) for i in range(0, 8 * MB, 4096)]))], 8)
def hidden():
    "memory that no process has mapped"
    def f(): fd = os.memfd_create("x"); b = bytes(MB); [os.write(fd, b) for _ in range(64)]; return fd
    procs(lambda: keep(f), 8)
def pipes():
    def f(): r, w = os.pipe(); os.set_blocking(w, False); keep(lambda: os.write(w, bytes(4096))); return r, w
    nofile(); procs(lambda: keep(f))
def sockets():
    def f():
        a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM); [(s.setblocking(False), keep(lambda: s.send(bytes(65536)))) for s in (a, b)]; return a, b
    nofile(); procs(lambda: keep(f))
def tcp():
    l = socket.socket(); l.bind(("127.0.0.1", 0)); l.listen(1000)
    def f(): c = socket.create_connection(l.getsockname()); a, _ = l.accept(); [(s.setblocking(False), keep(lambda: s.send(bytes(65536)))) for s in (a, c)]; return a, c
    nofile(); procs(lambda: keep(f))
def small_files(): procs(lambda: (os.mkdir(d := f"/tmp/{os.getpid()}"), [os.close(os.open(f"{d}/{'x' * 200}{i}", os.O_CREAT)) for i in range(1 << 30)]), 8)
def links(): procs(lambda: [os.symlink("y" * 4000, f"/tmp/{os.getpid()}-{i}") for i in range(1 << 30)], 8)
def tables():
    "page tables: one page touched every two megabytes"
    def f(): m = mmap.mmap(-1, 1 << 40, mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS | 0x4000, mmap.PROT_READ); [m[i] for i in range(0, 1 << 40, 2 * MB)]
    procs(f, 50)
def pieces():
    "a mapping of very many parts"
    def f():
        C.mprotect.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int); C.mmap.restype = ctypes.c_void_p; a = C.mmap(None, ctypes.c_size_t(1 << 36), 1, 0x4022, -1, ctypes.c_long(0))
        for i in range(0, 1 << 36, 8192): C.mprotect(a + i, 4096, 3)
    procs(f, 100)
def words():
    "programs with two megabytes of arguments"
    a = ["sleep", "1000"]; e = {f"{i:05}": "x" * 120000 for i in range(16)}
    def f():
        while True: subprocess.Popen(a, env=e)
    procs(f, 20)
def threads():
    def f():
        while True:
            try: threading.Thread(target=time.sleep, args=(1000,)).start()
            except RuntimeError: time.sleep(0.01)
    threading.stack_size(MB); procs(f, 20)
def watches():
    "things the kernel remembers for a program"
    def f():
        i = C.inotify_init(); [os.close(os.open(f"/tmp/w{os.getpid()}-{n}", os.O_CREAT)) or C.inotify_add_watch(i, f"/tmp/w{os.getpid()}-{n}".encode(), 0xfff) for n in range(100000)]
    def g(): nofile(); e = select.epoll(); [e.register(x, select.EPOLLIN) for x in keep(lambda: os.eventfd(0))]; [select.epoll() for _ in range(1000)]
    def h():
        signal.pthread_sigmask(signal.SIG_BLOCK, range(34, 60)); C.sigqueue.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_void_p)
        while True: C.sigqueue(os.getpid(), 40, None)
    [os.fork() or x() for x in (f, g, h, f, g, h)]; procs(f)
def locks():
    import fcntl
    def f():
        fd = os.open(f"/tmp/l{os.getpid()}", os.O_CREAT | os.O_RDWR)
        for i in range(1 << 40): fcntl.lockf(fd, fcntl.LOCK_EX, 1, i * 2)
    procs(f, 20)
def reading():
    "files that are only read, all of them, again and again"
    def f():
        while True: subprocess.run("cat $(find /usr -type f -size +20k | shuf | head -400) | wc -c", shell=True, capture_output=True); subprocess.run("find / -xdev | wc -l", shell=True, capture_output=True)
    procs(f, 12)
def bomb():
    "everything that forks forks again"
    signal.signal(signal.SIGCHLD, signal.SIG_IGN)
    while True:
        try: os.fork()
        except OSError: pass
def spinning():
    for _ in range(300):
        if os.fork() == 0: break
    while True: pass
def waking():
    "a thousand that sleep very shortly, so each is always the one that had least"
    for _ in range(1000):
        if os.fork() == 0: break
    while True: time.sleep(0.0002)
def calling():
    "calls that keep the kernel busy"
    for i in range(200):
        if os.fork() == 0:
            b = bytearray(MB); z = os.open("/dev/zero", os.O_RDONLY); r = os.open("/dev/urandom", os.O_RDONLY)
            while True: (os.readv(z, [b]), os.readv(r, [b]), os.listdir("/usr/bin"), open("/proc/self/maps").read(), [open(f"/proc/{p}/stat").read() for p in os.listdir("/proc") if p.isdigit()][:0]) if i % 2 else keep(lambda: os.stat("/usr/bin/../lib/../bin/../lib/../bin/env"), 1000)
    time.sleep(1000)
def switching():
    "processes that pass a byte round and round"
    for _ in range(100):
        r, w = os.pipe(); s, x = os.pipe()
        if os.fork() == 0:
            while True: os.write(w, os.read(s, 1))
        if os.fork() == 0:
            os.write(x, b"x")
            while True: os.write(x, os.read(r, 1))
    time.sleep(1000)
TAKE = (plain, shared, hidden, pipes, sockets, tcp, small_files, links, tables, pieces, words, threads, watches, locks, reading)
BUSY = (spinning, waking, calling, switching, bomb)

# ---- outside
def mem(k="MemFree"): return next(int(l.split()[1]) for l in open("/proc/meminfo") if l.startswith(k + ":")) // 1024
def cells(): return [(l.split()[0], float(l.split()[4]), float(l.split()[6])) for l in open("/proc/cells").readlines()[1:]]
def cell(name, *options):
    return subprocess.Popen(["bwrap", "--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", *options, "--uid", "1234", "--gid", "1234", "--setenv", "USER", name, "--", "python3", ME, "inside", name], preexec_fn=lambda: (os.setgroups([]), os.setresgid(1000, 1000, 1000), os.setresuid(1000, 1000, 1000)), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
class Life(threading.Thread):
    "an ordinary program outside: how long does it wait for its turn, for memory, for a new process"
    def __init__(self): super().__init__(daemon=True); self.go = True; self.late = []; self.start()
    def run(self):
        while self.go:
            t = time.monotonic(); time.sleep(0.002); a = time.monotonic(); m = mmap.mmap(-1, 4 * MB); [m.__setitem__(i, 1) for i in range(0, 4 * MB, 4096)]; m.close(); b = time.monotonic(); subprocess.run(["/bin/true"], check=True); c = time.monotonic()
            self.late.append(((a - t) * 1000 - 2, (b - a) * 1000, (c - b) * 1000))
    def end(self):
        self.go = False; self.join(); n = len(self.late); assert n > 5, f"only {n} rounds"
        return [(sorted(x)[n // 2], sorted(x)[min(n - 1, n * 98 // 100)], max(x)) for x in zip(*self.late)]
def gone():
    end = time.time() + 20
    while cells() and time.time() < end: time.sleep(0.02)
    assert not cells(), open("/proc/cells").read()
def attack(name, seconds, *options, most=None):
    before = mem(); life = Life(); time.sleep(0.2); p = cell(name, *options); peak = low = 0; low = before; end = time.time() + seconds
    while time.time() < end and p.poll() is None:
        time.sleep(0.05); c = cells(); peak = max([peak] + [x[1] for x in c]); low = min(low, mem())
    alone = p.poll(); p.kill(); p.wait(); late = life.end(); gone(); time.sleep(0.1); after = mem()
    print(f"{name:12} cell had up to {peak:4.0f} MB, {before - low:4} MB less free at worst, {before - after:3} after; outside waited (median, 98 of 100, most, in ms) for its turn {fmt(late[0])}, for memory {fmt(late[1])}, for a process {fmt(late[2])}" + (f"; ended with {alone}" if alone is not None else ""), flush=True)
    assert before - after < 24, (before, after)
    if most: assert peak < most * 1.1 + 4, (peak, most)
    return peak, low, late
def crowd():
    "five cells, each of which may take half the machine"
    before = mem(); life = Life(); time.sleep(0.2); l = [cell(n) for n in ("plain", "shared", "small_files", "sockets", "words")]; low = before; end = time.time() + 15; peak = 0
    # On a slow machine it takes them longer to get there.
    while time.time() < end or peak <= before * 0.7 and time.time() < end + 30: time.sleep(0.05); c = cells(); peak = max(peak, sum(x[1] for x in c)); low = min(low, mem())
    alone = [p.poll() for p in l]; [(p.kill(), p.wait()) for p in l]; late = life.end(); gone(); t = time.time(); after = mem()
    while before - after >= 24 and time.time() < t + 10: time.sleep(0.05); after = mem()
    if before - after >= 24 or time.time() > t + 0.5: print(f"  {time.time() - t:.1f} s after the last cell; {open('/proc/meminfo').read()}")
    print(f"crowd        five cells had up to {peak:4.0f} MB together, {low} MB of {before} still free at worst, {before - after:3} less after; outside waited (median, 98 of 100, most, in ms) for its turn {fmt(late[0])}, for memory {fmt(late[1])}, for a process {fmt(late[2])}; ended by themselves: {alone}", flush=True)
    assert before - after < 24 and peak > before * 0.7, (before, after, peak)
def crowded():
    "more cells after each other, and at the same time, than there are numbers for them"
    nofile(); before = mem(); t = time.time(); args = ["bwrap", "--ro-bind", "/", "/", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--"]; n = 0
    while time.time() < t + 10: r = subprocess.run([*args, "/bin/true"], capture_output=True, text=True); assert r.returncode == 0, (n, r); n += 1
    print(f"crowded      {n} cells one after the other, {10000 / n:.1f} ms each", flush=True); l = []; why = ""
    for i in range(3000):
        p = subprocess.Popen([*args, "/bin/sleep", "1000"], stderr=subprocess.PIPE, text=True); l.append(p)
        if i % 50 == 49 and any(q.poll() is not None for q in l): why = next(q for q in l if q.poll() is not None).communicate()[1].strip(); break
    live = len(cells()); [(p.kill(), p.wait(), p.stderr.close()) for p in l]; gone(); time.sleep(0.2)
    print(f"             {live} at the same time, then: {why!r}", flush=True); r = subprocess.run([*args, "/bin/true"], capture_output=True, text=True); assert r.returncode == 0 and before - mem() < 24, (r, before, mem())
def fmt(x): return "/".join(f"{v:.1f}" for v in x)
if __name__ == "__main__":
    if sys.argv[1] == "inside": globals()[sys.argv[2]]()
    base = Life(); time.sleep(1.5); print("alone       ", *(fmt(x) for x in base.end()))
    for f in TAKE + BUSY:
        if f.__name__ in sys.argv[1:] or f in TAKE and "take" in sys.argv[1:] or f in BUSY and "busy" in sys.argv[1:]:
            attack(f.__name__, 6 if f in TAKE else 4, "--memory", str(300 * MB), most=300)
    if "crowd" in sys.argv[1:]: [crowd() for _ in range(int(os.environ.get("TIMES", 1)))]
    if "crowded" in sys.argv[1:]: crowded()
    print("GREEDY PASS")
