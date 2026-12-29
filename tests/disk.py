#!/usr/bin/python3
# The raw disk /dev/vda: what is written comes back, in any order and size.
# Overwrites the disk.
import os, random, threading, time
def need(ok, what=""):
    if not ok: raise SystemExit(f"DISK FAIL {what}")
def speed(f, n):
    t = time.monotonic(); f(); return n / (time.monotonic() - t)
d = os.open("/dev/vda", os.O_RDWR); n = os.lseek(d, 0, 2); b = os.urandom(1 << 20)
def fill(): [need(os.pwrite(d, b, i << 20) == 1 << 20) for i in range(64)]; os.fsync(d)
w = speed(fill, 64); r = speed(lambda: [need(os.pread(d, 1 << 20, i << 20) == b, "large") for i in range(64)], 64)
for _ in range(200):
    o = random.randrange(n - 70000); x = os.urandom(random.randrange(1, 70000)); need(os.pwrite(d, x, o) == len(x)); need(os.pread(d, len(x), o) == x, f"{len(x)} bytes at {o}")
f = 1e6 / speed(lambda: [(os.pwrite(d, b[:4096], i * 4096), os.fsync(d)) for i in range(200)], 200)
def work(k):
    f = os.open("/dev/vda", os.O_RDWR)
    for i in range(300): o = (k * 1000 + i) * 8192 + (1 << 30); x = bytes([k]) * 8192; os.pwrite(f, x, o); need(os.pread(f, 8192, o) == x, "side by side")
ts = [threading.Thread(target=work, args=(k,)) for k in range(1, 17)]; [x.start() for x in ts]; [x.join() for x in ts]
for k in range(1, 17): need(os.pread(d, 300 * 8192, (k * 1000) * 8192 + (1 << 30)) == bytes([k]) * 300 * 8192, "after")
need(os.pread(d, 10, n) == b"" and len(os.pread(d, 10, n - 5)) == 5, "end")
try: os.pwrite(d, b"x", n); need(False, "wrote past the end")
except OSError: pass
print(f"DISK PASS, writes {w:.0f} MB/s, reads {r:.0f} MB/s, {f:.0f} us for a small safe write")
