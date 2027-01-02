# A file on a disk can have the contents of a file of the system without a copy, until
# somebody changes it. A bucket's own system is made of such files (docs/BUCKETS.md).
import ctypes, fcntl, hashlib, mmap, os, random, signal, struct, subprocess, sys, time
LEND, LENT = 0xf701, 0xf702; EINVAL, EPERM = 22, 1; BIG = "/usr/local/bin/node" if os.path.exists("/usr/local/bin/node") else os.path.realpath("/usr/bin/python3")
def store(c):
    with open("/dev/store", "w") as f: f.write(c)
def fails(what, *codes):
    try: what()
    except OSError as e: assert e.errno in codes, (e, codes); return
    raise AssertionError("that should not work")
def lent(p):
    with open(p, "rb") as f: return struct.unpack("II", fcntl.ioctl(f, LENT, bytes(8)))
def lend(p, of):
    with open(p, "ab") as f, open(of, "rb") as s: fcntl.ioctl(f, LEND, s.fileno())
    os.chmod(p, os.stat(of).st_mode & 0o7777)
def read(p):
    with open(p, "rb") as f: return f.read()
def used(): return int(next(l for l in open("/dev/store") if " vda:v " in l).split("used ")[1].split()[0])
def again(): store("unmount /v"); store("close vda"); store("open vda"); store("mount vda:v /v")
store("format vda"); store("open vda"); store("create vda:v"); os.makedirs("/v", exist_ok=True); store("mount vda:v /v"); os.chdir("/v")
first, whole = lent(BIG), read(BIG); N = len(whole); assert first[0] and first[1], first
before = used(); lend("a", BIG); os.sync(); assert lent("a") == first and read("a") == whole and used() - before < 20, (lent("a"), used(), before)
s = os.stat("a"); assert s.st_size == N and s.st_blocks * 512 >= N and s.st_rdev == 0, s
assert subprocess.run(["/v/a", "--version"], capture_output=True).stdout == subprocess.run([BIG, "--version"], capture_output=True).stdout != b""       # it is a program
os.chdir("/"); again(); os.chdir("/v"); assert lent("a") == first and read("a") == whole; print("lent, and still so after closing the disk", flush=True)

# Every way to change one gives it its own contents, whole, and leaves the system as it is.
def at(p, off, b):
    with open(p, "r+b") as f: f.seek(off); f.write(b)
def by_map(p, off, b):
    with open(p, "r+b") as f, mmap.mmap(f.fileno(), 0) as m: m[off:off + len(b)] = b
def punch(p, off, n):
    with open(p, "r+b") as f: assert ctypes.CDLL(None, use_errno=True).fallocate(f.fileno(), 3, ctypes.c_long(off), ctypes.c_long(n)) == 0
def both(p, w): os.sync(); assert lent(p) == (0, 0) and read(p) == w, p; assert read(BIG) == whole, "the system itself has changed"
X = b"x" * 5000; model = lambda off, b: whole[:off] + b + whole[off + len(b):]
lend("w", BIG); at("w", 12345, X); both("w", model(12345, X))
lend("m", BIG); by_map("m", N - 7000, X); both("m", model(N - 7000, X))
lend("e", BIG); open("e", "ab").write(X); both("e", whole + X)
lend("p", BIG); punch("p", 5000, 9000); both("p", model(5000, bytes(9000)))
for n in (0, 1, 4096, 100001, N, N + 9999): lend("t%d" % n, BIG); os.truncate("t%d" % n, n); both("t%d" % n, (whole + bytes(9999))[:n])
open("o", "wb").close(); lend("o", BIG); open("o", "wb").write(b"new"); both("o", b"new")
print("changed in nine ways", flush=True)
# Who reads it by a map sees the change, as with any file.
lend("s", BIG); f = open("s", "rb"); m = mmap.mmap(f.fileno(), 0, prot=mmap.PROT_READ); assert m[:] == whole; at("s", 50000, X); assert m[:] == model(50000, X), "an old page is still seen"; m.close(); f.close()
# What belongs to the name and not to the contents leaves them lent; so do other names and copies of the volume.
lend("n", BIG); os.chmod("n", 0o600); os.utime("n", (1, 2)); os.chown("n", 7, 8); os.link("n", "n2"); os.rename("n", "n3"); assert lent("n2") == lent("n3") == first and os.stat("n3").st_uid == 7
store("snapshot vda:v vda:v@s"); store("copy vda:v@s vda:c"); os.makedirs("/c", exist_ok=True); store("mount vda:c /c"); at("/c/n2", 0, X); assert read("/c/n3") == model(0, X) and read("n3") == whole and lent("n3") == first
store("unmount /c"); store("delete vda:c"); store("delete vda:v@s")
lend("n3", BIG); assert lent("n3") == first                            # once more: what a bucket does after an update
# Refused: where something is already, what is not of the system, and for anybody but root.
open("full", "w").write("x"); fails(lambda: lend("full", BIG), EINVAL); open("empty", "w").close(); fails(lambda: lend("empty", "w"), EINVAL); open("/tmp/x", "w").write("y"); fails(lambda: lend("empty", "/tmp/x"), EINVAL); assert read("full") == b"x"
os.chmod("empty", 0o666); pid = os.fork()
if pid == 0:
    os.setgid(7); os.setuid(7)
    try: lend("empty", BIG)
    except PermissionError: os._exit(0)
    os._exit(1)
assert os.waitpid(pid, 0)[1] == 0
# Many readers and writers at once.
for r in range(3):
    lend("many", BIG) if r == 0 else (os.remove("many"), lend("many", BIG)); pids = []
    for k in range(6):
        pid = os.fork()
        if pid == 0:
            q = random.Random(k + 10 * r); ok = True
            if k < 2: at("many", 4096 * (100 + k), bytes([65 + k]) * 4096)
            else:
                for _ in range(200): n = q.randrange(N // 4096 - 300) + 200; ok &= os.pread(os.open("many", os.O_RDONLY), 4096, 4096 * n) == whole[4096 * n:4096 * n + 4096]; os.closerange(3, 300)
            os._exit(not ok)
        pids.append(pid)
    assert all(os.waitpid(p, 0)[1] == 0 for p in pids); both("many", whole[:409600] + b"A" * 4096 + b"B" * 4096 + whole[409600 + 8192:])
os.chdir("/"); again(); assert read("/v/many")[:409600] == whole[:409600] and lent("/v/n3") == first and read("/v/w") == model(12345, X)
store("unmount /v"); store("check vda data"); store("mount vda:v /v"); print("LENT PASS")
