#!/usr/bin/python3
# Containers (docs/CONTAINERS.md) with images and a registry made up here, which is
# also a bad one: it breaks off, sends something else, and has archives that want to
# write where they should not. Runs as root, needs an empty disk.
# usage: containers.py [PART...]
import base64, gzip, hashlib, http.server, io, json, os, re, signal, socket, stat, subprocess, sys, tarfile, threading, time
LEADER = 10004; FIRST = LEADER << 16; AT = "/data/containers"; ARCH = {"aarch64": "arm64", "x86_64": "amd64"}[os.uname().machine]
def sha(b): return "sha256:" + hashlib.sha256(b).hexdigest()
def become(uid): os.setgroups([]); os.setresgid(uid, uid, uid); os.setresuid(uid, uid, uid)
def store(c):
    with open("/dev/store", "w") as f: f.write(c)
def there(): return [l.split()[1].split(":")[1] for l in open("/dev/store") if l.startswith(("volume", "snapshot"))]

# ---- images ----
def entry(name, what=b"", kind=tarfile.REGTYPE, mode=0o644, uid=0, gid=0, to="", time=1000000000, **more):
    t = tarfile.TarInfo(name); t.type, t.mode, t.uid, t.gid, t.linkname, t.mtime = kind, mode, uid, gid, to, time; t.size = len(what) if kind == tarfile.REGTYPE else 0
    for k, v in more.items(): setattr(t, k, v)
    return t, what
def folder(name, mode=0o755, **more): return entry(name, kind=tarfile.DIRTYPE, mode=mode, **more)
def layer(*entries):
    b = io.BytesIO(); t = tarfile.open(fileobj=b, mode="w", format=tarfile.PAX_FORMAT)
    for e, what in entries: t.addfile(e, io.BytesIO(what))
    t.close(); return b.getvalue()
def programs(*names):
    "these, with the libraries they need"
    need = set()
    for n in names:
        for l in subprocess.run(["ldd", n], capture_output=True, text=True).stdout.splitlines():
            if m := re.search(r"(/\S+) \(0x", l): need.add(m[1])
    return [entry(n.lstrip("/"), open(n, "rb").read(), mode=0o755) for n in sorted({*names, *need})]
