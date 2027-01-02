#!/usr/bin/python3
# Shared memory by numbers and keys ("System V"), against what its manual pages say. Also
# runs on a real Linux, as root.
import ctypes, errno, os, signal, struct, subprocess, sys, time
C = ctypes.CDLL(None, use_errno=True); C.shmat.restype = ctypes.c_void_p; C.shmat.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_int]; C.shmdt.argtypes = [ctypes.c_void_p]; C.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]; C.shmget.argtypes = [ctypes.c_int, ctypes.c_size_t, ctypes.c_int]
PAGE = 4096; CREATE, ONLY, RO, ROUND, REPLACE = 0o1000, 0o2000, 0o10000, 0o20000, 0o40000
def well(r):
    if r in (-1, 2**64 - 1): e = ctypes.get_errno(); raise OSError(e, os.strerror(e))
    return r
def get(key, size, flags=0o600): return well(C.shmget(key, size, flags))
def at(id, addr=None, flags=0): return well(C.shmat(id, addr, flags)) or 0
def off(addr): return well(C.shmdt(addr))
def ctl(id, what, b=None): return well(C.shmctl(id, what, b))
def stat(id):
    b = ctypes.create_string_buffer(256); ctl(id, 2, b); return dict(zip("key uid gid cuid cgid mode size atime dtime ctime cpid lpid nattch".split(), struct.unpack_from("<i5I24xQ3q2iQ", b)))
def no(what, f, *a):
    try: r = f(*a)
    except OSError as e: assert e.errno in (what if isinstance(what, tuple) else (what,)), (errno.errorcode[e.errno], a); return
    assert False, (r, a)
def child(f, *a):
    pid = os.fork()
    if pid == 0:
        try: f(*a); os._exit(0)
        except BaseException as e: print("in a child:", repr(e), flush=True); os._exit(1)
    return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
def poke(a, b): ctypes.memmove(a, b, len(b))
def peek(a, n): return ctypes.string_at(a, n)
if sys.argv[1:] == ["look"]: no(errno.ENOENT, get, 77, 0, 0); ctl(get(77, 5, CREATE | 0o600), 2, ctypes.create_string_buffer(256)); print("none of theirs"); sys.exit() # in a cell
if sys.argv[1:] == ["sleep"]: print("on", flush=True); time.sleep(100)
k = os.getpid() << 8; i = get(k, 5000, CREATE | ONLY | 0o640); assert get(k, 0, 0) == get(k, 5000, CREATE) == i
no(errno.EEXIST, get, k, 5000, CREATE | ONLY); no(errno.EINVAL, get, k, 5001, 0); no(errno.ENOENT, get, k + 1, 5, 0o600); no(errno.EINVAL, get, 0, 0, 0o600); assert (i2 := get(0, 1)) != (j := get(0, 1)); ctl(i2, 0); ctl(j, 0); no((errno.EINVAL, errno.EIDRM), stat, j)
s = stat(i); assert (s["key"], s["size"], s["mode"], s["nattch"], s["cpid"], s["lpid"], s["atime"]) == (k, 5000, 0o640, 0, os.getpid(), 0, 0) and abs(s["ctime"] - time.time()) < 3, s
a = at(i); b = at(i); assert a != b and a % PAGE == 0 and peek(a, 8192) == bytes(8192); poke(a + 4999, b"xy"); assert peek(b + 4999, 2) == b"xy" and stat(i)["nattch"] == 2 and stat(i)["lpid"] == os.getpid() and stat(i)["atime"]
# Children have it, other programs do not, and what ends lets go.
def mine(): assert stat(i)["nattch"] == 4; off(a); assert stat(i)["nattch"] == 3 and stat(i)["lpid"] == os.getpid() and stat(i)["dtime"]; poke(b, b"from the child")
assert child(mine) == 0 and peek(a, 14) == b"from the child" and stat(i)["nattch"] == 2
p = subprocess.Popen([sys.executable, __file__, "sleep"], stdout=subprocess.PIPE); p.stdout.readline(); assert stat(i)["nattch"] == 2; p.kill(); p.wait()
# Where: a place of one's own choice, not over something, unless asked.
off(b); c = at(i, b); assert c == b; no(errno.EINVAL, at, i, b); no(errno.EINVAL, at, i, b + 1); off(b); assert at(i, b + 77, ROUND) == b; d = at(i, b, REPLACE); assert d == b and stat(i)["nattch"] == 2; no(errno.EINVAL, at, i, None, REPLACE); no(errno.EINVAL, off, b + PAGE); no(errno.EINVAL, off, a + 1)
C.munmap(b, PAGE); assert peek(b + PAGE, 1) == b"\0"; no(errno.EINVAL, off, b + PAGE); C.munmap(b + PAGE, PAGE)
# Only to read.
r = at(i, None, RO); assert peek(r, 4) == b"from" and child(poke, r, b"x") == -signal.SIGSEGV; off(r); no(errno.EINVAL, off, r)
# Who may.
def other(groups, f):
    def go(): os.setgroups(groups); os.setresgid(77, 77, 77); os.setresuid(77, 77, 77); f()
    return child(go)
