#!/usr/bin/python3
# Free memory full of holes, as after a long time: every second page is taken,
# so nothing longer than one is in a row. All that needs more must work.
import ctypes, fcntl, mmap, os, resource, socket, subprocess, threading, time
# It takes nearly all memory of the machine, so it runs on our own kernel only:
# in a container it would starve everything else there.
if "fridolin-os" not in os.uname().version: raise SystemExit("HOLES: only for a virtual machine with our kernel")
C = ctypes.CDLL(None, use_errno=True); P = 4096; M = 1 << 20
C.mmap.restype = C.mremap.restype = ctypes.c_void_p; C.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]
C.madvise.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]; C.memset.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_size_t]; C.mremap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_size_t, ctypes.c_int, ctypes.c_void_p]
def info(k): return next(int(l.split()[1]) * 1024 for l in open("/proc/meminfo") if l.startswith(k + ":"))
def need(ok, *what):
    if not ok: raise SystemExit("HOLES FAIL " + " ".join(map(str, what)))
def new(n):
    a = C.mmap(None, n, 3, 0x22, -1, 0); need(a != 2**64 - 1, "no memory"); C.memset(a, 7, n); return a
resource.setrlimit(resource.RLIMIT_NOFILE, (300000, 300000)); null = os.open("/dev/null", os.O_RDWR)
big = new(100 * M)                       # to be moved later
n = (info("MemFree") - 40 * M) // P * P; a = new(n) # the rest is mostly the kernel's reserve
for i in range(a, a + n, 2 * P): C.madvise(i, P, 4)
free = info("MemFree"); need(free > n // 3, "no holes:", free)
print(f"{free // M} MB free, in single pages", flush=True)
top = 0
def look():
    global top; top = max(top, info("VmallocUsed"))
def works(what, f):
    t = time.monotonic(); f(); print(f"ok {what:10} {1000 * (time.monotonic() - t):6.0f} ms", flush=True)
def words(): need(subprocess.run(["/bin/echo"] + ["x" * 100000] * 15, stdout=null).returncode == 0, "long command line")
def files(): os.dup2(null, 299999); look(); os.close(299999)
def moves():
    global big
    b = C.mremap(big, 100 * M, 100 * M, 3, C.mmap(None, 100 * M, 0, 0x22, -1, 0)); need(b != 2**64 - 1, "mremap"); big = b
    need(ctypes.string_at(b, 100 * M) == b"\7" * (100 * M), "something else after the move")
def threads():
    e = threading.Event(); l = [threading.Thread(target=e.wait) for _ in range(300)]; [t.start() for t in l]; look(); e.set(); [t.join() for t in l]
def children():
    l = [subprocess.Popen(["sleep", "0.3"]) for _ in range(40)]; look(); need(all(p.wait() == 0 for p in l), "children")
def letters():
    x, y = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM); d = os.urandom(150000); x.send(d); need(y.recv(200000) == d, "a long datagram")
def pipe():
    r, w = os.pipe(); fcntl.fcntl(w, 1031, M); d = os.urandom(M); t = threading.Thread(target=os.write, args=(w, d)); t.start(); g = b""
    while len(g) < M: g += os.read(r, M)
    t.join(); need(g == d, "a large pipe")
def again(): [threads() for _ in range(30)]
def round_and_round():
    # More than the 4 GB of addresses there are for this, on two processors: old ones are used again.
    kept = []
    while info("VmallocUsed") < 4 * M and len(kept) < 60: # until no piece in a row is left
        r, w = os.pipe(); fcntl.fcntl(w, 1031, M); os.write(w, bytes(900000)); kept.append((r, w))
    print(f"   {len(kept)} pieces in a row were left", flush=True)
    def run(k):
        for i in range(2600):
            r, w = os.pipe(); fcntl.fcntl(w, 1031, M); d = bytes([i * 2 % 256 + k]) * 900000; os.write(w, d); look(); need(os.read(r, M) == d, "something else came out"); os.close(r); os.close(w)
    p = os.fork()
    if p == 0: run(1); os._exit(0)
    run(0); need(os.waitpid(p, 0)[1] == 0, "the other one"); [(os.close(r), os.close(w)) for r, w in kept]
for f in (words, files, moves, threads, children, letters, pipe, again, round_and_round): works(f.__name__, f)
left = info("VmallocUsed"); need(left < 20 * M, "pieces are not given back"); need(top > M or "fridolin" not in open("/proc/version").read(), "too kind: nothing had to be put together")
print(f"HOLES PASS, up to {top // M} MB put together, {left // 1024} KB at the end")
