#!/usr/bin/python3
# Random calls (fuzz.py) from inside five cells at once, two of them of the same
# ordinary user, one started by root, and two with people (people.py) whose root
# makes the calls, while a program of that same user and its things stand outside.
# Nothing outside may change or notice. Runs as root.
# usage: walls.py SECONDS [SEED]
import ctypes, hashlib, os, resource, signal, socket, subprocess, sys, termios, threading, time
seconds, seed = float(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else int(time.time()); D = "/tmp/walls"; U = 1000
def outside():
    "a program of the same user: its memory, files, sockets and terminal"
    os.setgroups([]); os.setgid(U); os.setuid(U); os.setpriority(os.PRIO_PROCESS, 0, 1); hits = []; mine = bytearray(b"mine" * 100000)
    for s in (signal.SIGTERM, signal.SIGUSR1, signal.SIGHUP, signal.SIGIO, signal.SIGURG, signal.SIGCONT, signal.SIGALRM): signal.signal(s, lambda n, _: hits.append(f"signal {n}"))
    def serve(family, kind, where):
        s = socket.socket(family, kind); s.bind(where)
        if kind == socket.SOCK_STREAM: s.listen()
        def wait(): x = s.accept() if kind == socket.SOCK_STREAM else s.recvfrom(100); hits.append(f"{where}: {x}")
        threading.Thread(target=wait, daemon=True).start()
    for f, k, w in ((socket.AF_INET, socket.SOCK_STREAM, ("127.0.0.1", 4000)), (socket.AF_INET, socket.SOCK_DGRAM, ("127.0.0.1", 4000)), (socket.AF_INET6, socket.SOCK_STREAM, ("::1", 4001)), (socket.AF_UNIX, socket.SOCK_STREAM, "\0walls"), (socket.AF_UNIX, socket.SOCK_DGRAM, "\0walls2"), (socket.AF_UNIX, socket.SOCK_STREAM, D + "/ro/socket")): serve(f, k, w)
    m, t = os.openpty(); keep = open(D + "/private/open", "w+"); keep.write("x" * 5000); keep.flush(); before = (termios.tcgetattr(t), resource.getrlimit(resource.RLIMIT_NOFILE), os.getpriority(os.PRIO_PROCESS, 0), os.getcwd(), len(os.listdir("/proc/self/fd")))
    print("ready", flush=True); sys.stdin.readline()
    after = (termios.tcgetattr(t), resource.getrlimit(resource.RLIMIT_NOFILE), os.getpriority(os.PRIO_PROCESS, 0), os.getcwd(), len(os.listdir("/proc/self/fd")))
    if before != after: hits.append(f"changed: {before} {after}")
    if mine != b"mine" * 100000 or os.pread(keep.fileno(), 9999, 0) != b"x" * 5000: hits.append("its memory or open file changed")
    import select
    if select.select([m], [], [], 0)[0]: hits.append("something came to its terminal")
    print(hits, flush=True); os._exit(0)
def machine():
    "everything outside that must stay as it is"
    r = {}
    for top in (D + "/ro", D + "/private", "/etc", "/dev"):
        for p, ds, fs in os.walk(top):
            for f in [p] + [f"{p}/{x}" for x in fs]:
                s = os.lstat(f)
                if "/dev/pts" in f: continue
                r[f] = (s.st_mode, s.st_uid, s.st_gid, s.st_nlink, s.st_ino, s.st_size, 0 if top == "/dev" or p == f else s.st_mtime_ns, hashlib.sha256(open(f, "rb").read()).digest() if (s.st_mode & 0o170000) == 0o100000 else 0)
    return r | {"top": sorted(os.listdir("/") + os.listdir(D)), "name": os.uname()[1], "mounts": open("/proc/mounts").read(), "clock": round((time.time() - time.monotonic()) * 5), "net": socket.if_nameindex()}
def free():
    for _ in range(50):
        if open("/proc/cells").read().count("\n") == 1: break
        time.sleep(.1)
    return {l.split(":")[0]: int(l.split()[1]) for l in open("/proc/meminfo")}["MemFree"]
if sys.argv[1] == "0": outside()
os.makedirs(D + "/ro/deep"); os.makedirs(D + "/rw"); os.makedirs(D + "/private")
for f in ("ro/file", "ro/deep/file", "private/secret"): open(f"{D}/{f}", "w").write("keep " * 2000)
for p, _, fs in os.walk(D):
    for f in [p] + [f"{p}/{x}" for x in fs]: os.chown(f, U, U)
o = subprocess.Popen([sys.executable, __file__, "0"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True); assert o.stdout.readline() == "ready\n"
before = machine(); start = free(); print("seed", seed, flush=True)
base = "--unshare-user --disable-userns --unshare-pid --unshare-ipc --die-with-parent --new-session --cap-drop ALL --ro-bind /usr /usr --ro-bind-try /bin /bin --ro-bind-try /lib /lib --ro-bind-try /lib64 /lib64 --ro-bind /etc /etc --ro-bind /tests /tests --proc /proc --dev /dev --tmpfs /tmp".split() + ["--memory", str(700 << 20), "--ro-bind", D + "/ro", D + "/ro", "--bind", D + "/rw", D + "/rw"]
def user(): os.setgroups([]); os.setgid(U); os.setuid(U)
cells = [subprocess.Popen(["bwrap", *base, "--uid", str(uid), "--gid", str(uid), "--", "python3", "/tests/fuzz.py", str(seconds), str(seed + i * 1000003)], preexec_fn=who, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, text=True) for i, (uid, who) in enumerate(((20001, user), (20001, user), (0, None)))]
from people import enter
words = ["users", "memory", 700 << 20, "with-parent", "ro-bind", "/usr", "/usr", "ro-bind-try", "/bin", "/bin", "ro-bind-try", "/lib", "/lib", "ro-bind-try", "/lib64", "/lib64", "ro-bind", "/etc", "/etc", "ro-bind", "/tests", "/tests", "proc", "/proc", "dev", "/dev", "tmpfs", "/tmp", "ro-bind", D + "/ro", D + "/ro", "bind", D + "/rw", D + "/rw"]
def people(i):
    def go(): user(); enter([*words, "network", "walls", f"10.99.1.{i}"], ["python3", "/tests/fuzz.py", str(seconds), str(seed + i * 1000003)])
    return subprocess.Popen(["/bin/false"], preexec_fn=go, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, text=True)
cells += [people(i) for i in (3, 4)]
slowest = 0; t = time.time()
while any(c.poll() is None for c in cells):
    a = time.monotonic(); time.sleep(.01); slowest = max(slowest, time.monotonic() - a)
bad = 0
for i, c in enumerate(cells):
    said = c.stdout.read(); ok = "FUZZ PASS" in said; bad += not ok; print("ok  " if ok else "FAIL", f"cell {i}:", said.strip().split("\n")[-1][:300])
left = free(); after = machine()
for k in sorted(set(before) | set(after)):
    if before.get(k) != after.get(k): bad += 1; print("FAIL changed:", k, str(before.get(k))[:300], "->", str(after.get(k))[:300])
hits, _ = o.communicate("\n", timeout=20); hits = hits.strip(); print("the program outside noticed:", hits); bad += hits != "[]"
print(f"outside waited at most {slowest * 1000 - 10:.0f} ms; {(start - left) >> 10} MB less free than before")
if left < start - (30 << 10): bad += 1; print("FAIL memory is gone")
print("WALLS PASS" if not bad else f"WALLS FAIL {bad}"); sys.exit(bad != 0)
