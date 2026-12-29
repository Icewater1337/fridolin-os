#!/usr/bin/python3
# Several processors: what goes wrong only when two of them work at once.
# Runs on Linux too. ctypes lets go of Python's own lock during C calls, so the
# threads here really run side by side.
import ctypes, mmap, os, random, resource, signal, struct, sys, threading, time
C = ctypes.CDLL(None, use_errno=True)
C.mmap.restype = ctypes.c_void_p; C.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]
for f in (C.munmap, C.madvise, C.mprotect, C.memset, C.memcmp): f.argtypes = None
C.memset.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_size_t]; C.madvise.argtypes = C.mprotect.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]
C.memchr.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_size_t]; C.memchr.restype = ctypes.c_void_p; C.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
P = 4096; CPUS = sorted(os.sched_getaffinity(0)); SECONDS = float(sys.argv[1]) if len(sys.argv) > 1 else 2
def need(ok, *what):
    if not ok: raise AssertionError(*what)
def new(n): a = C.mmap(None, n * P, 3, 0x22, -1, 0); need(a != 2**64 - 1); return a
def beside(work):
    """Runs work again and again in a thread until told to stop."""
    stop = threading.Event()
    def run():
        while not stop.is_set(): work()
    t = threading.Thread(target=run); t.start()
    def end(): stop.set(); t.join()
    return end
def clock(): return time.monotonic()
def burn(s):
    t = time.process_time()
    while time.process_time() - t < s: pass
TESTS = []
def test(f): TESTS.append(f); return f

@test
def all_processors_are_used():
    # Several tries, because the machine below may have other work as well.
    for _ in range(8):
        t = clock(); l = []
        for c in CPUS:
            p = os.fork()
            if p == 0: burn(0.4); os._exit(0)
            l.append(p)
        for p in l: need(os.waitpid(p, 0)[1] == 0)
        took = clock() - t
        if took < 0.7: return
    need(False, f"{len(CPUS)} times 0.4 s of work took {took:.2f} s")
@test
def threads_stay_where_they_are_put():
    end = clock() + SECONDS / 4; n = 0
    while clock() < end:
        for c in CPUS: os.sched_setaffinity(0, {c}); need(C.sched_getcpu() == c, "wrong processor"); n += 1
    os.sched_setaffinity(0, CPUS); need(n > 50)
    if len(CPUS) > 1:
        # Two on one processor, the other one free.
        def child(): os.sched_setaffinity(0, {CPUS[-1]}); burn(0.2); os._exit(C.sched_getcpu() != CPUS[-1])
        l = [os.fork() or child() for _ in range(2)]; need(all(os.waitpid(p, 0)[1] == 0 for p in l))
@test
def given_back_memory_is_not_written_to():
    # One thread writes to a range all the time, another gives its pages back
    # and gets pages for something else. They must never be the same.
    n = 64; a = new(n); end = beside(lambda: C.memset(a, 0x55, n * P)); stop = clock() + SECONDS; k = 0
    try:
        while clock() < stop:
            C.madvise(a, n * P, 4); b = new(n); C.memset(b, 0xaa, n * P); time.sleep(0)
            need(C.memchr(b, 0x55, n * P) is None, "written to by the other thread"); C.munmap(b, n * P); k += 1
    finally: end()
    need(k > 20, f"only {k} rounds")
@test
def a_fork_is_one_moment():
    # The child's copy must not change while the parent's threads go on writing.
    n = 32; a = new(n); v = [0]
    def write(): v[0] = v[0] % 250 + 1; C.memset(a, v[0], n * P)
    end = beside(write); stop = clock() + SECONDS; k = 0
    try:
        while clock() < stop:
            p = os.fork()
            if p == 0:
                x = ctypes.string_at(a, n * P); time.sleep(0.002); os._exit(x != ctypes.string_at(a, n * P))
            need(os.waitpid(p, 0)[1] == 0, "the child's memory changed"); k += 1
    finally: end()
    need(k > 20, f"only {k} rounds")
