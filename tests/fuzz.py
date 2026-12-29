#!/usr/bin/python3
# Random and malformed input against every kernel call. Nothing here may stop
# the system. usage: fuzz.py seconds [seed]
import ctypes, os, random, resource, signal, sys, threading, time, platform, tempfile
C = ctypes.CDLL(None, use_errno=True)
X86 = platform.machine() == "x86_64"
seconds, seed = float(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else int(time.time())
# Never: ending or freezing the machine is allowed to root, so not interesting;
# nor signals through a handle to whoever runs this test.
SKIP = {169, 34, 162, 424} if X86 else {142, 81, 424}
TOP = 462
print("seed", seed, flush=True)
def one(s):
    r = random.Random(s); os.chdir(tempfile.mkdtemp()); os.setsid(); resource.setrlimit(resource.RLIMIT_AS, (1 << 30, 1 << 30))
    buf = ctypes.create_string_buffer(r.randbytes(65536), 65536); base = ctypes.addressof(buf)
    fds = [os.open("f", os.O_RDWR | os.O_CREAT), os.open(".", os.O_RDONLY), *os.pipe(), os.memfd_create("m"), os.eventfd(0), os.open("/dev/ptmx", os.O_RDWR), os.open("/proc/self/status", os.O_RDONLY)]
    import socket, select
    keep = [socket.socket(), socket.socket(socket.AF_UNIX), socket.socket(type=socket.SOCK_DGRAM), *socket.socketpair(), select.epoll()]; fds += [k.fileno() for k in keep]
    names = [b"f", b".", b"..", b"/proc/self/fd/3", b"/dev/ptmx", b"/proc/self/maps", b"new", b"new/x", b"", b"/", b"a" * 300, b"/dev/null", b"/tmp"]
    ptrs = [ctypes.create_string_buffer(n) for n in names]
    odd = [0, 1, 2, 3, 7, 8, 16, 63, 64, 128, 255, 4095, 4096, 4097, 65536, 2**31 - 1, 2**31, 2**32 - 1, 2**47 - 4096, 2**47, 2**63 - 1, 2**63, 2**64 - 1, 2**64 - 100, 2**64 - 4096, 0xffff800000000000, 0xffffffff80100000]
    def arg():
        k = r.randrange(12)
        if k < 3: return r.choice(fds)
        if k < 5: return base + r.randrange(65536)
        if k == 5: return base + 8 * r.randrange(8000)
        if k == 6: return ctypes.addressof(r.choice(ptrs))
        if k == 7: return r.getrandbits(r.choice([4, 12, 32, 64]))
        if k == 8: return os.getpid()
        if k == 9:                                          # numbers and pointers inside the buffer, for structures
            ctypes.memmove(base + 8 * r.randrange(8000), ctypes.byref(ctypes.c_uint64(r.choice(odd + [base + r.randrange(65536)]))), 8); return base + 8 * r.randrange(8000)
        return r.choice(odd)
    if s % 4 == 0:
        # Another thread changes the same memory while the kernel reads it.
        q = random.Random(s); words = [(base + 8 * q.randrange(8000), ctypes.byref(ctypes.c_uint64(q.choice(odd + fds + [base + q.randrange(65536)])))) for _ in range(500)]; stop = time.time() + 0.1
        def change():
            while time.time() < stop:
                for a, w in words: ctypes.memmove(a, w, 8)
        threading.Thread(target=change, daemon=True).start()
    f = open("/dev/shm/last-%d" % (s % 8), "w", buffering=1) if len(sys.argv) > 3 else None
    for _ in range(400):
        n = r.randrange(TOP) if r.random() > 0.01 else 20307
        if n in SKIP: continue
        a = [arg() for _ in range(6)]
        if f: f.write(f"{n} {[hex(x) for x in a]}\n")
        # Signals only to itself and its own group.
        if n in ((62, 129, 200, 234, 297) if X86 else (129, 130, 131, 138, 240)): a[0] = r.choice([0, os.getpid()])
        C.syscall(ctypes.c_long(n), *[ctypes.c_ulong(x) for x in a])
# Random calls also set the clock, so time is measured with the other one.
time.time = time.monotonic
end = time.time() + seconds; count = 0; live = {}
while time.time() < end or live:
    while len(live) < 8 and time.time() < end:
        s = seed + count; count += 1; p = os.fork()
        if p == 0:
            try:
                signal.signal(signal.SIGALRM, lambda *_: None); signal.setitimer(signal.ITIMER_REAL, 0.2, 0.2); d = os.open("/dev/null", os.O_RDWR); [os.dup2(d, i) for i in range(3)]; one(s)
            finally: os._exit(0)
        live[p] = time.time()
    time.sleep(0.01)
    for p, t in list(live.items()):
        if time.time() - t > 3:
            for q in (-p, p):
                try: os.kill(q, 9)
                except OSError: pass
    while True:
        try: p, _ = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError: break
        if p == 0: break
        live.pop(p, None)
print(f"FUZZ PASS {count} programs with 400 random calls each")
