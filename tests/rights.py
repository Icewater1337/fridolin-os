#!/usr/bin/python3
# Rights: what root's power is made of, how a program gives it up, and what
# others may see of a program. The expected answers are those of the manual
# pages capabilities(7), prctl(2), ptrace(2) and proc(5). Runs as root.
import ctypes, os, resource, signal, socket, stat, struct, subprocess, sys, time
C = ctypes.CDLL(None, use_errno=True)
NAMES = dict(CHOWN=0, DAC_OVERRIDE=1, FOWNER=3, KILL=5, SETGID=6, SETUID=7, SETPCAP=8, BIND=10, CHROOT=18, PTRACE=19, ADMIN=21, BOOT=22, NICE=23, RESOURCE=24, TIME=25, MKNOD=27)
def bits(*names): return sum(1 << NAMES[n] for n in names)
def prctl(*a):
    r = C.prctl(*[ctypes.c_ulong(x) for x in a], *[ctypes.c_ulong(0)] * (5 - len(a)))
    if r < 0: raise OSError(ctypes.get_errno(), "prctl")
    return r
def caps(set=None):
    head = struct.pack("Ii", 0x20080522, 0); b = ctypes.create_string_buffer(24)
    if set is not None:
        e, p, i = set; b = ctypes.create_string_buffer(struct.pack("6I", *[x & 0xffffffff for x in (e, p, i)], *[x >> 32 for x in (e, p, i)]), 24)
    if (C.capget if set is None else C.capset)(head, b) != 0: raise OSError(ctypes.get_errno(), "caps")
    v = struct.unpack("6I", b.raw); return tuple(v[k] | v[k + 3] << 32 for k in range(3))
ALL = caps()[1] # in a container less than everything
def no(f, *errs):
    try: f()
    except OSError as e:
        assert e.errno in (errs or (1,)), e; return
    raise AssertionError("it was allowed")
def tell(where, what): os.write(os.open(where, os.O_WRONLY), what)
def apart(f):
    "in a process of its own"
    pid = os.fork()
    if pid == 0:
        try: f(); os._exit(0)
        except BaseException:
            import traceback; traceback.print_exc(); os._exit(1)
    assert os.waitpid(pid, 0)[1] == 0, f.__name__
def shown(pid="self"): return {k: int(v, 16) for k, v in (l.split(":\t") for l in open(f"/proc/{pid}/status")) if k.startswith("Cap")}
def become(uid): os.setgroups([]); os.setresgid(uid, uid, uid); os.setresuid(uid, uid, uid)
def after_exec(): return eval(subprocess.check_output([sys.executable, __file__, "show"]))
if sys.argv[1:] == ["show"]:
    print((caps(), shown()["CapAmb"], prctl(7))); sys.exit()
OURS = os.path.exists("/dev/store")
D = "/tmp/rights"; os.makedirs(D, exist_ok=True); os.chmod(D, 0o755)
with open(D + "/secret", "w") as f: f.write("x")
os.chmod(D + "/secret", 0o600)

def user_has_none():
    adj = "/proc/self/oom_score_adj"; tell(adj, b"5") # what root wrote last is the least an ordinary user may write
    assert caps() == (ALL, ALL, 0); become(1000); assert caps() == (0, 0, 0); s = shown(); assert s["CapEff"] == s["CapPrm"] == 0 and s["CapBnd"] == ALL
    no(lambda: open(D + "/secret"), 13); no(lambda: os.chown(D + "/secret", 1000, 1000)); no(lambda: os.setuid(0)); no(lambda: os.setgid(0)); no(lambda: os.setgroups([0]))
    no(lambda: socket.sethostname("mine")); no(lambda: time.clock_settime(0, time.time())); no(lambda: os.chroot("/tmp")); no(lambda: os.mknod("/tmp/null", 0o666 | stat.S_IFCHR, os.makedev(1, 3)))
    if OURS: no(lambda: tell("/dev/net", b"mtu eth0 1400"), 1, 13); no(lambda: tell("/dev/store", b"close vda"), 1, 13)
    s = socket.socket(); no(lambda: s.bind(("127.0.0.1", 80)), 13); s.bind(("127.0.0.1", 1024))
    no(lambda: os.setpriority(os.PRIO_PROCESS, 0, -5), 13); os.setpriority(os.PRIO_PROCESS, 0, 5); no(lambda: prctl(24, 5))
    assert C.reboot(0) != 0 and ctypes.get_errno() == 1
    prctl(4, 1); tell(adj, b"14"); tell(adj, b"5"); no(lambda: tell(adj, b"4"), 13); no(lambda: tell(adj, b"1001"), 22)
