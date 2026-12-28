#!/usr/bin/python3
# Random numbers. Chance cannot be proven by looking at it; this finds the
# mistakes that show: repeated answers, a wrong length, a lopsided result.
import ctypes, math, os, struct, threading, time
C = ctypes.CDLL(None, use_errno=True)
def need(ok, what=""):
    if not ok: raise SystemExit(f"RANDOM FAIL {what}")
d = b"".join(os.getrandom(n) for n in (1, 63, 64, 65, 256, 4095, 4097)); need(len(d) == 8641)
t = time.monotonic(); d = open("/dev/urandom", "rb", 0).read(16 << 20); t = time.monotonic() - t; need(len(d) == 16 << 20)
# Bits, bytes and neighbouring bytes come up equally often: within 5 standard deviations.
n = len(d) * 8; ones = int.from_bytes(d, "big").bit_count(); need(abs(ones - n / 2) < 5 * math.sqrt(n) / 2, f"{ones} of {n} bits are 1")
from collections import Counter
def chi(c, cells, total):
    e = total / cells; x = sum((c.get(i, 0) - e) ** 2 / e for i in range(cells)); need(abs(x - cells) < 5 * math.sqrt(2 * cells), f"uneven: {x:.0f} for {cells}")
chi(Counter(d), 256, len(d)); chi(Counter(struct.unpack(f"<{len(d) // 2}H", d)), 65536, len(d) // 2)
# No answer comes twice: not to threads, not to a forked child, not to programs.
got = []; lock = threading.Lock()
def work():
    l = [os.getrandom(16) for _ in range(20000)]
    with lock: got.extend(l)
ts = [threading.Thread(target=work) for _ in range(4)]; [x.start() for x in ts]; [x.join() for x in ts]
r, w = os.pipe()
for _ in range(50):
    if os.fork() == 0: os.write(w, os.getrandom(16)); os._exit(0)
    os.wait()
got += [os.read(r, 16) for _ in range(50)]
AT_RANDOM = 25
for _ in range(20):
    a = os.popen("od -An -tx8 -v /proc/self/auxv").read().split(); need(any(int(a[i], 16) == AT_RANDOM for i in range(0, len(a), 2)), "no start value for programs")
    got.append(bytes.fromhex(os.popen("cat /proc/sys/kernel/random/uuid").read().strip().replace("-", "")))
need(len(set(got)) == len(got), "an answer came twice")
# Odd requests, and giving some back.
need(C.getrandom(None, 0, 0) == 0); need(C.getrandom(ctypes.c_void_p(1), 16, 0) == -1 and ctypes.get_errno() == 14); need(C.getrandom(ctypes.create_string_buffer(8), 8, 64) == -1 and ctypes.get_errno() == 22)
need(open("/dev/urandom", "wb", 0).write(b"x" * 100) == 100)
print(f"first bytes {os.getrandom(8).hex()}\nRANDOM PASS, {16 / t:.0f} MB/s")