def stranger(): no(errno.EACCES, get, k, 0, 0o400); assert get(k, 0, 0) == i; no(errno.EACCES, at, i, None, RO); no(errno.EACCES, stat, i); no(errno.EPERM, ctl, i, 0)
def friend(): off(at(i, None, RO)); no(errno.EACCES, at, i); assert stat(i)["mode"] == 0o640; no(errno.EPERM, ctl, i, 0)
assert other([], stranger) == 0 and other([0], friend) == 0
ctl(i, 1, ctypes.create_string_buffer(struct.pack("<i5I", 0, 77, 78, 0, 0, 0o666) + bytes(100))); s = stat(i); assert (s["uid"], s["gid"], s["cuid"], s["mode"], s["key"]) == (77, 78, 0, 0o666, k), s
# It goes when nobody has it any more; until then those who know the number can still come.
def owner(): off(at(i)); ctl(i, 0)
assert other([], owner) == 0; s = stat(i); assert s["mode"] == 0o1666 and s["key"] == 0 and s["nattch"] == 1, s; no(errno.ENOENT, get, k, 0, 0); e = at(i); assert peek(e, 4) == b"from"; off(a); off(e); no((errno.EINVAL, errno.EIDRM), stat, i); no((errno.EINVAL, errno.EIDRM), at, i)
def leaves(): at(j); ctl(j, 0); assert stat(j)["nattch"] == 1
j = get(0, 1 << 20); assert child(leaves) == 0; no((errno.EINVAL, errno.EIDRM), stat, j); no(errno.EINVAL, ctl, 1 << 30, 2, None)
# What /proc says about memory of one's own, which children share until somebody writes.
import mmap
m = mmap.mmap(-1, 5 * PAGE, flags=mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS); m[:] = b"x" * 5 * PAGE; place = ctypes.addressof(ctypes.c_char.from_buffer(m)) + PAGE
for x in (place - PAGE, place + 3 * PAGE): assert C.mprotect(ctypes.c_void_p(x), ctypes.c_size_t(PAGE), 0) == 0 # so that Python's own memory beside it does not count
def dirty():
    for part in open("/proc/self/smaps").read().split("VmFlags"):
        for l in part.split("\n"):
            if "-" in l[:20] and " " in l and all(c in "0123456789abcdef-" for c in l.split()[0]) and int(l.split("-")[0], 16) <= place < int(l.split("-")[1].split()[0], 16): return [int(part.split(f"{w}_Dirty:")[1].split()[0]) for w in ("Shared", "Private")]
was = dirty(); assert was == [0, 12], was
def shares(): a = dirty(); ctypes.memset(place, 1, 1); b = dirty(); assert (a, b) == ([12, 0], [8, 4]), (a, b)
assert child(shares) == 0
if os.path.exists("/proc/cells"):
    # Each cell has its own, and nothing of them stays.
    i = get(77, 5, CREATE | 0o666); l = subprocess.run(["bwrap", "--ro-bind", "/", "/", "--proc", "/proc", sys.executable, __file__, "look"], capture_output=True, text=True); assert l.stdout == "none of theirs\n", l; ctl(i, 0)
    free = lambda: int(open("/proc/meminfo").read().split("MemFree:")[1].split()[0])
    def much(): n = get(0, 64 << 20); ctypes.memset(at(n), 1, 64 << 20); ctl(n, 0)
    child(much); f = free(); [child(much) for _ in range(20)]; assert free() > f - 20000, (f, free())
    n = 0
    try:
        while n < 5000: get(0, 1); n += 1
    except OSError as e: assert e.errno == errno.ENOSPC
    assert n == 4096, n
print("SHM PASS")
