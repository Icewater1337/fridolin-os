#!/usr/bin/python3
# Single calls that have a lot to do. Meanwhile others must get their turn: the
# longest wait of a program next to them is measured.
import ctypes, mmap, os, socket, subprocess, sys, threading, time
C = ctypes.CDLL(None, use_errno=True); C.mmap.restype = C.mremap.restype = ctypes.c_void_p
for f, n in (C.mmap, 6), (C.munmap, 2), (C.mprotect, 3), (C.madvise, 3), (C.mremap, 5), (C.read, 3), (C.write, 3), (C.fallocate, 4): f.argtypes = [ctypes.c_size_t] * n; f.restype = ctypes.c_ssize_t
MB = 1 << 20; SIZE = int(os.environ.get("SIZE", 256)) * MB
def ok(r): assert r not in (-1, 2**64 - 1, None), os.strerror(ctypes.get_errno()); return r
def area(size=SIZE, flags=0x22, fd=2**64 - 1, prot=3): return ok(C.mmap(0, size, prot, flags, fd, 0))
def touched(size=SIZE, **k): a = area(size, **k); ok(C.madvise(a, size, 23)); return a
def one(name, f): t = time.time(); f(); print(f"  {name}: {(time.time() - t) * 1e3:.0f} ms", flush=True)
def memory():
    one("make 1", lambda: globals().__setitem__("A", touched()))
    one("mprotect", lambda: (ok(C.mprotect(A, SIZE, 1)), ok(C.mprotect(A, SIZE, 3))))
    one("many areas", lambda: [ok(C.mprotect(A + i * 8192, 4096, 1)) for i in range(20000)] and None)
    one("mprotect over them", lambda: ok(C.mprotect(A, SIZE, 3)))
    def fork():
        if (p := os.fork()) == 0: os._exit(0)
        os.waitpid(p, 0)
    one("fork", fork); one("moved", lambda: globals().__setitem__("A", ok(C.mremap(A, SIZE, SIZE + 4096, 1, 0)))); one("discarded", lambda: ok(C.madvise(A, SIZE, 4)))
    ok(C.madvise(A, SIZE, 23)); one("replaced", lambda: ok(C.mmap(A, SIZE, 3, 0x32, 2**64 - 1, 0))); ok(C.madvise(A, SIZE, 23)); one("unmapped", lambda: ok(C.munmap(A, SIZE + 4096)))
    b = area(1 << 45, 0x4022, prot=0); one("a huge range of nothing", lambda: ok(C.munmap(b, 1 << 45)))
    one("shared", lambda: ok(C.munmap(touched(flags=0x21), SIZE)))
    if (p := os.fork()) == 0: touched(); os._exit(0)
    one("a large process ends", lambda: os.waitpid(p, 0))
def files():
    d = os.environ.get("DIR", "/tmp"); p = f"{d}/big"; f = os.open(p, os.O_RDWR | os.O_CREAT, 0o600); a = touched(SIZE)
    one("written", lambda: ok(C.write(f, a, SIZE))); os.lseek(f, 0, 0); one("read", lambda: ok(C.read(f, a, SIZE)))
    one("hole", lambda: C.fallocate(f, 3, 4096, SIZE // 2)); one("cut", lambda: os.ftruncate(f, 0)); os.ftruncate(f, 1 << 45)
    one("holes in nothing", lambda: C.fallocate(f, 3, 4096, 1 << 44)); one("nothing read", lambda: ok(C.read(f, a, SIZE)))
    z = os.open("/dev/zero", os.O_RDONLY); one("zeros", lambda: ok(C.read(z, a, SIZE))); n = os.open("/dev/urandom", os.O_RDONLY); one("random", lambda: ok(C.read(n, a, SIZE // 8)))
    os.ftruncate(f, 0); ok(C.write(f, a, SIZE)); os.unlink(p); one("deleted", lambda: os.close(f))
    m = os.memfd_create("x"); one("sent", lambda: os.sendfile(m, os.open("/usr/bin/python3", os.O_RDONLY), 0, 1 << 30)); os.close(m)
    one("many files", lambda: [os.close(os.open(f"{d}/f{i}", os.O_CREAT | os.O_RDWR)) for i in range(20000)] and None)
    one("listed", lambda: len(os.listdir(d))); one("many deleted", lambda: [os.unlink(f"{d}/f{i}") for i in range(20000)] and None)
def things():
    import resource; resource.setrlimit(resource.RLIMIT_NOFILE, (200000, 200000))
    def pipes(): return [os.pipe() for _ in range(50000)]
    def end():
        if (p := os.fork()) == 0: pipes(); os._exit(0)
        os.waitpid(p, 0)
    one("many pipes, and an end", end); one("many closed", lambda: (pipes(), os.closerange(3, 200000))); a, b = socket.socketpair(); b.setblocking(False); one("small messages", lambda: [a.send(b"x") for _ in range(20000)] and None)
    ts = [threading.Thread(target=time.sleep, args=(0.5,)) for _ in range(2000)]; one("many threads", lambda: [t.start() for t in ts] and None); one("and their end", lambda: [t.join() for t in ts] and None)
def next_to(what):
    p = subprocess.Popen([sys.executable, __file__, what]); w = []; at = 0
    while p.poll() is None: t = time.perf_counter(); time.sleep(0.001); w.append((time.perf_counter() - t - 0.00105) * 1e3)
    assert p.returncode == 0, p.returncode; w.sort(); print(f"{what}: outside waited, in ms: half {w[len(w) // 2]:.1f}, 99 of 100 {w[len(w) * 99 // 100]:.1f}, most {w[-1]:.1f}", flush=True)
if __name__ == "__main__":
    if sys.argv[1:]: globals()[sys.argv[1]]()
    else: [next_to(x) for x in ("memory", "files", "things")]; print("LONG PASS")