@test
def protection_holds_everywhere():
    # After mprotect returns no thread may still write.
    r = os.fork()
    if r == 0:
        n = 16; a = new(n); f = [0]; C.memset(a, 1, n * P)
        jumped = threading.local()
        end = clock() + SECONDS / 2; m = mmap.mmap(-1, P)
        # memset faults while the range is read-only; writev through the kernel says so instead.
        fd = os.memfd_create("x"); os.write(fd, b"\7" * n * P); stop = beside(lambda: C.pread(fd, ctypes.c_void_p(a), n * P, 0)); k = 0
        while clock() < end:
            C.mprotect(a, n * P, 1); C.mprotect(a, n * P, 3); C.memset(a, 9, n * P); C.mprotect(a, n * P, 1)
            x = ctypes.string_at(a, n * P); y = ctypes.string_at(a, n * P)
            if x != y: os._exit(1)
            C.mprotect(a, n * P, 3); k += 1
        stop(); os._exit(0 if k > 20 else 2)
    n = os.waitpid(r, 0)[1] >> 8; need(n != 1, "written to while read-only"); need(n == 0, "too few rounds")
@test
def wake_ups_are_not_lost():
    # Two processes hand a byte back and forth, on every pair of processors.
    for x, y in {(CPUS[0], CPUS[-1]), (CPUS[-1], CPUS[0]), (CPUS[0], CPUS[0])}:
        r1, w1 = os.pipe(); r2, w2 = os.pipe(); p = os.fork()
        if p == 0:
            os.close(w1); os.close(r2); os.sched_setaffinity(0, {y})
            while b := os.read(r1, 1): os.write(w2, b)
            os._exit(0)
        os.close(r1); os.close(w2); os.sched_setaffinity(0, {x}); k = 0; stop = clock() + SECONDS / 3
        while clock() < stop: os.write(w1, b"x"); need(os.read(r2, 1) == b"x"); k += 1
        os.close(w1); need(os.waitpid(p, 0)[1] == 0); os.close(r2); need(k > 100, f"only {k} rounds"); print(f"     {x} and {y}: {SECONDS / 3 / k * 1e6:.0f} us there and back")
    os.sched_setaffinity(0, CPUS)
@test
def futexes_between_threads():
    l = threading.Lock(); c = threading.Condition(); n = [0, 0]; k = 3000
    def work():
        for _ in range(k):
            with c: n[0] += 1; c.notify()
    def wait():
        with c:
            while n[1] < k * 4: c.wait_for(lambda: n[0] > n[1], 20) or os._exit(3); n[1] = n[0]
    t = [threading.Thread(target=f) for f in [wait] + [work] * 4]; [x.start() for x in t]; [x.join(30) for x in t]; need(n == [k * 4, k * 4], n)
def used_by(p): return time.clock_gettime_ns(~p << 3 | 2) # the processor time of a process, to the nanosecond
OURS = "fridolin-os" in os.uname().version
@test
def used_time_never_goes_back():
    # Threads that sleep and wake all the time, more of them than processors, seen from outside.
    p = os.fork()
    if p == 0:
        def ping(a, b):
            while True: os.read(a, 1); os.write(b, b"x")
        for _ in range(len(CPUS)):
            a, b, c, d = *os.pipe(), *os.pipe(); os.write(b, b"x")
            threading.Thread(target=ping, args=(a, d)).start(); threading.Thread(target=ping, args=(c, b)).start()
        time.sleep(60)
    last = 0; end = clock() + SECONDS; back = []
    while clock() < end:
        now = used_by(p)
        if now < last: back.append(last - now)
        last = now
    os.kill(p, 9); os.waitpid(p, 0); need(last > 0); need(not back, f"{len(back)} times, by up to {max(back, default=0)} ns")