def root_without_rights():
    "still user 0, but nothing special any more"
    with open(D + "/other", "w") as f: f.write("x")
    os.chown(D + "/other", 1000, 1000); os.chmod(D + "/other", 0o600)
    caps((0, 0, 0)); assert os.getuid() == 0
    no(lambda: open(D + "/other"), 13); open(D + "/secret").close(); no(lambda: os.chmod(D + "/other", 0o666)); no(lambda: os.chown(D + "/secret", 1000, 0)); no(lambda: os.setuid(1000)); no(lambda: os.setgroups([]))
    no(lambda: socket.sethostname("mine")); no(lambda: time.clock_settime(0, time.time())); no(lambda: os.kill(user.pid, 0));
    if OURS: no(lambda: tell("/dev/store", b"close vda")); no(lambda: tell("/dev/net", b"mtu eth0 1400"))
    no(lambda: caps((1, 1, 0))); no(lambda: open(f"/proc/{user.pid}/environ"), 13)
    s = socket.socket(); no(lambda: s.bind(("127.0.0.1", 80)), 13)
def one_right():
    "each right alone allows its own thing"
    def only(name, f): ALL & bits(name) and apart(lambda: (caps((bits(name), bits(name), 0)), f()))
    only("KILL", lambda: os.kill(user.pid, 0)); only("BIND", lambda: socket.socket().bind(("127.0.0.1", 81))); only("CHOWN", lambda: os.chown(D + "/secret", 1000, 0)); only("DAC_OVERRIDE", lambda: open(D + "/secret").close())
    only("FOWNER", lambda: os.chmod(D + "/secret", 0o600)); only("CHROOT", lambda: os.chroot("/tmp")); only("NICE", lambda: os.setpriority(os.PRIO_PROCESS, user.pid, -1)); only("PTRACE", lambda: os.readlink(f"/proc/{user.pid}/cwd"))
    only("SETUID", lambda: os.setuid(1000)); only("SETGID", lambda: os.setgroups([5])); only("ADMIN", lambda: socket.sethostname(socket.gethostname())); only("TIME", lambda: time.clock_settime(0, time.time())); only("RESOURCE", lambda: resource.setrlimit(resource.RLIMIT_CORE, (resource.RLIM_INFINITY,) * 2))
    only("MKNOD", lambda: (os.umask(0), os.mknod(D + f"/null{os.getpid()}", 0o666 | stat.S_IFCHR, os.makedev(1, 3)))); only("SETPCAP", lambda: prctl(24, 5))
def kept():
    "KEEPCAPS: a change of user leaves what may be switched on again"
    assert prctl(7) == 0; prctl(8, 1); assert prctl(7) == 1; become(1000); assert caps() == (0, ALL, 0); no(lambda: os.chown(D + "/secret", 0, 0))
    b = bits("CHOWN"); caps((b, b, b)); os.chown(D + "/secret", 0, 0); no(lambda: caps((b, ALL, 0)))
    assert after_exec()[0] == (0, 0, b); prctl(47, 2, 0); assert prctl(47, 1, 0) == 1; assert after_exec() == ((b, b, b), b, 0); prctl(47, 4); assert after_exec()[0] == (0, 0, b)
    no(lambda: prctl(47, 2, 5)); no(lambda: prctl(28, 1))
def back_and_forth():
    "the effective user alone"
    os.seteuid(1000); assert caps() == (0, ALL, 0); no(lambda: open(D + "/secret"), 13); os.seteuid(0); assert caps() == (ALL, ALL, 0); C.setfsuid(1000); assert caps()[0] & 0x1f == 0 and caps()[0] & bits("KILL"); C.setfsuid(0); assert caps()[0] == ALL
def bounding():
    prctl(24, NAMES["CHOWN"]); assert prctl(23, 0) == 0 and prctl(23, 1) == 1; e = after_exec(); assert e[0][0] == ALL & ~1, e; caps((bits("SETPCAP"), ) * 2 + (0,)); assert after_exec()[0][1] == ALL & ~1
