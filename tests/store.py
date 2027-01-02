#!/usr/bin/python3
# Our file system against a model of it in memory: random changes, and after
# each round everything must read the same, also after closing the disk and
# opening it again. The kernel compares its own books as well ("check").
# Usage: store.py [seconds] [first random number]
import errno, os, random, shutil, stat, sys, time
D = "/data"
def do(c):
    with open("/dev/store", "w") as f: f.write(c)
def need(ok, *what):
    if not ok: raise SystemExit("STORE FAIL " + " ".join(map(str, what)))
class File:
    def __init__(s): s.data = bytearray(); s.links = 0; s.mode = 0o644
model = {}  # path -> File, None for a folder, or a string for a link
def under(p): return [q for q in model if q.startswith(p + "/")]
def folders(): return [""] + [p for p, x in model.items() if x is None]
def files(): return [p for p, x in model.items() if isinstance(x, File)]
def new(r):
    n = r.choice(["a", "b", "c", "dd", "x" * r.randrange(1, 255), str(r.randrange(200))])
    return r.choice(folders()) + "/" + n
SIZES = [0, 1, 100, 4095, 4096, 4097, 9000, 70000, 600000]
def step(r):
    k = r.randrange(100); p = new(r); f = r.choice(files() or [None])
    if k < 14 and p not in model:
        fd = os.open(D + p, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644); os.close(fd); x = File(); x.links = 1; model[p] = x
    elif k < 20 and p not in model and len(p) < 2000: os.mkdir(D + p); model[p] = None
    elif k < 23 and p not in model:
        t = "/t" * r.randrange(1, 1500); os.symlink(t, D + p); model[p] = t
    elif k < 27 and f and p not in model: os.link(D + f, D + p); model[p] = model[f]; model[f].links += 1
    elif k < 58 and f:
        x = model[f]; n = r.choice(SIZES) + r.randrange(3); at = min(r.randrange(len(x.data) + 1) + (r.randrange(300000) if r.random() < .1 else 0), 3 << 20)
        if r.random() < .3: at = at // 4096 * 4096
        d = r.randbytes(n) if r.random() < .5 else bytes([r.randrange(256)]) * n
        if r.random() < .3:
            with open(D + f, "ab") as o: o.write(d)
            at = len(x.data)
        else:
            fd = os.open(D + f, os.O_WRONLY); need(os.pwrite(fd, d, at) == n, "short write"); os.close(fd)
        if n:
            if at > len(x.data): x.data += bytes(at - len(x.data))
            x.data[at:at + n] = d
    elif k < 66 and f:
        x = model[f]; n = r.choice([0, len(x.data) // 2, r.randrange(len(x.data) + 5000)]); os.truncate(D + f, n)
        if n < len(x.data): del x.data[n:]
        else: x.data += bytes(n - len(x.data))
    elif k < 69 and f:
        import mmap
        x = model[f]
        if x.data:
            with open(D + f, "r+b") as o, mmap.mmap(o.fileno(), 0) as m:
                for _ in range(r.randrange(1, 6)):
                    at = r.randrange(len(x.data)); d = r.randbytes(min(r.randrange(1, 9000), len(x.data) - at)); m[at:at + len(d)] = d; x.data[at:at + len(d)] = d
                    if r.random() < .2: os.sync()
    elif k < 71 and f:
        import ctypes
        x = model[f]; at = r.randrange(len(x.data) + 1); n = r.randrange(1, 50000); fd = os.open(D + f, os.O_RDWR)
        c = ctypes.CDLL(None, use_errno=True); need(c.fallocate(fd, 3, ctypes.c_long(at), ctypes.c_long(n)) == 0, "hole", ctypes.get_errno()); os.close(fd)
        e = min(at + n, len(x.data)); x.data[at:e] = bytes(e - at)
    elif k < 80:
        q = r.choice(list(model) or [None])
        if q is None: return
        x = model[q]
        if x is None:
            try: os.rmdir(D + q); need(not under(q), "removed a full folder"); del model[q]
            except OSError as e: need(e.errno == errno.ENOTEMPTY and under(q), "rmdir", e)
        else:
            os.unlink(D + q); del model[q]
            if isinstance(x, File): x.links -= 1
    elif k < 92:
        q = r.choice(list(model) or [None])
        if q is None or p == q or p.startswith(q + "/"): return
        x, y = model[q], model.get(p, 0)
        try: os.rename(D + q, D + p)
        except OSError as e:
            bad = p in model and ((y is None) != (x is None) or y is None and under(p)) or len(D + p) > 4000
            need(bad, "rename", q, p, e); return
        if isinstance(x, File) and y is x: return
        need(not (p in model and ((y is None) != (x is None) or y is None and under(p))), "rename should fail", q, p)
        if isinstance(y, File): y.links -= 1
        for s in under(q): model[p + s[len(q):]] = model.pop(s)
        model[p] = model.pop(q)
    elif k < 94 and f: m = r.randrange(0o1000) | 0o600; os.chmod(D + f, m); model[f].mode = m
    elif k < 96 and f: fd = os.open(D + f, os.O_RDONLY); os.fsync(fd); os.close(fd)
    elif k < 98 and f: # open, but without a name
        x = model[f]; fd = os.open(D + f, os.O_RDWR); os.unlink(D + f); del model[f]; x.links -= 1
        if r.random() < .5: os.sync()
        os.pwrite(fd, b"still there", 5); x.data += bytes(max(0, 16 - len(x.data))); x.data[5:16] = b"still there"
        need(os.pread(fd, 1 << 26, 0) == x.data, "a file without a name"); os.close(fd)
def compare(when):
    seen = set()
    for d, ds, fs in os.walk(D):
        for n in ds + fs:
            p = (d + "/" + n)[len(D):]; seen.add(p); need(p in model, when, "unexpected", p); x = model[p]; s = os.lstat(D + p)
            if x is None: need(stat.S_ISDIR(s.st_mode), when, p); need(s.st_nlink == 2 + sum(1 for q in under(p) if "/" not in q[len(p) + 1:] and model[q] is None), when, "links of", p, s.st_nlink)
            elif isinstance(x, str): need(os.readlink(D + p) == x, when, "link", p)
            else:
                need(s.st_size == len(x.data) and s.st_nlink == x.links and s.st_mode & 0o7777 == x.mode, when, p, s, len(x.data), x.links)
                with open(D + p, "rb") as f: b = f.read()
                if b != x.data: i = next(i for i in range(len(b)) if b[i] != x.data[i]); need(False, when, p, "differs at", i, "of", len(b))
    need(seen == set(model), when, "missing", set(model) - seen)
seconds = float(sys.argv[1]) if len(sys.argv) > 1 else 40
seed = int(sys.argv[2]) if len(sys.argv) > 2 else random.randrange(1 << 30)
print("numbers from", seed, flush=True); r = random.Random(seed)
os.makedirs(D, exist_ok=True); do("format vda erase"); do("open vda"); do("create vda:data"); do("mount vda:data /data")
end = time.monotonic() + seconds; steps = rounds = 0
while time.monotonic() < end:
    for _ in range(r.randrange(20, 400)): step(r); steps += 1
    rounds += 1
    while sum(len(model[f].data) for f in files()) > 60 << 20 or len(model) > 600: # not too much
        for p in sorted(model, key=len, reverse=True)[:len(model) // 2 + 1]:
            x = model[p]
            if x is None: os.rmdir(D + p)
            else: os.unlink(D + p)
            if isinstance(x, File): x.links -= 1
            del model[p]
    if rounds % 3 == 0: compare("before")
    do("check vda"); do("close vda"); do("open vda"); do("mount vda:data /data"); compare("after opening again")
# The check itself must not be confused by who changes names meanwhile.
busy = os.fork()
if busy == 0:
    while True:
        for n in range(20):
            with open(f"{D}/new", "w") as f: f.write("x" * n * 999)
            os.rename(f"{D}/new", f"{D}/one{n % 3}"); os.makedirs(f"{D}/deep/{n}", exist_ok=True); os.rmdir(f"{D}/deep/{n}")
end = time.time() + 3
while time.time() < end: do("check vda")
os.kill(busy, 9); os.waitpid(busy, 0); do("check vda data")
print(open("/dev/store").read(), end="")
print(f"STORE PASS, {steps} changes, opened {rounds} times")