@test
def signals_reach_running_threads():
    n = 16; m = mmap.mmap(-1, 3 * n * P); to = ctypes.addressof(ctypes.c_char.from_buffer(m))
    for _ in range(int(SECONDS * 20)):
        p = os.fork()
        if p == 0:
            def write(i):
                while True:
                    for v in range(256): C.memset(to + i * n * P, v, n * P)
            for i in range(3): threading.Thread(target=write, args=(i,)).start()
            burn(60)
        time.sleep(0.003 + random.random() * 0.01); t = clock(); os.kill(p, signal.SIGSTOP); need(os.waitpid(p, os.WUNTRACED)[1] >> 8 == signal.SIGSTOP)
        used = used_by(p); x = m[:]; time.sleep(0.001); need(x == m[:], "writes while stopped")
        # Linux tells the parent a moment before the last thread has left its processor.
        now = used_by(p); need(now == used or not OURS, f"stopped, but its time went on by {now - used} ns")
        a = sum(os.times()[2:4]); u = open(f"/proc/{p}/stat").read().rsplit(")")[1].split()[11]; time.sleep(0.02); need(open(f"/proc/{p}/stat").read().rsplit(")")[1].split()[11] == u, "runs while stopped")
        os.kill(p, signal.SIGCONT); os.kill(p, signal.SIGKILL); need(os.waitpid(p, 0)[1] == signal.SIGKILL); need(clock() - t < 2, "took too long to end")
@test
def nobody_is_left_behind():
    # The end, a new program or a signal to all arrives while threads and children are being made.
    def threads():
        while True: t = threading.Thread(target=int); t.start(); t.join()
    def ends(): [threading.Thread(target=threads).start() for _ in range(3)]; threads()
    def becomes():
        [threading.Thread(target=threads).start() for _ in range(3)]; time.sleep(random.random() * .01); os.execv("/bin/sleep", ["sleep", "0"])
    def forks():
        os.setpgid(0, 0); os.write(w, b"x")
        while True: os.fork() or (time.sleep(9), os._exit(0))
    for k in range(int(SECONDS * 20)):
        p = os.fork() or ends(); time.sleep(.003 + random.random() * .01); os.kill(p, 9); need(os.waitpid(p, 0)[1] == 9)
        p = os.fork() or becomes(); need(os.waitpid(p, 0)[1] == 0)
        r, w = os.pipe(); p = os.fork() or forks(); os.read(r, 1); time.sleep(random.random() * .01); os.killpg(p, 15 if k % 2 else 9); os.waitpid(p, 0); os.close(r); os.close(w); t = clock()
        while clock() - t < 3:
            left = [x for x in os.listdir("/proc") if x.isdigit() and group(x) == p]
            if not left: break
        need(not left, "still there:", left)
def group(pid):
    try: a = open(f"/proc/{pid}/stat").read().rsplit(")")[1].split(); return a[0] != "Z" and int(a[2])
    except OSError: return 0
@test
def everything_at_once():
    # Starts, ends, pipes, files and memory from many processes; no result but
    # that all of them come back.
    def child(i):
        for k in range(30):
            r, w = os.pipe(); p = os.fork()
            if p == 0: os.write(w, bytes(1000)); os._exit(k % 7)
            need(len(os.read(r, 1000)) == 1000); need(os.waitpid(p, 0)[1] >> 8 == k % 7); os.close(r); os.close(w)
            with open(f"/tmp/many-{i}", "wb") as f: f.write(bytes(50000))
            t = [threading.Thread(target=lambda: bytearray(200000)) for _ in range(4)]; [x.start() for x in t]; [x.join() for x in t]
        os.unlink(f"/tmp/many-{i}"); os._exit(0)
    l = [os.fork() or child(i) for i in range(4 * len(CPUS))]; need(all(os.waitpid(p, 0)[1] == 0 for p in l))

bad = 0
for f in [f for f in TESTS if not sys.argv[2:] or f.__name__ in sys.argv[2:]]:
    sys.stdout.flush(); t = clock()
    try: signal.alarm(300); f(); signal.alarm(0); print("ok   %-40s %5.0f ms" % (f.__name__, (clock() - t) * 1000), flush=True)
    except Exception as e: bad += 1; print("FAIL", f.__name__, repr(e))
print(f"MANY PASS on {len(CPUS)} processors" if not bad else f"MANY FAIL {bad}"); sys.stdout.flush(); os._exit(bool(bad))