def nothing_new():
    "no_new_privs: a new program gets no more than there was"
    b = bits("KILL"); caps((b, b, 0)); prctl(38, 1); assert after_exec()[0] == (b, b, 0)
def special_root_ended():
    prctl(28, 0b11); assert after_exec()[0] == (0, 0, 0); no(lambda: prctl(28, 0))
def privacy():
    become(1001)
    for n in ("environ", "maps", "auxv", "smaps"): no(lambda: open(f"/proc/{user.pid}/{n}"), 13)
    for n in ("cwd", "exe", "root", "fd/0"): no(lambda: os.readlink(f"/proc/{user.pid}/{n}"), 13)
    no(lambda: os.listdir(f"/proc/{user.pid}/cwd"), 13); no(lambda: os.listdir(f"/proc/{user.pid}/fd"), 13); assert open(f"/proc/{user.pid}/cmdline").read() and open(f"/proc/{user.pid}/status").read()
    no(lambda: os.kill(user.pid, 0)); no(lambda: os.setpriority(os.PRIO_PROCESS, user.pid, 19)); no(lambda: os.sched_setaffinity(user.pid, {0})); no(lambda: resource.prlimit(user.pid, resource.RLIMIT_NOFILE, (5, 5)))
def own():
    become(1000); assert b"TOKEN=1" in open(f"/proc/{user.pid}/environ", "rb").read(); os.readlink(f"/proc/{user.pid}/cwd"); os.kill(user.pid, 0)
def only_to_read():
    "a file others may read stays as it is, however one tries"
    p = D + "/public"; open(p, "w").write("public"); os.chmod(p, 0o644); os.utime(p, (5, 5)); become(1000)
    C.mmap.restype = ctypes.c_void_p; C.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]; C.mprotect.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]
    fd = os.open(p, os.O_RDONLY); assert C.mmap(None, 4096, 3, 1, fd, 0) == 2**64 - 1 and ctypes.get_errno() == 13
    a = C.mmap(None, 4096, 1, 1, fd, 0); assert C.mprotect(a, 4096, 3) == -1 and ctypes.get_errno() == 13, "a shared page of a file became writable"
    a = C.mmap(None, 4096, 1, 2, fd, 0); assert C.mprotect(a, 4096, 3) == 0; ctypes.memmove(a, b"mine", 4); assert open(p).read() == "public"
    no(lambda: os.utime(p, (9, 9))); no(lambda: os.utime(p), 13); no(lambda: os.truncate(p, 0), 13); no(lambda: os.ftruncate(fd, 0), 22); no(lambda: os.chmod(p, 0o666))
    if hasattr(C, "utime"): assert C.utime(p.encode(), struct.pack("qq", 9, 9)) == -1 and C.utime(p.encode(), None) == -1
    assert os.stat(p).st_mtime == 5
def setuid_program():
    "a program that belongs to root and runs as it"
    p = D + "/cat"; subprocess.check_call(["cp", "/bin/cat", p]); os.chown(p, 0, 0); os.chmod(p, 0o4755); os.chown(D + "/secret", 0, 0); become(1000)
    assert subprocess.check_output([p, D + "/secret"]) == b"x"; q = subprocess.Popen([p], stdin=subprocess.PIPE, stdout=subprocess.PIPE); q.stdin.write(b"."); q.stdin.flush(); q.stdout.read(1); no(lambda: open(f"/proc/{q.pid}/environ"), 13); q.stdin.close(); q.wait()
    prctl(38, 1); assert subprocess.run([p, D + "/secret"], stderr=subprocess.DEVNULL).returncode == 1
user = subprocess.Popen(["setpriv", "--reuid=1000", "--regid=1000", "--clear-groups", "sleep", "100"], env={"TOKEN": "1", "PATH": os.environ["PATH"]}, cwd="/tmp")
while open(f"/proc/{user.pid}/comm").read() != "sleep\n": time.sleep(.01)
for f in (user_has_none, root_without_rights, one_right, kept, back_and_forth, bounding, nothing_new, special_root_ended, privacy, own, only_to_read, setuid_program): apart(f); print("ok", f.__name__, flush=True)
user.send_signal(signal.SIGKILL); user.wait(); print("RIGHTS PASS")
