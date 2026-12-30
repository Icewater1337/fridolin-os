#!/usr/bin/python3
# Power cuts. The disk vda loses its power in the middle of the work (tools/vm,
# cut.go), again and again, and is read anew each time. Then
#  - nothing may be missing that SQLite or fsync had confirmed,
#  - everything must be as it was at one single moment,
#  - the file system's own books must be right.
# The work is done by a process of its own: like in a real power cut it may die
# at any point. Before and after each step it says so over a pipe.
# Needs "vm -cutdisk" and no other disk. usage: cuts.py HOW-MANY [first random number]
import mmap, os, pickle, random, signal, sqlite3, sys, threading, time
D = "/data"
def do(c):
    with open("/dev/store", "w") as f: f.write(c)
orders = os.open("/dev/vdb", os.O_RDWR)
def order(c): os.pwrite(orders, c.encode().ljust(4096, b"\0"), 0)
def state(): return os.pread(orders, 4096, 0).split(b"\0")[0].decode().strip()
def free(): return next(int(l.split()[1]) >> 10 for l in open("/proc/meminfo") if l.startswith("MemFree"))
def need(ok, *what):
    if not ok: raise SystemExit("CUTS FAIL " + " ".join(map(str, what)))
class Part:
    tell = None
    def say(s, *m): s.hear(*m); s.tell(m)
class Base(Part):
    """A SQLite database, and all it may contain: what was confirmed, or the state after it."""
    def __init__(s, name, mode, sync): s.name, s.mode, s.sync, s.states = f"{D}/{name}.db", mode, sync, [{}]; s.old = []
    def open(s):
        s.db = sqlite3.connect(s.name, isolation_level=None, check_same_thread=False)
        for p in (f"journal_mode={s.mode}", f"synchronous={s.sync}", "wal_autocheckpoint=30", "cache_size=50"): s.db.execute("pragma " + p).fetchall()
        s.db.execute("create table if not exists t(id integer primary key, v blob)"); s.db.execute("create index if not exists i on t(v)")
    def check(s, when):
        try:
            s.open(); r = s.db.execute("pragma integrity_check").fetchall(); need(r == [("ok",)], when, s.name, r)
            now = dict(s.db.execute("select id, v from t")); s.db.close()
        except sqlite3.Error as e: need(False, when, s.name, repr(e))
        if now not in s.states and now in s.old: print("It is the state", len(s.old) - s.old.index(now), "before the confirmed one")
        need(now in s.states, when, s.name, f"{len(now)} rows, {sum(1 for k in s.states[0] if s.states[0][k] != now.get(k))} rows of the last confirmed state are missing or different; {len(s.states) - 1} states were not confirmed")
        s.states = [now]
    def hear(s, what, *x):
        if what == "try":
            new = dict(s.states[-1])
            for k, v in x[0]:
                if v is None: new.pop(k, 0)
                else: new[k] = v
            s.states.append(new)
        else: s.old = s.old[-9:] + s.states[:-1]; s.states = s.states[-1:]
    def step(s, r):
        c = s.db; l = [(r.randrange(120), None if r.random() < .2 else r.randbytes(r.choice([10, 300, 3000]))) for _ in range(r.choice([1, 1, 2, 10]))]
        c.execute("begin immediate")
        for k, v in l:
            if v is None: c.execute("delete from t where id=?", (k,))
            else: c.execute("insert or replace into t values(?,?)", (k, v))
        s.say("try", l); c.execute("commit"); s.say("safe")
class Files(Part):
    """A log that is added to, a file replaced as a whole, and two counters written one after the other."""
    name = "files"
    def __init__(s): s.log = b""; s.safe = 0; s.whole = [b""]; s.a = s.b = 0
    def open(s): pass
    def check(s, when):
        rd = lambda n: open(f"{D}/{n}", "rb").read() if os.path.exists(f"{D}/{n}") else b""
        l = rd("log"); need(len(l) >= s.safe, when, "log: confirmed", s.safe, "bytes, there are", len(l)); need(s.log.startswith(l), when, "log: wrong contents"); s.log = l; s.safe = len(l)
        w = rd("whole"); need(w in s.whole, when, "replaced file: neither the old nor the new one,", len(w), "bytes"); s.whole = [w]
        a, b = int(rd("a") or 0), int(rd("b") or 0); # The last cut may have come between the two, and this one again.
        need((a, b) in ((s.a, s.b), (s.a + 1, s.b)) or s.a < b <= a <= b + 1, when, "written one after the other, but there are", a, "and", b, "and before that", s.a, "and", s.b); s.a, s.b = a, b
    def hear(s, what, *x):
        if what == "log": s.log += x[0]
        elif what == "log safe": s.safe = len(s.log)
        elif what == "log empty": s.safe = 0
        elif what == "whole": s.whole.append(x[0])
        elif what == "whole safe": s.whole = s.whole[-1:]
    def step(s, r):
        k = r.randrange(4)
        if k == 0 and len(s.log) < 200000:
            d = r.randbytes(r.choice([1, 100, 5000])); s.say("log", d)
            with open(D + "/log", "ab", 0) as f: f.write(d); os.fsync(f.fileno())
            s.say("log safe")
        elif k == 1:
            d = r.randbytes(r.choice([0, 50, 9000, 40000])); s.say("whole", d)
            with open(D + "/whole.new", "wb", 0) as f: f.write(d); os.fsync(f.fileno())
            os.rename(D + "/whole.new", D + "/whole"); d2 = os.open(D, os.O_RDONLY)
            try: os.fsync(d2)
            finally: os.close(d2)
            s.say("whole safe")
        elif k == 2:
            s.a += 1
            for n in "ab":
                f = os.open(f"{D}/{n}", os.O_CREAT | os.O_WRONLY); os.write(f, b"%020d" % s.a); os.close(f)
        else:
            p = f"{D}/dir{r.randrange(5)}"
            if os.path.isdir(p):
                for x in os.listdir(p): os.unlink(p + "/" + x)
                os.rmdir(p)
            else:
                os.mkdir(p)
                for i in range(r.randrange(20)):
                    with open(f"{p}/{i}", "wb") as f: f.write(r.randbytes(r.randrange(6000)))
