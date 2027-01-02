#!/usr/bin/python3
# A machine whose whole system is a hundred bytes: it sets a clock of Microsoft's interface
# and counts how often it rings. The memory it starts in is not empty, for it is a system
# after a restart: there is still a message that nobody has read, and the word that says that
# the end of an interrupt need not be told. Both have to be gone when it names those pages.
#
# Then how fast it rings: as fast as it can be for a machine that is awake or has other things
# to do, and 64 times a second for one that only its clock wakes. Both for a clock that rings
# again by itself and for one that is asked for each time, as the systems do it in turn.
import ctypes, fcntl, mmap, os, struct, sys, threading, time
MAKE, RUN, INTERRUPT, RESTART = 0xf501, 0xf503, 0xf504, 0xf505; PC = 1 << 16; SLOT = 0x4000_0000_0000
MESSAGES, WORD, COUNT = 0x9000, 0xa000, 0x500
C = ctypes.CDLL(None, use_errno=True); C.mmap.restype = ctypes.c_void_p
def memory(at, size):
    if C.mmap(ctypes.c_void_p(SLOT + at), ctypes.c_size_t(size), 7, 0x32, -1, ctypes.c_long(0)) != SLOT + at: raise OSError(ctypes.get_errno(), "no memory")
def put(at, b): ctypes.memmove(SLOT + at, b, len(b))
def get(at): return ctypes.c_uint32.from_address(SLOT + at).value
def register(n, x): return b"\x66\xb9" + struct.pack("<I", n) + b"\x66\xb8" + struct.pack("<I", x) + b"\x66\x31\xd2\x0f\x30"
# Its own controller on; who it is; the word, the messages, where they ring, how often, and go.
# What time it is, and a thousandth of a second later the clock is to ring.
soon = bytes.fromhex("66 b9 20 00 00 40  0f 32  66 05 10 27 00 00  66 83 d2 00  66 b9 b1 00 00 40  0f 30")
begin = b"\xbc\x00\x60" + b"".join(register(*r) for r in ((0x1b, 0xfee00d00), (0x80f, 0x1ff), (0x40000000, 1), (0x40000073, WORD | 1), (0x40000083, MESSAGES | 1), (0x40000093, 0x40)))
start = begin + register(0x400000b1, 10000) + register(0x400000b0, 0x3000b) + b"\xfb"
once = begin + register(0x400000b0, 0x30008) + soon + b"\xfb"
sleep, work = b"\xf4\xeb\xfd", b"\x90\xeb\xfd"
end = register(0x40000070, 0)
# One more; the message is read; is there another; its end, if it has to be told.
counts = bytes.fromhex("66 ff 06 00 05  66 c7 06 00 93 00 00 00 00")
rings = register(0x40000084, 0) + bytes.fromhex("66 0f ba 36 00 a0 00  72") + bytes([len(end)]) + end + b"\xcf"
memory(0, 1 << 20); memory(0xfffff000, 4096)
fd = os.open("/dev/bucket", os.O_RDWR); fcntl.ioctl(fd, MAKE, PC | 1)
def run():
    r = (ctypes.c_uint64 * 64)()
    while True:
        fcntl.ioctl(fd, RUN, r, True)
        if r[2] not in (0, 6): print("came out:", r[2:7], flush=True)
threading.Thread(target=run, daemon=True).start()
def count():
    a, t = get(COUNT), time.monotonic(); time.sleep(1)
    return (get(COUNT) - a) / (time.monotonic() - t)
def disturb():
    while disturbed: fcntl.ioctl(fd, INTERRUPT, struct.pack("<QQ", 0xfee00000, 0x41)); time.sleep(.02)
rate = {}
for name, system, message, word in (("empty", start + sleep, 0, 0), ("a message left", start + sleep, 0x80000010, 0), ("a word left", start + sleep, 0, 1), ("both", start + work, 0x80000010, 1),
        ("each asked for", once + sleep, 0, 0), ("each asked for, awake", once + work, 0, 0)):
    fcntl.ioctl(fd, RESTART, 0); time.sleep(.2)
    put(0, bytes(1 << 16)); put(0x7000, system); put(0x7400, counts + (soon if "asked" in name else b"") + rings); put(0x7600, end + b"\xcf"); put(4 * 0x40, struct.pack("<HHHH", 0x7400, 0, 0x7600, 0)); put(0xfffffff0, b"\xea\x00\x70\x00\x00")
    put(MESSAGES + 0x300, struct.pack("<I", message)); put(WORD, struct.pack("<I", word))
    fcntl.ioctl(fd, RESTART, 1); t = time.monotonic()
    while get(COUNT) < 50 and time.monotonic() - t < 10: time.sleep(.01)
    print(f"{name}: {get(COUNT)} times in {time.monotonic() - t:.2f} s", flush=True)
    if get(COUNT) < 50: print("TICKS FAIL"); sys.stdout.flush(); os._exit(1)
    if name in ("empty", "each asked for"):
        time.sleep(.5); rate["asleep", name] = count()
        disturbed = True; threading.Thread(target=disturb).start(); time.sleep(.2); rate["disturbed", name] = count(); disturbed = False
        for _ in range(5): # a slow computer takes a moment to calm down
            time.sleep(.5); rate["asleep again", name] = count()
            if rate["asleep again", name] < 80: break
    elif system.endswith(work): rate["awake", name] = count()
print("times a second:", ", ".join(f"{k} {v:.0f}" for (k, _), v in rate.items()), flush=True)
if not all(30 < v < 80 if "asleep" in k else v > 90 for (k, _), v in rate.items()): print("TICKS FAIL"); sys.stdout.flush(); os._exit(1)
print("TICKS PASS", flush=True); os._exit(0)
