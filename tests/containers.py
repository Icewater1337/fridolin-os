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
def base():
    if not BASE: BASE.append(layer(folder("bin/"), folder("etc/"), folder("tmp", 0o1777), entry("etc/passwd", b"root:x:0:0::/root:/bin/sh\nweb:x:33:44::/srv:/bin/sh\n"), entry("etc/group", b"root:x:0:\nweb:x:44:\nmore:x:50:web\n"), *programs("/bin/sh", "/usr/bin/id", "/bin/cat", "/bin/sleep", "/bin/ls", "/usr/bin/env", "/bin/stat", "/usr/bin/python3.11")))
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

def setup():
    store("format vda"); store("open vda"); store("create vda:data"); os.makedirs("/data", exist_ok=True); store("mount vda:data /data"); os.mkdir(AT, 0o700); os.chown(AT, LEADER, LEADER); serve()
if __name__ == "__main__":
    setup()
    for f in [globals()[n] for n in sys.argv[1:]] or (fetching,): t = time.time(); f(); print(f"{f.__name__}: ok ({time.time() - t:.1f} s)", flush=True)
    print("CONTAINERS PASS")
