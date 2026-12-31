#!/usr/bin/python3
# What a program has written is there for the next one, also when it is killed while it writes: so
# the plug of a PC is pulled. Many threads write and make holes, each in its own part of a file,
# and say in memory that all share what they begin and what is done. One that was under way may
# be there or not, each block of 512 bytes for itself.
# usage: killed.py [seconds] [first random number]
import ctypes, mmap, os, random, signal, struct, sys, threading, time
def do(c):
    with open("/dev/store", "w") as f: f.write(c)
C = ctypes.CDLL(None, use_errno=True); C.fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_long, ctypes.c_long]
seconds = float(sys.argv[1]) if len(sys.argv) > 1 else 30
seed = int(sys.argv[2]) if len(sys.argv) > 2 else random.randrange(1 << 30)
print("numbers from", seed, flush=True); r = random.Random(seed); start = time.monotonic()
B, THREADS, PART, MOST = 512, 24, 32768, 4000 # blocks of each thread: 16 MB; orders in one round
HEAD, ORDER = struct.Struct("<QQ"), struct.Struct("<QQQ"); ROOM = HEAD.size + MOST * ORDER.size
said = mmap.mmap(-1, THREADS * ROOM) # of each thread: begun, done; then its orders: block, how many, what
have = {}; stamp = 1; rounds = orders = halves = 0
do("format vda erase"); do("open vda"); do("create vda:one"); os.makedirs("/v", exist_ok=True); do("mount vda:one /v")
f = os.open("/v/f", os.O_RDWR | os.O_CREAT); os.ftruncate(f, B * PART * THREADS)
def block(x): return x.to_bytes(8, "little") * (B // 8)
def work(t, first, seed):
    r = random.Random(seed); at = t * ROOM; lot = first
    for n in range(MOST):
        many = r.choice([1, 7, 8, 8, 64, 256, 2000]); a = t * PART + r.randrange(PART - many)
        if r.random() < .5: a &= ~7
        hole = r.random() < .15
        ORDER.pack_into(said, at + HEAD.size + n * ORDER.size, a, many, 0 if hole else lot); struct.pack_into("<Q", said, at, n + 1)
        if hole: # as a PC's keeper does it: zeros at both ends, whole pages in between
            i, j = (a + 7) // 8 * 8, (a + many) // 8 * 8
            if i >= j: os.pwrite(f, bytes(B * many), B * a)
            else:
                if i > a: os.pwrite(f, bytes(B * (i - a)), B * a)
                if j < a + many: os.pwrite(f, bytes(B * (a + many - j)), B * j)
                C.fallocate(f, 3, B * i, B * (j - i))
        else:
            b = block(lot) * many; k = r.randrange(1, len(b))
            if os.pwritev(f, [b[:k], b[k:]], B * a) != len(b): os._exit(9)
        struct.pack_into("<Q", said, at + 8, n + 1); lot += THREADS
def look(which):
    for n, could in which:
        b = os.pread(f, B, B * n)
        if not any(b == block(x) for x in could):
            raise SystemExit(f"KILLED FAIL round {rounds}: block {n} is {b[:16].hex()} .. {b[-8:].hex()}, not {could}")
        have[n] = int.from_bytes(b[:8], "little")
while time.monotonic() - start < seconds or rounds < 3:
    rounds += 1; said[:] = bytes(len(said)); s = r.randrange(1 << 30)
    p = os.fork()
    if p == 0:
        for t in range(THREADS): threading.Thread(target=work, args=(t, stamp + t, s + t)).start()
        time.sleep(100); os._exit(0)
    time.sleep(r.choice([.02, .05, .1, .3]) * (1 + r.random())); os.kill(p, signal.SIGKILL); os.waitpid(p, 0)
    touched = {}
    for t in range(THREADS):
        begun, done = HEAD.unpack_from(said, t * ROOM); orders += done
        for n in range(begun):
            a, many, x = ORDER.unpack_from(said, t * ROOM + HEAD.size + n * ORDER.size)
            for b in range(a, a + many): touched[b] = (x,) if n < done else (touched.get(b, (have.get(b, 0),))[0], x)
        halves += begun - done
    look(touched.items()); stamp += THREADS * MOST
os.close(f); do("check vda data"); do("close vda"); do("open vda"); do("mount vda:one /v"); f = os.open("/v/f", os.O_RDWR)
look([(n, (x,)) for n, x in list(have.items())])
if orders < 100 * rounds or halves < rounds: raise SystemExit(f"KILLED FAIL only {orders} orders, {halves} under way")
print(f"KILLED PASS, {rounds} times, {orders} orders, {halves} were under way, {len(have)} blocks")