blobs, tags, asked = {}, {}, []
def publish(name, layers, config={}, pack=gzip.compress, diffs=None, arch=ARCH, listed=True):
    packed = [pack(l) for l in layers]; c = json.dumps({"os": "linux", "architecture": arch, "created": "2026-12-31T00:00:00Z", "config": config, "rootfs": {"type": "layers", "diff_ids": diffs or [sha(l) for l in layers]}}).encode()
    def blob(b, kind): blobs[sha(b)] = b; return {"mediaType": kind, "digest": sha(b), "size": len(b)}
    m = json.dumps({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json", "config": blob(c, "application/vnd.oci.image.config.v1+json"), "layers": [blob(b, "application/vnd.oci.image.layer.v1.tar+gzip") for b in packed]}).encode(); tags[sha(m)] = m
    if listed: one = json.dumps({"schemaVersion": 2, "manifests": [{"digest": sha(b"no"), "size": 2, "platform": {"os": "linux", "architecture": "riscv64"}}, {"digest": sha(m), "size": len(m), "platform": {"os": "linux", "architecture": arch}}]}).encode(); tags[name] = one; tags[sha(one)] = one
    else: tags[name] = m
    return sha(c)[7:], sha(tags[name])
class Registry(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"; cuts, lies = {}, {}
    def log_message(self, *a): pass
    def say(self, code, b=b"", **head):
        self.send_response(code); self.send_header("Content-Length", str(len(b))); [self.send_header(k.replace("_", "-"), v) for k, v in head.items()]; self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        asked.append(self.path)
        if self.path.startswith("/token"): return self.say(200, json.dumps({"token": "open " + self.path.split("scope=")[1].split("&")[0]}).encode())
        _, repo, kind, what = re.fullmatch(r"(/v2/)(.+)/(manifests|blobs)/(.+)", self.path).groups()
        if self.headers["Authorization"] != f"Bearer open repository%3A{repo.replace('/', '%2F')}%3Apull": return self.say(401, WWW_Authenticate=f'Bearer realm="http://127.0.0.1:5000/token",service="here"')
        b = tags.get(f"{repo}:{what}") or tags.get(what) if kind == "manifests" else blobs.get(what); b = self.lies.get(what, b)
        if b is None: return self.say(404)
        start = int((self.headers["Range"] or "bytes=0-")[6:-1]); rest = b[start:]; self.send_response(206 if start else 200); self.send_header("Content-Length", str(len(rest))); self.end_headers()
        if self.cuts.get(what, 0) > 0: self.cuts[what] -= 1; self.wfile.write(rest[:len(rest) // 2]); self.wfile.flush(); self.connection.shutdown(socket.SHUT_RDWR); self.close_connection = True; return
        self.wfile.write(rest)
def serve(): s = http.server.ThreadingHTTPServer(("127.0.0.1", 5000), Registry); s.daemon_threads = True; threading.Thread(target=s.serve_forever, daemon=True).start()
BASE = []
def modules():
    "what our small programs in Python import"
    l = subprocess.run(["python3.11", "-c", "import os, socket, sys, time, encodings.idna, contextlib\nfor m in list(sys.modules.values()): print(getattr(m, '__file__', None) or '')"], capture_output=True, text=True).stdout.split()
    return [entry(n.lstrip("/"), open(n, "rb").read()) for n in sorted({*l}) if n.startswith("/usr/lib/python3.11/")]
def base():
    if not BASE: BASE.append(layer(folder("bin/"), folder("etc/"), folder("tmp", 0o1777), entry("etc/passwd", b"root:x:0:0::/root:/bin/sh\nweb:x:33:44::/srv:/bin/sh\n"), entry("etc/group", b"root:x:0:\nweb:x:44:\nmore:x:50:web\n"), *programs("/bin/sh", "/usr/bin/id", "/bin/true", "/bin/cat", "/bin/sleep", "/bin/ls", "/bin/rm", "/usr/bin/env", "/bin/stat", "/usr/bin/python3.11"), *modules()))
    return BASE[0]

# ---- the part in Go: fetch and unpack ----
def images(*w, ok=True):
    p = subprocess.run(["/usr/lib/fridolin-os/images", *w], preexec_fn=lambda: become(LEADER), capture_output=True, text=True, timeout=60); assert (p.returncode == 0) == ok, (w, p); return p.stdout if ok else p.stderr
def look(name, f):
    "the files of an image"
    i = [x for x in (json.load(open(f"{AT}/images/{n}")) for n in os.listdir(AT + "/images") if n.endswith(".json")) if name in x["names"]][0]; store(f"copy vda:{LEADER}.l-{i['layers'][-1]}@0 vda:look"); os.makedirs("/look", exist_ok=True); store("mount vda:look /look")
    try: f(i)
    finally: store("unmount /look"); store("delete vda:look")
def fetching():
    R = "127.0.0.1:5000/"
    second = layer(folder("etc", 0o700, uid=5, gid=6, time=5), entry("etc/.wh.group"), entry("etc/new", b"new"), entry("etc/hard", kind=tarfile.LNKTYPE, to="etc/new"), entry("deep/er/file", b"x" * 100000, uid=33, gid=65535, mode=0o4755, time=7), entry("link", kind=tarfile.SYMTYPE, to="/etc/new", uid=9, time=8), entry("pipe", kind=tarfile.FIFOTYPE, mode=0o622), entry("dev/null", kind=tarfile.CHRTYPE, devmajor=1, devminor=3),
        folder("full"), entry("full/one", b"1"), entry("full/two", b"2"), entry("lib64x", kind=tarfile.SYMTYPE, to="/deep"), entry("lib64x/through", b"t"))
    third = layer(entry("full/.wh..wh..opq"), entry("full/three", b"3"), entry("deep", b"now a file"), folder("link"), entry("etc/hard", b"alone"), entry("é " + "long" * 60, b"u"))
    a, _ = publish("some/thing:latest", [base(), second, third], {"Env": ["A=b c"], "Cmd": ["sh"], "WorkingDir": "/srv", "User": "web", "Labels": {"x": "y"}, "Volumes": {"/v": {}}, "ExposedPorts": {"80/tcp": {}}}); big = max(blobs, key=lambda k: len(blobs[k])); Registry.cuts[big] = 2
    t = time.time(); out = images("pull", R + "some/thing"); assert f"image {a[:12]} is here" in out and out.count("layer ") == 3, out; print(f"  three layers in {time.time() - t:.1f} s")
    def first(i):
        assert i["id"] == a and i["env"] == ["A=b c"] and i["cmd"] == ["sh"] and i["entrypoint"] == [] and (i["user"], i["dir"], i["volumes"], i["ports"], i["labels"]) == ("web", "/srv", ["/v"], ["80/tcp"], ["x=y"]), i
        def s(n): x = os.lstat("/look/" + n); return stat.S_IFMT(x.st_mode), x.st_mode & 0o7777, x.st_uid - FIRST, x.st_gid - FIRST, int(x.st_mtime)
        assert sorted(os.listdir("/look")) == sorted(["bin", "deep", "etc", "full", "lib64x", "link", "pipe", "tmp", "usr", "dev", "é " + "long" * 60] + ["lib"] * os.path.exists("/look/lib") + ["lib64"] * os.path.exists("/look/lib64")), os.listdir("/look")
        assert s("etc")[:4] == (stat.S_IFDIR, 0o700, 5, 6) and s("tmp")[1] == 0o1777 and s("pipe")[:2] == (stat.S_IFIFO, 0o622) and os.listdir("/look/full") == ["three"] and open("/look/deep").read() == "now a file" and os.listdir("/look/link") == [] and os.listdir("/look/dev") == []
        assert open("/look/etc/new").read() == "new" and open("/look/etc/hard").read() == "alone" and not os.path.exists("/look/etc/group") and os.readlink("/look/lib64x") == "/deep" and open("/look/usr/bin/id", "rb").read() == open("/usr/bin/id", "rb").read() and s("usr/bin/id")[:4] == (stat.S_IFREG, 0o755, 0, 0)
    look(R + "some/thing:latest", first)
    # What is here is not fetched again, also under another name or with something more.
    n = len(asked); images("pull", R + "some/thing"); assert not [x for x in asked[n:] if "/blobs/" in x and a not in x], asked[n:]
    b, digest = publish("other:1", [base(), second], {}, listed=False); n = len(asked); images("pull", R + "other:1"); assert len([x for x in asked[n:] if "/blobs/" in x]) == 1; images("pull", f"{R}other@{digest}")
    def second_(i): x = os.lstat("/look/deep/er/file"); assert (x.st_mode & 0o7777, x.st_uid - FIRST, x.st_gid - FIRST, int(x.st_mtime)) == (0o4755, 33, 65535, 7) and os.stat("/look/etc/hard").st_nlink == 2 and open("/look/deep/through").read() == "t" and sorted(os.listdir("/look/full")) == ["one", "two"] and int(os.stat("/look/etc").st_mtime) == 5
    look(R + "other:1", second_)
    # Nothing of these may get anywhere.
    def bad(name, says, *l, **more): publish(name, list(l), **more); before = there(); e = images("pull", R + name, ok=False); assert re.search(says, e), (name, e); assert there() == before, (name, there())
    bad("bad/sum:1", "the layer is", layer(entry("a", b"b")), diffs=[sha(b"something else")]); bad("bad/arch:1", "not for a processor", layer(), arch="s390x"); bad("bad/arch:2", "this is for", layer(), arch="s390x", listed=False); bad("bad/user:1", "belongs to user", layer(entry("a", uid=70000))); bad("bad/zstd:1", "zstd", layer(), pack=lambda b: b"\x28\xb5\x2f\xfd" + b); bad("bad/tar:1", "archive|EOF", b"x" * 5000); bad("bad/gzip:1", "EOF|gzip|flate", layer(entry("a", os.urandom(50000))), pack=lambda b: gzip.compress(b)[:30000])
    lie = layer(entry("z", b"z")); publish("bad/lie:1", [lie]); k = sha(gzip.compress(lie)); k = [x for x in blobs if blobs[x][:2] == b"\x1f\x8b" and gzip.decompress(blobs[x]) == lie][0] if k not in blobs else k; Registry.lies[k] = blobs[k][:-1] + b"?"; assert "something else" in images("pull", R + "bad/lie:1", ok=False); Registry.lies[k] = blobs[k] + b"more"; assert "larger" in images("pull", R + "bad/lie:1", ok=False)
    for n in ("none:1", "some/thing:none"): assert "no such image" in images("pull", R + n, ok=False)
    for n in ("UPPER", "a b", "../x", "x:y:z", "a@sha256:12", "", "-x", "a/../b", "h:5000/../x", "a//b"): assert "no name" in images("pull", n, ok=False), n
    # An archive that wants out: what it writes stays in the image, whatever the way.
    open("/data/keep", "w").write("keep"); evil = layer(entry("../../../../data/keep", b"evil"), entry("/data2/abs", b"1"), entry("out", kind=tarfile.SYMTYPE, to="../../../../.."), entry("out/escaped", b"2"), entry("way", kind=tarfile.SYMTYPE, to="/data/containers/images"), entry("way/lock", b"3"), entry("hard", kind=tarfile.LNKTYPE, to="../../data/keep"), entry("self", kind=tarfile.SYMTYPE, to="self"), entry(".wh...", b""), entry("x/.wh...", b""), entry("x/.wh.", b""))
    publish("evil:1", [evil]); images("pull", R + "evil:1"); assert open("/data/keep").read() == "keep" and not os.path.exists("/escaped") and not os.path.exists("/data2") and os.path.getsize(AT + "/images/lock") == 0
    def evil_(i): assert open("/look/data/keep").read() == "evil" == open("/look/hard").read() and os.path.exists("/look/escaped") and open("/look/data/containers/images/lock").read() == "3"
    look(R + "evil:1", evil_)
    publish("evil:2", [layer(entry("loop", kind=tarfile.SYMTYPE, to="loop"), entry("loop/x", b"1"))]); assert "too many" in images("pull", R + "evil:2", ok=False)
    # Names go to the last one that got them; what nobody uses goes.
    images("tag", R + "other:1", "mine:5"); c, _ = publish("some/thing:latest", [base()], {}); images("pull", R + "some/thing"); all = {x["id"]: x["names"] for x in (json.load(open(f"{AT}/images/{n}")) for n in os.listdir(AT + "/images") if n.endswith(".json"))}; assert all[a] == [] and all[c] == [R + "some/thing:latest"] and "docker.io/library/mine:5" in all[b], all
    images("rm", "mine:5"); images("rm", a[:12]); assert "no such image" in images("rm", "mine:5", ok=False); images("rm", b); images("rm", R + "evil:1"); assert len([x for x in there() if x.startswith("10004.l-")]) == 2, there(); images("rm", c); assert not [x for x in there() if x.startswith("10004")], there()

# ---- the part in Blood: everything else ----
class Service:
    "what init does for it (init/services.go): a door, and a program behind it when somebody calls"
    def __init__(self):
        if os.path.exists("/run/containers.socket"): os.unlink("/run/containers.socket")
        self.s = socket.socket(socket.AF_UNIX); self.s.bind("/run/containers.socket"); os.chown("/run/containers.socket", LEADER, LEADER); os.chmod("/run/containers.socket", 0o660); self.s.listen(100); self.on = True; self.p = None; self.starts = 0
        self.t = threading.Thread(target=self.watch, daemon=True); self.t.start()
    def watch(self):
        import select
        while self.on:
            if self.starts and not select.select([self.s], [], [], .1)[0]: continue
            def go(): os.dup2(self.s.fileno(), 3); os.setsid(); become(LEADER)
            self.starts += 1; self.p = subprocess.Popen(["/usr/bin/containers", "service"], preexec_fn=go, pass_fds=[3], cwd=AT, env={"CALLED": "1", "PATH": "/usr/bin"}); code = self.p.wait(); assert code == 0 or not self.on, code
    def end(self): self.on = False; self.p.poll() is None and self.p.send_signal(signal.SIGTERM); self.p.wait(30); self.t.join()
def c(*w, code=0, given=None, err=False, cwd="/", env=None):
    p = subprocess.run(["containers", *w], input=given, capture_output=True, text=True, timeout=40, cwd=cwd, env={**os.environ, **(env or {})}); assert p.returncode == code, (w, p.returncode, p.stdout[-1500:], p.stderr[-1500:]); return p.stderr if err else p.stdout.rstrip("\n")
R, B = "127.0.0.1:5000/", "127.0.0.1:5000/base:1"
def same(got, want): assert got == want, f"\n  got  {got!r}\n  want {want!r}"
def until(f, wait=10, what=""):
    end = time.monotonic() + wait
    while not (r := f()): assert time.monotonic() < end, what or f; time.sleep(.02)
    return r
def begin(service=True):
    image = {"Cmd": ["sh", "-c", "echo hello from $(id -u)"], "Env": ["PATH=/usr/bin:/bin", "FROM=image"]}
    publish("base:1", [base()], image); publish("made:1", [base(), layer(folder("srv", 0o750, uid=33, gid=44), entry("srv/first", b"from the image", uid=33, gid=44, mode=0o640), entry("bin/broken", b"#!/none\n", mode=0o755), entry("bin/plain", b"x"))], {**image, "Entrypoint": ["/bin/sh", "-c"], "Cmd": ["pwd; id; cat first; echo $FROM $MORE"], "WorkingDir": "/srv", "User": "web", "Volumes": {"/srv": {}}, "StopSignal": "SIGINT", "Labels": {"of": "image"}})
    return Service() if service else None
def running():
    S = begin(); t = time.time(); assert c("run", "--rm", B) == "hello from 0"; print(f"  the first one, with its image: {time.time() - t:.2f} s")
    t = time.monotonic(); [c("run", "--rm", B, "true") for _ in range(100)]; print(f"  a hundred more, one after the other: {(time.monotonic() - t) * 10:.1f} ms each")
    # How it ends, what it says and gets, and as whom.
    c("run", "--rm", B, "sh", "-c", "exit 7", code=7); c("run", "--rm", B, "sh", "-c", "kill -9 $$", code=137); assert "no such program" in c("run", "--rm", B, "nothing", code=127, err=True); assert "Illegal option" in c("run", "--rm", R + "made:1", "--entrypoint", code=2, err=True) # after the image all is the command's
    c("run", "--rm", "--entrypoint", "/bin/plain", R + "made:1", code=126); c("run", "--rm", "--entrypoint", "/bin/broken", R + "made:1", code=127); assert "No such" in c("run", "--pull", "never", "none/such", code=125, err=True) and "no such image" in c("run", R + "none:1", code=125, err=True)
    p = subprocess.run(["containers", "run", "--rm", "-i", B, "sh", "-c", "cat; echo bad >&2"], input=b"x" * 3000000 + b"end", capture_output=True, timeout=30); assert (len(p.stdout), p.stdout[-3:], p.stderr, p.returncode) == (3000003, b"end", b"bad\n", 0), (len(p.stdout), p.stderr)
    assert c("run", "--rm", B, "cat", given="not for it") == "" # without -i
    assert c("run", "--rm", R + "made:1") == "/srv\nuid=33(web) gid=44(web) groups=44(web),50(more)\nfrom the imageimage" and c("run", "--rm", "-e", "MORE=x y", "-e", "FROM", R + "made:1", "echo $FROM $MORE $HOME", env={"FROM": "here"}) == "here x y /srv"
    same(c("run", "--rm", "-u", "7:8", "-w", "/new/dir", "-h", "box", B, "sh", "-c", "id; pwd; cat /etc/hostname /proc/sys/kernel/hostname; echo $HOSTNAME"), "uid=7 gid=8 groups=8\n/new/dir\nbox\nbox\nbox")
    for w, e in ((("-u", "nobody"), "unable to find user"), (("--privileged",), "does not exist here"), (("--nope",), "unknown flag"), (("-v", "x"), "must be absolute"), (("-p", "1:1/udp"), "only ports for TCP"), (("--network", "nowhere"), "not found"), (("-v", "/nowhere:/x"), "not there"), (("-v", "/data/root:/x"), "not"), (("-m", "x"), "invalid size"), (("--name", "a b"), "Invalid container name")):
        e2 = c("run", "--rm", *w, B, "true", code=125, err=True); assert e in e2, (w, e2)
    assert c("ps", "-aq") == "" and not [x for x in there() if ".c-" in x] and os.listdir(AT + "/c") == [] and os.listdir(AT + "/volumes") == [], (c("ps", "-a"), there())
    assert c("run", "--rm", B, "sh", "-c", "echo $$") == "1"
    # In the background.
    i = c("run", "-d", "--name", "one", "-l", "a=b", "-l", "c.d=e f", B, "sh", "-c", "echo out; echo err >&2; sleep 1000"); assert len(i) == 64; until(lambda: c("logs", "one") == "out")
    assert "err" in c("logs", "one", err=True) and c("ps", "-q") == i[:12] and c("ps", "--format", "{{.Names}}|{{.State}}|{{.Label \"c.d\"}}|{{.Image}}") == f"one|running|e f|{B}" and c("ps", "-q", "--filter", "label=a=c") == "" and c("ps", "-q", "-f", "label=a", "-f", "name=on") == i[:12]
    row = c("ps").splitlines(); assert re.fullmatch(r"CONTAINER ID +IMAGE +COMMAND +CREATED +STATUS +PORTS +NAMES", row[0]) and re.search(r'"sh -c echo out; ech…" +(\d+|1|Less than a) seconds? ago +Up (\d+|1|Less than a) seconds? +one$', row[1]), row
    assert "already in use" in c("run", "--name", "one", B, code=125, err=True) and "container is running" in c("rm", "one", code=1, err=True) and c("inspect", "-f", "{{.State.Running}} {{.Config.Hostname}} {{json .Config.Cmd}}", "one") == f'true {i[:12]} ["sh","-c","echo out; echo err >&2; sleep 1000"]' and json.loads(c("inspect", i[:5]))[0]["Id"] == i
    assert "sleep 1000" in c("top", "one") and c("exec", "one", "cat", "/proc/1/cmdline").split("\0")[0] == "sh"
    t = time.time(); assert c("stop", "one") == "one" and time.time() - t < 1 and c("ps", "-q") == "" and c("inspect", "-f", "{{.State.ExitCode}}", "one") == "143" and "Exited (143)" in c("ps", "-a") # with Docker it would take ten seconds
    c("run", "-d", "--name", "stubborn", B, "sh", "-c", "trap '' TERM; echo on; while :; do sleep .05; done"); until(lambda: c("logs", "stubborn")); t = time.time(); c("stop", "-t", "1", "stubborn"); assert .9 < time.time() - t < 2 and c("wait", "stubborn") == "137"; c("rm", "stubborn")
    assert c("start", "one") == "one" == c("start", "one"); until(lambda: c("logs", "one") == "out\nout"); assert c("kill", "one") == "one" and c("wait", "one") == "137" and c("rename", "one", "two") == "" and c("rm", "two") == "two" and "No such container" in c("rm", "two", code=1, err=True)
    c("run", "-d", "--name", "polite", "--stop-signal", "USR1", B, "sh", "-c", "trap 'echo bye; exit 3' USR1; echo on; while :; do sleep .05; done"); until(lambda: c("logs", "polite")); t = time.time(); c("stop", "polite"); assert time.time() - t < 2 and c("logs", "polite") == "on\nbye" and c("wait", "polite") == "3"; c("rm", "polite")
    c("run", "-d", "--name", "gone", "--rm", B, "true"); until(lambda: c("ps", "-aq") == "")
    assert c("create", "--name", "later", B) and "Created" in c("ps", "-a") and c("start", "-a", "later") == "hello from 0" and c("rm", "later")
    # Nobody asks and nothing runs: nothing is there.
    until(lambda: S.p.poll() is not None, 12, "the service does not sleep"); n = S.starts; assert c("ps", "-aq") == "" and S.starts == n + 1; S.end()

class Terminal:
    def __init__(self, *w, rows=24, cols=80):
        import fcntl, pty, struct, termios; self.pid, self.fd = pty.fork()
        if self.pid == 0: fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("4H", rows, cols, 0, 0)); os.execvp("containers", ["containers", *w])
        self.got = b""
    def see(self, what, wait=10):
        import select; end = time.monotonic() + wait
        while what.encode() not in self.got:
            assert time.monotonic() < end and select.select([self.fd], [], [], 1)[0] is not None, (what, self.got)
            if select.select([self.fd], [], [], .1)[0]:
                try: self.got += os.read(self.fd, 9999)
                except OSError: assert what.encode() in self.got, (what, self.got); break
        before, _, self.got = self.got.partition(what.encode()); return before.decode()
    def type(self, s): os.write(self.fd, s.encode())
    def size(self, rows, cols): import fcntl, struct, termios; fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("4H", rows, cols, 0, 0))
    def end(self, code): _, st = os.waitpid(self.pid, 0); os.close(self.fd); assert os.waitstatus_to_exitcode(st) == code, st
def terminals():
    S = begin(); t = Terminal("run", "-it", "--name", "t", B, "sh", rows=33, cols=99); t.see("# "); t.type("python3.11 -c 'import os; print(os.get_terminal_size(0), os.ttyname(0), os.isatty(2))'\r"); t.see("columns=99, lines=33"); t.see("/dev/pts/"); t.see("True"); t.see("# ")
    t.size(40, 120); until(lambda: c("exec", "t", "python3.11", "-c", "import os; print(os.get_terminal_size(os.open('/proc/1/fd/0', 0))[:])") == "(120, 40)")
    t.type("sleep 100\r"); time.sleep(.3); t.type("\x03"); t.see("# "); t.type("echo $((6*7))\r"); t.see("\n42"); t.see("# ") # ctrl-c goes to the program
    t.type("\x10\x11"); t.end(0); assert c("ps", "--format", "{{.Names}}") == "t" # let go of
    t = Terminal("attach", "t"); t.type("echo again\r"); t.see("\r\nagain"); t.type("exit 5\r"); t.end(5); assert c("wait", "t") == "5" and "columns=99" in c("logs", "t"); c("rm", "t")
    c("run", "-d", "--name", "x", B, "sleep", "1000"); t = Terminal("exec", "-it", "x", "sh"); t.see("# "); t.type("echo $((6*7)); exit 4\r"); t.see("\n42"); t.end(4)
    c("exec", "x", "sh", "-c", "exit 9", code=9); c("exec", "x", "nothing", code=127); assert c("exec", "-i", "x", "cat", given="through") == "through" and c("exec", "-u", "33", "-w", "/tmp", "-e", "A=1", "x", "sh", "-c", "id -u; pwd; echo $A") == "33\n/tmp\n1" and c("exec", "-d", "x", "sh", "-c", "sleep 99") == ""; until(lambda: "sleep 99" in c("top", "x"))
    # Whoever goes away takes what was started for them along, and ctrl-c ends an ordinary one.
    p = subprocess.Popen(["containers", "exec", "x", "sleep", "98"]); until(lambda: "sleep 98" in c("top", "x")); p.kill(); p.wait(); until(lambda: "sleep 98" not in c("top", "x"))
    p = subprocess.Popen(["containers", "run", "--rm", "--name", "i", B, "sh", "-c", "trap 'exit 6' INT; while :; do sleep .05; done"]); until(lambda: "i" in c("ps", "--format", "{{.Names}}").split("\n")); time.sleep(.3); p.send_signal(signal.SIGINT); assert p.wait(5) == 6
    p = subprocess.Popen(["containers", "logs", "-f", "x"], stdout=subprocess.PIPE); c("rm", "-f", "x"); assert p.wait(5) == 0; S.end()

def logs():
    S = begin(); c("run", "-d", "--name", "l", B, "sh", "-c", "for i in 1 2 3; do echo line $i; done; printf half; sleep .7; echo ' whole'; sleep .5; echo last"); p = subprocess.Popen(["containers", "logs", "-f", "l"], stdout=subprocess.PIPE, text=True); assert p.communicate(timeout=10)[0] == "line 1\nline 2\nline 3\nhalf whole\nlast\n"
    assert c("logs", "--tail", "2", "l") == "half whole\nlast" and c("logs", "-n", "0", "l") == "" and re.fullmatch(r"(20\d\d-\d\d-\d\dT[\d:.]+Z line \d\n){3}20[^ ]+ half whole\n20[^ ]+ last", c("logs", "-t", "l")) and c("logs", "--since", "1h", "l").count("line") == 3 and c("logs", "--since", "2030-01-01T00:00:00Z", "l") == ""
    # More than is kept: the oldest goes, and nobody waits for anybody.
    t = time.time(); c("run", "--name", "much", B, "python3.11", "-c", "import sys\nfor i in range(450000): sys.stdout.write(f'{i:07} ' + 'x' * 55 + '\\n')"); t = time.time() - t; l = c("logs", "much").split("\n"); first = int(l[0][:7]) if len(l[0]) == 63 else int(l[1][:7]); assert int(l[-1][:7]) == 449999 and len(l) > 150000 and [int(x[:7]) for x in l[1:]] == list(range(int(l[1][:7]), 450000)), (len(l), l[0], l[-1]); print(f"  29 MB said in {t:.1f} s, {len(l)} of 450000 lines kept"); c("rm", "l", "much"); S.end()

def places():
    S = begin(); py = "import os; s = os.stat('/v'); print(oct(s.st_mode), s.st_uid, s.st_gid, sorted(os.listdir('/v')))"
    # A volume begins with what the image has there, stays, and belongs to who uses it.
    assert c("run", "--rm", "-v", "data:/srv", R + "made:1", "echo more > more; ls") == "first\nmore" and c("run", "--rm", "-v", "data:/v:ro", B, "python3.11", "-c", py) == "0o40750 33 44 ['first', 'more']" and c("run", "--rm", "-v", "data:/v:ro", B, "sh", "-c", "echo x 2>/dev/null > /v/x || echo no") == "no"
    assert c("volume", "ls", "-q") == "data" and "in use" in (c("create", "--name", "k", "-v", "data:/x", B) and c("volume", "rm", "data", code=1, err=True)); c("rm", "k"); assert c("volume", "rm", "data") == "data" and c("volume", "ls", "-q") == "" and os.listdir(AT + "/volumes") == []
    # Without a name it goes with its container if that is wanted.
    c("run", "--name", "a", R + "made:1", "true"); assert len(c("volume", "ls", "-q")) == 64; c("rm", "a"); assert len(c("volume", "ls", "-q")) == 64 and c("volume", "prune", "-f") and c("volume", "ls", "-q") == ""; c("run", "--name", "a", R + "made:1", "true"); c("rm", "-v", "a"); assert c("volume", "ls", "-q") == ""
    # A folder from outside, as far as everybody may read it.
    os.makedirs("/data/out/in", exist_ok=True); open("/data/out/file", "w").write("outside"); open("/data/out/closed", "w").write("x"); os.chmod("/data/out/closed", 0o600); assert c("run", "--rm", "-v", "./out:/v", B, "sh", "-c", "cat /v/file; cat /v/closed 2>/dev/null || echo ' no'; echo x 2>/dev/null > /v/new || echo no; id -u", cwd="/data") == "outside no\nno\n0"
    assert c("run", "--rm", "--tmpfs", "/t", "--read-only", "-v", "w:/w", B, "sh", "-c", "echo x > /t/x; echo x > /w/x; echo x 2>/dev/null > /x || echo no; echo x 2>/dev/null > /etc/x || echo no; cat /t/x /w/x; python3.11 -c 'import os; print(oct(os.stat(\"/t\").st_mode), len(os.listdir(\"/dev/shm\")))'") == "no\nno\nx\nx\n0o41777 0"; c("volume", "rm", "w")
    # What is changed in one is in no other, and stays until it goes.
    c("run", "--name", "a", B, "sh", "-c", "echo mine > /new; rm /etc/group"); assert c("run", "--rm", B, "ls", "/etc/group") == "/etc/group"; c("start", "a"); assert "Exited (1)" in until(lambda: "Exited" in c("ps", "-a") and c("ps", "-a")); c("rm", "a")
    assert c("run", "--rm", "--mount", "type=volume,src=m,dst=/m", "--mount", "type=bind,src=/data/out,dst=/o,readonly", B, "sh", "-c", "echo 1 > /m/1; cat /m/1 /o/file") == "1\noutside"; c("volume", "rm", "m")
    # Nothing else is there, and limits are kept.
    assert c("run", "--rm", B, "sh", "-c", "for x in /data /run/containers.socket /dev/store /dev/vda /sbin/init; do [ -e $x ] && echo $x is there; done; echo looked") == "looked"
    c("run", "--rm", "-m", "64m", B, "python3.11", "-c", "x = bytearray(200 << 20)", code=137); assert "Resource" in c("run", "--rm", "--pids-limit", "5", B, "python3.11", "-c", "import os\nfor i in range(9): os.fork() or (__import__('time').sleep(1), os._exit(0))", code=1, err=True)
    assert c("run", "--rm", "--cap-drop", "ALL", "--cap-add", "CHOWN", B, "python3.11", "-c", "import os; os.chown('/tmp', 5, 5); print([l.split()[1] for l in open('/proc/self/status') if l.startswith('CapEff')])") == "['0000000000000001']"; S.end()

def nets():
    S = begin(); serve = "import socket, sys\ns = socket.socket(); s.setsockopt(1, 2, 1); s.bind(('0.0.0.0', 80)); s.listen(); print('on', flush=True)\nwhile True: x, a = s.accept(); x.sendall(f'{sys.argv[1]} {a[0]}'.encode()); x.close()"
    ask = "import socket, sys; s = socket.create_connection((sys.argv[1], int(sys.argv[2])), 3); print(s.recv(99).decode(), s.getsockname()[0])"
    assert c("network", "create", "inner") == "inner"; c("run", "-d", "--name", "web", "--network", "inner", "--network-alias", "www", "-p", "8080:80", "-p", "127.0.0.1:0:80", B, "python3.11", "-c", serve, "web"); c("run", "-d", "--name", "other", B, "python3.11", "-c", serve, "other"); until(lambda: c("logs", "web") == "on" == c("logs", "other"))
    for n in ("web", "www"): assert c("run", "--rm", "--network", "inner", B, "python3.11", "-c", ask, n, "80") == "web 172.18.0.3 172.18.0.3"
    for w in (("--network", "inner", "other"), ("web",), ("--network", "none", "web"), ("172.18.0.2",), ("172.17.0.1",), ("--network", "inner", "172.18.0.99")): t = time.time(); c("run", "--rm", *w[:-1], B, "python3.11", "-c", ask, w[-1], "80", code=1); assert time.time() - t < 1, w
    def get(port, ip="127.0.0.1"): s = socket.create_connection((ip, port), 3); return s.recv(99).decode()
    assert get(8080) == "web 172.18.0.1" and re.search(r"0.0.0.0:8080->80/tcp, 127.0.0.1:(\d+)->80/tcp", c("ps")); port = int(c("port", "web", "80").split("\n")[1].split(":")[1]); assert get(port) == "web 172.18.0.1"
    assert "ddress" in c("run", "--rm", "-p", "8080:80", B, "true", code=125, err=True) and "active endpoints" in c("network", "rm", "inner", code=1, err=True) and c("inspect", "-f", "{{.NetworkSettings.Networks.inner.IPAddress}}", "web") == "172.18.0.2"
    assert c("run", "--rm", B, "python3.11", "-c", "import socket\nfor k in 1, 2:\n    try: socket.socket(10, k).connect(('2001:db8::1', 80)); print('?')\n    except OSError as e: print(e.errno)") == "101\n101"
    c("restart", "-t", "0", "web"); until(lambda: c("logs", "web") == "on\non"); assert get(8080) == "web 172.18.0.1"; c("rm", "-f", "web", "other")
    try: get(8080); assert False
    except ConnectionRefusedError: pass
    assert c("run", "--rm", "--network", "none", B, "python3.11", "-c", "import socket; print([n for _, n in socket.if_nameindex()])") == "['lo']" and c("run", "--rm", "--add-host", "far:10.1.2.3", "--dns", "9.9.9.9", B, "sh", "-c", "cat /etc/hosts /etc/resolv.conf").endswith("10.1.2.3\tfar\nnameserver 9.9.9.9"); assert c("network", "rm", "inner") == "inner" and c("network", "ls", "-q") == "bridge"; S.end()

def staying():
    "restarting, health, and everything that goes away at once"
    S = begin(); c("run", "-d", "--name", "r", "--restart", "on-failure:3", B, "sh", "-c", "echo x; exit 2"); until(lambda: c("inspect", "-f", "{{.State.Status}} {{.RestartCount}}", "r") == "exited 3"); assert c("logs", "r") == "x\nx\nx\nx"; c("rm", "r")
    c("run", "-d", "--name", "h", "--health-cmd", "cat /tmp/well", "--health-interval", "1s", "--health-retries", "1", B, "sleep", "1000"); until(lambda: "(unhealthy)" in c("ps")); c("exec", "h", "sh", "-c", "echo > /tmp/well"); until(lambda: "(healthy)" in c("ps"))
    for n, w in (("always", ("--restart", "always")), ("once", ()), ("ended", ("--restart", "unless-stopped")), ("brief", ("--rm",))): c("run", "-d", "--name", n, *w, B, "sh", "-c", "trap 'echo bye; exit 0' TERM; echo on; while :; do sleep .05; done")
    c("stop", "ended"); until(lambda: c("logs", "always") == "on" == c("logs", "once") == c("logs", "brief"))
    # A keeper is killed: its container goes, too, and can start again.
    def keeper(n): i = c("inspect", "-f", "{{.State.Pid}}", n); return int([l.split()[1] for l in open(f"/proc/{i}/status") if l.startswith("PPid")][0])
    pid = c("inspect", "-f", "{{.State.Pid}}", "h"); os.kill(keeper("h"), 9); until(lambda: f" {pid} " not in open("/proc/cells").read()); assert c("inspect", "-f", "{{.State.Status}} {{.State.ExitCode}}", "h") == "exited 137"; c("start", "h"); assert "Up" in c("ps", "-f", "name=h"); c("rm", "-f", "h")
    # The system goes off and comes again.
    t = time.time(); S.end(); assert time.time() - t < 3 and not [l for l in open("/proc/cells").read().split("\n")[1:] if " c-" in l], open("/proc/cells").read(); S = Service(); until(lambda: c("logs", "always") == "on\nbye\non"); assert sorted(c("ps", "--format", "{{.Names}}").split("\n")) == ["always"] and sorted(c("ps", "-a", "--format", "{{.Names}}").split("\n")) == ["always", "ended", "once"], c("ps", "-a")
    # And without having been told: the service, its keepers and all are gone at once.
    S.on = False; subprocess.run(["pkill", "-9", "-x", "containers"]); S.t.join(); S = Service(); until(lambda: "always" in c("ps", "--format", "{{.Names}}")); until(lambda: c("logs", "always") == "on\nbye\non\non"); c("rm", "-f", "always", "once", "ended")
    # Many at once.
    t = time.time(); l = [subprocess.Popen(["containers", "run", "-d", "--name", f"m{i}", B, "sleep", "1000"], stdout=subprocess.DEVNULL) for i in range(30)]; assert not any(p.wait(30) for p in l); t = time.time() - t; assert len(c("ps", "-q").split("\n")) == 30 and len({c("inspect", "-f", "{{.NetworkSettings.IPAddress}}", f"m{i}") for i in range(30)}) == 30
    def kb(p): return sum(int(x.split()[1]) for x in open(f"/proc/{p}/smaps_rollup") if x.startswith("Private_")) if os.path.exists(f"/proc/{p}/smaps_rollup") else 0
    k = keeper("m7"); print(f"  30 started at once in {t:.1f} s; a keeper has {kb(k)} kB of its own, the service {kb(S.p.pid)} kB"); t = time.time(); c("rm", "-f", *[f"m{i}" for i in range(30)]); print(f"  and removed in {time.time() - t:.1f} s"); assert c("ps", "-aq") == "" and not [x for x in there() if ".c-" in x]
    assert c("images", "-q") and c("system", "prune", "-f") is not None; c("rmi", B); assert c("images", "-q") == "" and not [x for x in there() if x.startswith("10004")], there(); S.end()

def whole(n):
    "in the whole system, which goes off and comes again in between (system.sh)"
    def sleeps(): return re.search(r"(?m)^containers .*sleeps", subprocess.run(["sys"], capture_output=True, text=True).stdout)
    def get(port): s = socket.create_connection(("127.0.0.1", port), 3); return s.recv(99).decode()
    if n == "1":
        until(sleeps, 20); serve(); begin(False); up = "import socket, os\nopen('/times', 'a').write('x')\ns = socket.socket(); s.bind(('0.0.0.0', 80)); s.listen()\nwhile True: x, a = s.accept(); x.sendall(open('/times').read().encode()); x.close()"
        c("run", "-d", "--name", "stays", "--restart", "unless-stopped", "-p", "80:80", B, "python3.11", "-c", up); c("run", "-d", "--name", "goes", B, "sleep", "1000"); c("run", "-d", "--name", "off", "--restart", "always", B, "sleep", "1000"); c("stop", "off"); until(lambda: subprocess.run(["containers", "exec", "stays", "ls", "/times"]).returncode == 0); time.sleep(.2); assert get(80) == "x"
        # Who may: root, and the group.
        def by(*a): return subprocess.run(["setpriv", "--reuid=1000", "--regid=1000", *a, "containers", "ps", "-q"], capture_output=True, text=True)
        assert len(by("--groups=10004").stdout.split()) == 2 and (r := by("--clear-groups")).returncode and "may use it" in r.stderr, r
    else: until(lambda: c("ps", "--format", "{{.Names}}") == "stays", 20); until(lambda: subprocess.run(["containers", "exec", "stays", "grep", "xx", "/times"]).returncode != 9); time.sleep(.5); same(get(80), "xx"); same(c("inspect", "-f", "{{.State.Status}}", "goes", "off"), "exited\nexited"); c("rm", "-f", "stays", "goes", "off"); until(sleeps, 20)
    print("whole", n, "ok")
def setup():
    store("format vda"); store("open vda"); store("create vda:data"); os.makedirs("/data", exist_ok=True); store("mount vda:data /data"); os.mkdir(AT, 0o700); os.chown(AT, LEADER, LEADER); serve()
if __name__ == "__main__":
    if sys.argv[1] == "whole": whole(sys.argv[2]); sys.exit()
    setup()
    for f in [globals()[n] for n in sys.argv[1:]]: t = time.time(); f(); print(f"{f.__name__}: ok ({time.time() - t:.1f} s)", flush=True)
    print("CONTAINERS PASS")
