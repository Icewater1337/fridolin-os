#!/usr/bin/python3
# A large file in very many pieces, as the disk of a virtual machine becomes one: written
# at random places, with holes made in it and filled again, against a model in memory. The
# disk is closed and opened in between: what one can still use may be refused then.
# usage: pieces.py [seconds] [first random number]
import ctypes, os, random, sys, time
def do(c):
    with open("/dev/store", "w") as f: f.write(c)
C = ctypes.CDLL(None, use_errno=True); C.fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_long, ctypes.c_long]
seconds = float(sys.argv[1]) if len(sys.argv) > 1 else 30
seed = int(sys.argv[2]) if len(sys.argv) > 2 else random.randrange(1 << 30)
print("numbers from", seed, flush=True); r = random.Random(seed); start = time.monotonic()
P, PAGES = 4096, 60000; have = {}; rounds = 0
do("format vda erase"); do("open vda"); do("create vda:one"); os.makedirs("/v", exist_ok=True); do("mount vda:one /v")
def page(n, x): return (n << 32 | x).to_bytes(8, "little") * (P // 8)
def write(f, n): x = r.randrange(1 << 30); os.pwrite(f, page(n, x), P * n); have[n] = x
def right(f):
    for n in range(PAGES):
        want = page(n, have[n]) if n in have else bytes(P)
        if os.pread(f, P, P * n) != want: raise SystemExit(f"PIECES FAIL round {rounds}: page {n} is not as it should be")
f = os.open("/v/f", os.O_RDWR | os.O_CREAT); os.ftruncate(f, P * PAGES)
for n in r.sample(range(0, PAGES, 2), PAGES // 2): write(f, n)
while time.monotonic() - start < seconds or rounds < 3:
    rounds += 1
    for _ in range(4): # a hole, large or small; then half of it is filled, from behind or at random
        n = r.choice([50, 1000, 8000, 20000]); a = r.randrange(PAGES - n); os.fsync(f)
        if C.fallocate(f, 3, P * a, P * n): raise SystemExit(f"PIECES FAIL no hole: {ctypes.get_errno()}")
        for x in range(a, a + n): have.pop(x, 0)
        l = [x for x in range(a, a + n) if x % 2 == 0]
        for x in reversed(l) if r.random() < .5 else r.sample(l, len(l) // 2): write(f, x)
    os.close(f); do("check vda data"); do("close vda"); do("open vda"); do("mount vda:one /v"); f = os.open("/v/f", os.O_RDWR)
    if "good" not in open("/dev/store").read(): raise SystemExit("PIECES FAIL the disk: " + open("/dev/store").read())
    right(f)
print(f"PIECES PASS, {rounds} rounds, {len(have)} pieces")
