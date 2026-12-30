#!/usr/bin/python3
# Programs whose threads all end at the same time, each of them waiting for the
# disk in the middle of it: the zero that the kernel writes for whoever waits for a
# thread goes into a page that is still on the disk. Overwrites the disk.
import ctypes, mmap, os, platform, signal, subprocess, sys, threading, time
C = ctypes.CDLL(None, use_errno=True); X86 = platform.machine() == "x86_64"; D = "/tmp/ends"; THREADS, ROUNDS = 6, 40
def tid_address(a): C.syscall(ctypes.c_long(218 if X86 else 96), ctypes.c_void_p(a))
def need(ok, what=""):
    if not ok: print("ENDS FAIL", what); sys.exit(1)
def do(c):
    with open("/dev/store", "w") as f: f.write(c)
def fresh():
    "the same disk, and nothing of it in memory"
    do("close vda"); do("open vda"); do(f"mount vda:data {D}")
def one(k, how):
    f = os.open(D + "/pages", os.O_RDONLY); m = C.mmap; m.restype = ctypes.c_void_p; m.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]
    a = m(None, 4096 * 64 * THREADS, 3, 2, f, 4096 * 64 * THREADS * k); there = threading.Barrier(THREADS)
    def go(i):
        tid_address(a + 4096 * 64 * i); there.wait()
        if how == "one by one": C.syscall(ctypes.c_long(60 if X86 else 93), ctypes.c_long(0))
        if i == 0:
            if how == "killed": os.kill(os.getpid(), signal.SIGKILL)
            os._exit(7)
        time.sleep(9)
    for i in range(1, THREADS): threading.Thread(target=go, args=(i,), daemon=True).start()
    go(0)
os.makedirs(D, exist_ok=True); do("format vda erase"); do("open vda"); do("create vda:data"); do(f"mount vda:data {D}")
with open(D + "/pages", "wb") as f: [f.write(bytes([7]) * (4096 * 64 * THREADS)) for _ in range(ROUNDS)]
t = time.monotonic()
for how, want in (("all at once", 7 << 8), ("killed", 9), ("one by one", 0)):
    fresh(); left = {}
    for k in range(ROUNDS):
        p = os.fork()
        if p == 0: one(k, how)
        left[p] = k
    end = time.monotonic() + 15
    while left and time.monotonic() < end:
        p, s = os.waitpid(-1, os.WNOHANG)
        if p: need(s == want, f"{how}: ended with {s:#x}"); del left[p]
        else: time.sleep(.01)
    need(not left, f"{how}: {len(left)} of {ROUNDS} programs never end")
print(f"ENDS PASS, {3 * ROUNDS} programs with {THREADS} threads each in {time.monotonic() - t:.1f} s")
