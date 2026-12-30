#!/usr/bin/python3
# A disk with flipped bits. What is read is right or an error, never wrong, and
# the system goes on. With the kernel option sums=off the checksums do not
# protect the rest of the code from the damage: then it only must not crash.
# Needs "vm -cutdisk". usage: damage.py ROUNDS [first random number]
import os, random, sys, time
def do(c):
    with open("/dev/store", "w") as f: f.write(c)
orders = os.open("/dev/vdb", os.O_RDWR)
def order(c): os.pwrite(orders, c.encode().ljust(4096, b"\0"), 0)
def need(ok, *what):
    if not ok: raise SystemExit("DAMAGE FAIL " + " ".join(map(str, what)))
def attempt(f, *a):
    global errors
    try: return f(*a)
    except OSError: errors += 1
def store(word): w = open("/dev/store").read().split(); return w[w.index(word) + 1]
rounds, seed = int(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else random.randrange(1 << 30)
sums = "sums=off" not in open("/proc/cmdline").read(); print("numbers from", seed, "with" if sums else "without", "checksums", flush=True)
r = random.Random(seed); errors = refused = fine = 0; start = time.monotonic()
def make():
    do("format vda erase"); do("open vda"); do("create vda:a"); os.makedirs("/a", exist_ok=True); os.makedirs("/b", exist_ok=True); do("mount vda:a /a"); have = {}
    for i in range(r.choice([5, 60, 400])):
        p = f"/{r.randrange(8)}/{i}" + "n" * r.randrange(100); os.makedirs(os.path.dirname("/a" + p), exist_ok=True); b = r.randbytes(r.choice([0, 100, 5000, 40000]))
        if r.random() < .1: os.symlink("x" * 200, "/a" + p); continue
        with open("/a" + p, "wb") as f: f.write(b)
        have[p] = b
    do("snapshot vda:a vda:a@1"); do("copy vda:a@1 vda:b"); do("mount vda:b /b")
    with open("/b/new", "wb") as f: f.write(b"new" * 3000)
    do("close vda"); order("keep"); return have
def look(d, have):
    good = 0
    def bad(e): global errors; errors += 1
    n = 0
    for p, ds, fs in os.walk(d, onerror=bad):
        for f in fs:
            n += 1
            if n > 3000: return good
            q = f"{p}/{f}"
            if attempt(os.path.islink, q): attempt(os.readlink, q); continue
            try:
                with open(q, "rb") as x: b = x.read(1 << 20)
            except OSError: bad(0); continue
            if sums and q[2:] in have: need(b == have[q[2:]], q, "is wrong"); good += 1
    return good
def half():
    "one of the two of every block of the trees is damaged, and nobody notices"
    global mended
    for again in range(2):
        order(f"half 0 {r.randrange(1 << 30)}"); do("open vda"); do("mount vda:a /a"); do("mount vda:b /b"); need(look("/a", have) == len(have) and look("/b", have) == len(have), "files are missing or cannot be read")
        os.sync(); os.mkdir(f"/b/more{again}"); do("check vda data"); need(errors == 0 and "failed" not in open("/dev/store").read(), "after half of the trees"); mended += int(store("mended")); do("check vda data"); do("close vda")
mended = 0
for n in range(rounds):
    if n % 10 == 0:
        was = errors; have = make(); errors = 0
        if sums: half(); need(mended > 0, "nothing was put right"); order("keep")
        errors += was
    order("back"); bits = r.choice([1, 1, 5, 50, 500]); order(f"flip {bits} {r.randrange(1 << 30)}")
    try: do("open vda")
    except OSError as e: need(bits > 5 or not sums, "one wrong bit, and the disk cannot be opened:", e); refused += 1; continue
    was = errors
    for v in "ab": attempt(do, f"mount vda:{v} /{v}")
    for v in "ab": fine += look("/" + v, have) if os.path.ismount("/" + v) or os.listdir("/" + v) else 0
    # The trees survive that, so at most one page of one file is lost, in both volumes.
    if bits == 1 and sums: need(errors - was <= 2 and "failed" not in open("/dev/store").read(), f"one wrong bit, and {errors - was} errors")
    for i in range(r.randrange(20)): # further work on it
        k = r.randrange(6); p = f"/{r.choice('ab')}/{r.randrange(8)}"
        if k == 0: attempt(os.mkdir, p + f"/d{i}")
        elif k == 1:
            for x in (attempt(os.listdir, p) or [])[:5]: attempt(os.unlink, p + "/" + x)
        elif k == 2:
            for x in (attempt(os.listdir, p) or [])[:5]:
                if not attempt(os.path.isdir, p + "/" + x): attempt(lambda: os.close(os.open(p + "/" + x, os.O_WRONLY | os.O_NOFOLLOW | os.O_TRUNC)))
        elif k == 3: attempt(do, f"snapshot vda:a vda:a@x{i}")
        elif k == 4: attempt(do, r.choice(["delete vda:a@1", "delete vda:b", "delete vda:a@x3", "check vda"]))
        else: attempt(lambda: open(f"{p}/new{i}", "wb").write(b"x" * 9000))
    attempt(do, "check vda"); do("close vda drop")
print(f"DAMAGE PASS, {rounds} disks, {refused} not opened, {errors} errors reported, {mended} blocks put right, {fine} files read and right, {time.monotonic() - start:.0f} s")