class Count(Part):
    """A number that goes up, confirmed each time. Several of them at once save all the time."""
    def __init__(s, n): s.name = f"{D}/n{n}"; s.safe = s.most = 0
    def open(s): s.f = os.open(s.name, os.O_CREAT | os.O_RDWR)
    def check(s, when):
        n = int(open(s.name).read() or 0) if os.path.exists(s.name) else 0
        need(s.safe <= n <= s.most, when, s.name, n, "but", s.safe, "was confirmed and", s.most, "written"); s.safe = s.most = n
    def hear(s, what):
        if what == "more": s.most += 1
        else: s.safe = s.most
    def step(s, r): s.say("more"); os.pwrite(s.f, b"%020d" % s.most, 0); os.fsync(s.f); s.say("safe")
class Mapped(Count):
    """The same through a mapped file: a number in each of its pages, written one page after the other."""
    pages = 5
    def open(s):
        s.f = os.open(s.name, os.O_CREAT | os.O_RDWR); os.ftruncate(s.f, s.pages * 4096); s.m = mmap.mmap(s.f, s.pages * 4096)
    def check(s, when):
        l = [0] * s.pages
        if os.path.exists(s.name) and os.path.getsize(s.name):
            b = open(s.name, "rb").read(); l = [int.from_bytes(b[i * 4096:i * 4096 + 8], "little") for i in range(s.pages)]
        # Not confirmed ones may be there page by page.
        need(all(s.safe <= n <= s.most for n in l), when, s.name, l, "but", s.safe, "was confirmed and", s.most, "written"); s.safe = min(l); s.most = max(l)
        with open(s.name, "wb") as f: f.write(b"".join(s.most.to_bytes(4096, "little") for _ in l))
    def step(s, r):
        s.say("more")
        for i in range(s.pages): s.m[i * 4096:i * 4096 + 8] = s.most.to_bytes(8, "little")
        s.m.flush(); s.say("safe")
def work(parts, seeds, out):
    """In the process that may die. It ends with the first error."""
    lock = threading.Lock(); pipe = os.fdopen(out, "wb", 0); stop = threading.Event()
    def one(i, x, r):
        def tell(m):
            with lock: pickle.dump((i, m), pipe)
        x.tell = tell
        try:
            x.open()
            while not stop.is_set(): x.step(r); tell(None)
        except (OSError, sqlite3.Error): pass
        stop.set()
    ts = [threading.Thread(target=one, args=(i, x, random.Random(s))) for i, x, s in zip(range(len(parts)), parts, seeds)]
    [t.start() for t in ts]; [t.join() for t in ts]
many, seed = int(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else random.randrange(1 << 30)
print("numbers from", seed, flush=True); r = random.Random(seed); steps = tries = alone = died = forgot = 0
def told(): w = open("/dev/store").read().split(); return int(w[w.index("forgot") + 1])
order("on"); need(state().startswith("on"), "this is not a disk whose power can be cut:", repr(state()[:40]))
os.makedirs(D, exist_ok=True); do("format vda erase"); do("open vda"); do("create vda:data"); do("mount vda:data /data")
parts = [Base("wal", "wal", "full"), Base("del", "delete", "extra"), Base("trunc", "truncate", "full"), Files()] + [Count(i) for i in range(4)] + [Mapped(4)]; start = time.monotonic()
for x in parts: x.check("new")
for n in range(1, many + 1):
    now = r.sample(parts, r.choice([1, 2, 4, 9])); seeds = [r.randrange(1 << 30) for _ in now]
    order(f"cut {r.choice([5, 40, 150]) * r.random() + 1:.0f} {r.randrange(1 << 30)}")
    a, b = os.pipe(); pid = os.fork()
    if pid == 0:
        try: os.close(a); work(now, seeds, b)
        finally: os._exit(0)
    os.close(b)
    with os.fdopen(a, "rb") as f:
        while True:
            try: i, m = pickle.load(f)
            except (EOFError, pickle.UnpicklingError): break
            if m is None: steps += 1
            else: now[i].hear(*m); tries += m[0] in ("try", "log", "whole")
    end = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]); need(end in (0, -signal.SIGBUS), "the working process ended with", end); died += end != 0
    s = state(); need(s.startswith("off"), "the power should be off after an error:", s)
    forgot += told(); do("close vda drop"); order("on"); when = f"after cut {n} ({s})"
    try: do("open vda"); do("mount vda:data /data"); do("check vda")
    except OSError as e: need(False, when, e)
    for x in parts: x.check(when)
    if n % 500 == 0 or n in (1, 10, 50, 100, 200, 300, 400): print(f"{n} cuts, {steps} steps, {time.monotonic() - start:.0f} s, {free()} MB of memory free", flush=True)
need(state().endswith(f" {many} cuts"), "the disk counted", state())
need(forgot > 0 or "trim=0" not in open("/proc/cmdline").read(), "the disk was never told what is free")
print(f"CUTS PASS, {many} cuts, {steps} steps, {tries} of them to be confirmed, nothing lost, {forgot} free blocks forgotten, {time.monotonic() - start:.0f} s")
