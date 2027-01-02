#!/usr/bin/python3
# The system that a bucket has of its own (init/system.go): laid without copying, what
# root changes in it stays, and after an update of the system outside the rest is new.
# The machine starts several times with the same disk. usage: own.py arch
# An image with another number stands for the next version; what differs in it is moved
# around before the bucket's system is brought up to it.
import fcntl, hashlib, json, os, random, struct, subprocess, sys, threading, time
AS = "/usr/lib/fridolin-os/as-bucket"; T = "/tests/"; NOTE = "/dev/shm/outside"
if sys.argv[1] not in ("outside", "within"):
    os.chdir(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))); arch = sys.argv[1]; slow = 6 if arch == "amd64" and os.uname().machine != "x86_64" else 1
    out = f"out/check-{arch}/own"; os.makedirs(out, exist_ok=True)
    def start(disk, image, part, cut=None):
        p = subprocess.Popen(["out/vm", "-arch", arch, "-mem", "2G", "-time", str(60 * slow), "-disk", disk, "-append", f"image={image}", "-job", f"python3 {T}own.py outside {part} {'' if cut is None else 'cut'}"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace", start_new_session=True)
        for l in p.stdout:
            if cut is None or "panic" in l: print("    ", l.rstrip()[:300], flush=True)
            if cut is not None and "READY" in l: time.sleep(cut * slow); p.poll() is None and os.killpg(p.pid, 9); break
        if p.wait() != 0 and cut is None: print("OWN FAIL", part); sys.exit(1)
    def whole(disk, cuts):
        "the first start, a second one, an update; with cuts the power goes in the middle"
        open(disk, "wb").close(); os.truncate(disk, 1 << 30)
        for c in cuts: start(disk, 101, "first", c)
        start(disk, 101, "first"); start(disk, 101, "again")
        for c in cuts: start(disk, 102, "update", c)
        start(disk, 102, "update"); start(disk, 102, "update")
    r = random.Random(time.time()); failed = []
    def run(*a):
        try: whole(*a)
        except SystemExit: failed.append(a)
    t = [threading.Thread(target=run, args=(f"{out}/{n}.disk", c)) for n, c in (("whole", []), ("cut", sorted(r.uniform(0, .8) for _ in range(5))))]; [x.start() for x in t]; [x.join() for x in t]
    print("OWN FAIL" if failed else "OWN PASS"); sys.exit(bool(failed))

def need(ok, *what):
    if not ok: raise AssertionError(" ".join(map(str, what)))
def read(p):
    with open(p, "rb") as f: return f.read()
def write(p, b, how="wb"):
    with open(p, how) as f: f.write(b)
def sh(c, **k): p = subprocess.run(["/bin/sh", "-ec", c], capture_output=True, text=True, **k); need(p.returncode == 0, c, p.returncode, p.stderr[-800:]); return p.stdout
def lent(p):
    with open(p, "rb") as f: return struct.unpack("II", fcntl.ioctl(f, 0xf702, bytes(8)))
def tree(deep):
    "everything in the root, without what is mounted there"
    here, all_, sums = os.lstat("/").st_dev, {}, {}
    for d, folders, files in os.walk("/"):
        folders[:] = [n for n in folders if os.lstat(os.path.join(d, n)).st_dev == here]
        for n in folders + files:
            p = os.path.join(d, n); s = os.lstat(p); link = os.path.islink(p)
            if os.path.isfile(p) and not link and deep and (s.st_ino not in sums): sums[s.st_ino] = hashlib.sha1(read(p)).hexdigest()
            all_[p] = [s.st_mode, s.st_uid, s.st_gid, 0 if os.path.isdir(p) and not link else s.st_size, int(s.st_mtime), s.st_nlink if os.path.isfile(p) else 0, os.readlink(p) if link else sums.get(s.st_ino)]
    return all_
part = sys.argv[2]
if sys.argv[1] == "outside":
    if part == "update": # so the next version is different
        for a, b in (("greedy.py", "deep.py"), ("odd.py", "chance.py"), ("long.py", "shell.sh")): os.rename(T + a, T + "x"); os.rename(T + b, T + a); os.rename(T + "x", T + b)
        os.remove(T + "guest.py"); os.rename(T + "linux.sh", T + "linux2.sh"); os.makedirs("/new/folder"); os.rename(T + "world.sh", "/new/folder/world.sh"); os.rename(T + "package", "/new/package")
    with open(NOTE, "w") as f: json.dump(tree(part == "first"), f)
    print("READY", flush=True); os.execv(AS, [AS, "python3", T + "own.py", "within", part] if len(sys.argv) < 4 else [AS, "sleep", "9"])

was = json.load(open(NOTE)); new = not os.path.exists("/opt/mine"); used = sum(int(l.split("used ")[1].split()[0]) for l in open("/dev/store") if ":system " in l)
OURS = ("/etc/hosts", "/etc/hostname", "/etc/ssl/bucket.crt", "/etc/ssl/certs/ca-certificates.crt", "/usr/bin/sudo", "/usr/bin/docker", "/usr/bin/docker-compose", "/data", "/run/containers.socket", "/run/log", "/var/lib/fridolin-os", "/system", "/run/user")  # what a bucket's start writes itself
if part == "first":
    now = tree(True); skip = lambda p: p.startswith(OURS) or p in ("/sbin/init", "/usr/sbin/init") or os.path.ismount(p)
    for p in was.keys() & now.keys():
        if os.path.isdir(p) and not os.path.islink(p): was[p][4] = now[p][4] # a folder's is that of the start
    bad = [(p, was.get(p), now.get(p)) for p in sorted(was.keys() | now.keys()) if not skip(p) and was.get(p) != now.get(p)]; need(len(was) > 10000 and not bad, len(bad), "differ:", bad[:6])
    print(len(now), "things are laid,", used * 4 // 1024, "MB of the disk are used"); need(used * 4096 < 30 << 20, used)
    # What people do in there.
    write(T + "odd.py", b"# mine\n", "ab"); os.remove(T + "ticks.py"); os.chmod(T + "long.py", 0o600); os.rename(T + "leak.py", T + "moved.py"); os.link(T + "full.py", "/opt/full"); os.rename(T + "guest", "/opt/guest"); write(T + "guest-notes", b"x")
    write("/opt/mine", b"mine"); write("/run/only-now", b"x"); os.remove("/bin/rbash") if os.path.lexists("/bin/rbash") else None; sh("useradd -m somebody; ln -sf /opt/mine /etc/mine; mkdir /usr/lib/own; echo x >/usr/lib/own/x")
    sh("""mkdir -p /tmp/p/DEBIAN /tmp/p/usr/bin; printf 'Package: hello-own\\nVersion: 1.0\\nArchitecture: all\\nMaintainer: nobody <nobody@example.com>\\nDescription: a test\\n' >/tmp/p/DEBIAN/control
printf '#!/bin/sh\\necho hello from a package\\n' >/tmp/p/usr/bin/hello-own; chmod 755 /tmp/p/usr/bin/hello-own; cd /tmp; dpkg-deb --build p hello.deb; dpkg -i hello.deb""")
    os.sync(); print("OK first"); sys.exit()
# After every other start: what was done is still so.
def same(p, of): need(read(p) == read(of), p, "is not what", of, "is")
need(read(T + "odd.py").endswith(b"# mine\n") and not os.path.exists(T + "ticks.py") and os.stat(T + "long.py").st_mode & 0o777 == 0o600 and not os.path.exists(T + "leak.py") and read("/opt/mine") == b"mine" and not os.path.lexists("/bin/rbash"))
need(sh("hello-own; dpkg-query -W -f '${Status}' hello-own; id -un somebody; cat /etc/mine /usr/lib/own/x; command -v sudo") == "hello from a package\ninstall ok installedsomebody\nminex\n/usr/bin/sudo\n"); need(not os.path.exists("/run/only-now")); need(b"leak" in read(T + "moved.py").lower()); same("/opt/full", T + "full.py")
# The right to be root is that of sudo alone, and for the agent alone.
as_ = lambda uid, *w: subprocess.run(w, user=uid, group=uid, extra_groups=[], capture_output=True, text=True); need(os.stat("/sbin/init").st_mode & 0o7777 == 0o755 and os.stat("/usr/bin/sudo").st_mode & 0o7777 == 0o4755 and lent("/usr/bin/sudo") == lent("/sbin/init") and as_(1000, "sudo", "-n", "id", "-u").stdout == "0\n" and "only for" in as_(10004, "sudo", "-n", "id").stderr)
need(read("/etc/ssl/certs/ca-certificates.crt").count(b"of this bucket") == 1); need(len(os.listdir("/opt/guest")) > 1 and [same(f"/opt/guest/{n}", f"{T}guest/{n}") for n in os.listdir("/opt/guest") if part == "again" and os.path.exists(T + "guest")] == [], "the folder that was moved")
mounts = [l.split()[:3] for l in open("/proc/mounts")]; need(mounts[0][:2] == ["fos", "/"] and {"/proc", "/sys", "/dev", "/tmp", "/home/agent"} <= {m[1] for m in mounts} and not [m for m in mounts if "(" in m[1]], mounts)
ids = {lent(p)[0] for p, x in tree(False).items() if os.path.isfile(p) and not os.path.islink(p)} - {0}; need(len(ids) == 1, "of several systems:", ids)
if part == "update":
    need(ids == {102}, ids); deep, greedy = read(T + "greedy.py"), read(T + "deep.py"); need(b"greedy" in greedy.lower() or len(deep) != len(greedy)); need(len(deep) == was[T + "greedy.py"][3] and len(greedy) == was[T + "deep.py"][3], "the new one's contents")
    need(len(read(T + "long.py")) == was[T + "long.py"][3], "other rights, but the new contents"); need(not os.path.exists(T + "guest.py") and not os.path.exists(T + "linux.sh") and os.path.exists(T + "linux2.sh") and os.listdir("/new/folder") == ["world.sh"])
    need(read(T + "chance.py") and not read(T + "chance.py").endswith(b"# mine\n"))
    now = tree(False); mine = lambda p: p.startswith(OURS + ("/opt/", "/run", "/home", "/usr/lib/own", "/var/lib/dpkg", "/var/log", "/var/backups", "/var/mail", "/etc/", T + "guest")) or os.path.ismount(p); differ = [p for p in sorted(was.keys() | now.keys()) if not mine(p) and (was.get(p) or [0] * 7)[:4] != (now.get(p) or [0] * 7)[:4]]
    want = [T + n for n in ("guest-notes", "leak.py", "long.py", "moved.py", "odd.py", "ticks.py")] + ["/usr/bin/hello-own", "/usr/bin/rbash", "/bin/rbash", "/sbin/init", "/usr/sbin/init"]; need(not [p for p in differ if p not in want], [(p, was.get(p), now.get(p)) for p in differ if p not in want][:6])
print("OK", part)
