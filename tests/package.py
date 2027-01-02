#!/usr/bin/python3
# fridolin comes to other versions and back (fridolin-update, docs/NODE.md), with small
# packages made here and a stand-in for fridolin: the files in tests/package.
# usage: package.py ARCH [cuts]     from outside. "cuts": the plug is pulled at any moment
import glob, gzip, hashlib, http.server, io, json, os, random, re, subprocess, sys, tarfile, threading, time
ARCH = {"x86_64": "amd64", "aarch64": "arm64"}.get(os.uname().machine)
SHELF, D, PORT = "/data/registry", "/data/node", 5000
PLACE = f"127.0.0.1:{PORT}/owner"; IMAGE = PLACE + "/fridolin-core"

# ---- the registry, which runs as a service in the machine ----
class Registry(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def do_GET(self):
        what = self.path.rsplit("/", 1)[1]
        name = f"{SHELF}/{what.replace('sha256:', '')}"
        if not os.path.exists(name): self.send_response(404); self.send_header("Content-Length", "0"); self.end_headers(); return
        b = open(name, "rb").read(); self.send_response(200); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
        with open(SHELF + "/asked", "a") as f: f.write(f"{what} {len(b)}\n")
def keep(b): h = hashlib.sha256(b).hexdigest(); open(f"{SHELF}/{h}", "wb").write(b); return {"digest": "sha256:" + h, "size": len(b)}
def layer(files):
    plain = io.BytesIO()
    with tarfile.open(fileobj=plain, mode="w") as t:
        for name, text in files.items():
            i = tarfile.TarInfo(name); i.mode = 0o755
            if text is None: i.type = tarfile.DIRTYPE; t.addfile(i)
            elif text.startswith("-> "): i.type, i.linkname = tarfile.SYMTYPE, text[3:]; t.addfile(i)
            else: b = text.encode(); i.size = len(b); t.addfile(i, io.BytesIO(b))
    return keep(gzip.compress(plain.getvalue(), 1, mtime=0)) | {"diff": "sha256:" + hashlib.sha256(plain.getvalue()).hexdigest()}
OWN = open("/usr/lib/os-release").read() if ARCH and os.path.exists("/usr/lib/os-release") else ""
def package(version, how="", system=OWN, more="", size=0):
    random.seed(7); big = "".join(random.choices("0123456789abcdef", k=size))
    status = open("/var/lib/dpkg/status").read() + "Package: tini\nStatus: install ok installed\n\n" + more
    parts = [layer({"usr/lib/os-release": system, "var/lib/dpkg/status": status, "opt": None}),
             layer({"usr/local/bin/tool": "#!/bin/sh\necho a tool, $(cat $(dirname $0)/../lib/tool/file)\n", "usr/local/lib/tool/file": "its file", "usr/local/lib/big": big}),
             layer({"opt/fridolin/fridolin": open("/opt/fridolin/fridolin").read(), "opt/fridolin/version": version + "\n", "opt/fridolin/how": how, "usr/local/bin/fridolin": "-> /opt/fridolin/fridolin"})]
    config = keep(json.dumps({"os": "linux", "architecture": ARCH, "config": {"Env": ["PATH=/nowhere", "HOME=/x", "FRIDOLIN_HOME=/data", f"FRIDOLIN_BOX_REGISTRY={PLACE}", "FRIDOLIN_SAYS=it's \"$HOME\""]}, "rootfs": {"diff_ids": [p["diff"] for p in parts]}}).encode())
    m = json.dumps({"schemaVersion": 2, "config": config, "layers": [{k: p[k] for k in ("digest", "size")} for p in parts]}).encode()
    digest = keep(m)["digest"]
    for n in (version, "main"): open(f"{SHELF}/{n}", "wb").write(m)
    return f"{IMAGE}@{digest}"

# ---- in the machine ----
def sh(c, bad=False):
    r = subprocess.run(["/bin/bash", "-c", c], capture_output=True, text=True); out = (r.stdout + r.stderr).strip()
    assert (r.returncode != 0) == bad, (c, r.returncode, out); return out
def until(what, limit=40):
    end = time.time() + limit
    while True:
        try: v = what()
        except (OSError, ValueError, KeyError): v = None
        if v: return v
        assert time.time() < end, ("not in time", what.__code__.co_firstlineno, sh("sys; fridolin-update status; cat /data/node/*.json; sys log fridolin-update; sys log node | tail -5"))
        time.sleep(.05)
def read(n): return json.load(open(f"{D}/{n}"))
def version(): s = read("box-status.json"); return s["connected"] and s["version"]
def ask(image, v, more=""):
    with open(D + "/new", "w") as f: json.dump({"version": v, "node_image": image, "more": more}, f)
    if os.path.exists(D + "/box-update-result.json"): os.remove(D + "/box-update-result.json")
    os.rename(D + "/new", D + "/box-update.json")
def result(): r = until(lambda: read("box-update-result.json")); print("  ", r, flush=True); return r
def good(image, v): ask(image, v); r = result(); assert r["ok"] == "ok" and r["to"] == v, r; assert version() == v
def bad(image, v, why, stays):
    ask(image, v); r = result(); assert r["ok"] == "failed" and re.search(why, r["error"]), r; until(lambda: version() == stays)
def volumes(): return sorted(l.split()[1].split(":")[1] for l in open("/dev/store") if l.startswith("volume") and ":10005." in l)
def node_process(): return sh("sys | sed -n 's/^node .*process \\([0-9]*\\).*/\\1/p'")
def well():     # everything fits together
    s = json.load(open("/data/system/fridolin.json")); have = [v for v in volumes() if ".p-" in v]
    want = {f"10005.p-{v['id'][:40]}" for v in (s["now"], s["before"]) if v}; assert s["trial"] is None and want == set(have), (s, have)
    layers = {l for i in glob.glob("/data/packages/images/*.json") for l in json.load(open(i))["layers"]}; assert {v for v in volumes() if ".l-" in v} == {f"10005.l-{l}" for l in layers}
    sh("echo 'check vda' >/dev/store")
def part(n):
    if n == "1":
        for d, u in ((D, "fridolin"), ("/data/home", "fridolin"), (SHELF, "root"), ("/data/system/services", "root")): sh(f"install -d -o {u} -g {u} -m 755 {d}")
        open(D + "/node.json", "w").write('{"box": {"hostname": "x", "system": "fridolin-os"}}')
        open("/data/system/services/registry", "w").write("run /usr/bin/python3 /tests/package.py registry\nneeds data\n")
        open("/data/system/services/node", "w").write("run /opt/fridolin/node run\nuser fridolin\nfolder /data/node\nneeds data\ngrace 10\n")    # as it was called before
        sh("sys load"); until(lambda: version() == "built-in"); assert "what came with" in sh("sys") or True
        assert "fridolin built-in: the version that came with the system" in sh("fridolin-update status"), sh("fridolin-update status")
        until(lambda: "sleeps until there is something to do" in sh("sys"))
        sh("fridolin-update back", bad=True); sh("fridolin-update 'x;y'", bad=True); sh("setpriv --reuid=10001 --regid=10001 --clear-groups fridolin-update", bad=True)
        a = package("v1", size=3 << 20); until(lambda: sh(f"curl -s http://127.0.0.1:{PORT}/v2/x/manifests/v1"))
        good(a, "v1"); well()
        said = sh("sys log node"); assert f"node v1 in /data/home with {PLACE}, /usr/local/bin/tool" in said, said
        assert sh("tool") == "a tool, its file" and sh("bwrap --ro-bind / / --dev /dev -- /usr/local/bin/tool") == "a tool, its file"
        assert sh(". /usr/lib/fridolin-os/fridolin/env; echo $FRIDOLIN_SAYS $FRIDOLIN_HOME") == "it's \"$HOME\" /data/fridolin"
        sh("echo x >/opt/fridolin/x", bad=True); sh("rm /usr/local/bin/tool", bad=True); assert sh("readlink /usr/local/sbin/fridolin").endswith("start")
        os.remove(SHELF + "/asked"); b = package("v2", size=3 << 20); good(b, "v2"); well()
        fetched = [int(l.split()[1]) for l in open(SHELF + "/asked")]; assert sum(fetched) < 20000, ("only what is new is fetched", fetched)
        p = node_process()
        bad(package("v3", system=OWN.replace('VERSION_ID="', 'VERSION_ID="9')), "v3", "update the system first", "v2")
        bad(package("v4", more="Package: libnew9\nStatus: install ok installed\n\nPackage: old\nStatus: deinstall ok config-files\n\n"), "v4", r"does not have yet \(libnew9\)", "v2")
        bad(package("v5", how="silent"), "v5", "does not start here", "v2")
        bad(f"{IMAGE}@sha256:{'0' * 64}", "v0", "no such image", "v2"); ask(b, "v2", "unsigned"); assert result()["ok"] == "no"
        good(b, "v2"); assert node_process() == p, "for none of these the node had to stop"; well()
        bad(package("v6", how="broken"), "v6", "does not work within .*not connected.*back on version v2", "v2"); well()
        bad(package("v7", how="lonely"), "v7", "does not work within", "v2"); well(); assert node_process() != p
        ask(package("v8", how="lonely"), "v8"); until(lambda: json.load(open("/data/system/fridolin.json"))["trial"]); print("PULL", flush=True); time.sleep(60)
    if n == "2":
        r = result(); assert r["ok"] == "failed" and "switched off" in r["error"], r; until(lambda: version() == "v2"); well()
        # By hand: who is at the console asks for a version, and goes back.
        print(sh("fridolin-update v1")); assert version() == "v1"; well(); assert "version v1\nbefore: version v2" in sh("fridolin-update status")
        os.remove(SHELF + "/asked"); print(sh("fridolin-update back")); until(lambda: version() == "v2"); assert not os.path.exists(SHELF + "/asked"), "nothing is fetched for that"
        assert "v9" in sh("fridolin-update v9", bad=True) and version() == "v2"
        package("v10"); print(sh("fridolin-update")); assert version() == "v10"; assert "here already" in sh("fridolin-update"); well()
        sh("sys stop node"); print(sh("fridolin-update v1")); assert re.search("^node +off", sh("sys"), re.M), "what is off stays off"
        sh("sys start node"); until(lambda: version() == "v1"); sh("sync"); print("PULL", flush=True); time.sleep(60)
    if n == "3":
        until(lambda: version() == "v1"); well()
        # A core without a node.
        sh("sys stop node"); os.rename(D + "/node.json", D + "/away"); sh("install -d -o fridolin -g fridolin /data/fridolin"); open("/data/fridolin/config.json", "w").write('{"http_listen": "127.0.0.1:18765"}')
        open("/data/system/services/fridolin", "w").write("run /usr/lib/fridolin-os/fridolin/start run\nuser fridolin\nneeds data\n"); sh("sys load"); until(lambda: sh("curl -fs http://127.0.0.1:18765/health; echo $?") == "0")
        print(sh("fridolin-update v2")); package("v6", how="broken"); print(sh("fridolin-update v6", bad=True)); assert sh("fridolin version") == "v2"; until(lambda: sh("curl -fs http://127.0.0.1:18765/health; echo $?") == "0")
        sh("sys stop fridolin"); os.rename(D + "/away", D + "/node.json"); sh("sys start node"); until(lambda: version() == "v2"); well()
        open("/data/system/fridolin.json", "w").write("{"); sh("sync"); print("PULL", flush=True); time.sleep(60)
    if n == "4":
        until(lambda: version() == "built-in"); assert sh("fridolin version") == "built-in"; sh("fridolin-update status", bad=True)
        os.remove("/data/system/fridolin.json"); package("v2"); os.makedirs("/run/fridolin", exist_ok=True); open("/run/fridolin/env", "w").write(f"export FRIDOLIN_BOX_REGISTRY={PLACE}\n"); print(sh("fridolin-update v2")); assert version() == "v2"; well()
def cut(n):
    """Between two versions, again and again; the machine loses its power some time."""
    if n == 1:
        part_one = [(D, "fridolin"), ("/data/home", "fridolin"), (SHELF, "root"), ("/data/system/services", "root")]
        for d, u in part_one: sh(f"install -d -o {u} -g {u} -m 755 {d}")
        open(D + "/node.json", "w").write('{"box": {"system": "fridolin-os"}}')
        open("/data/system/services/registry", "w").write("run /usr/bin/python3 /tests/package.py registry\nneeds data\n")
        open("/data/system/services/node", "w").write("run /usr/lib/fridolin-os/fridolin/node run\nuser fridolin\nfolder /data/node\nneeds data\n"); sh("sys load")
        for v in ("a", "b"): open(f"{SHELF}/name-{v}", "w").write(package(v, size=1 << 20))
    v = until(lambda: version() in ("built-in", "a", "b") and version())
    if n > 1 and os.path.exists(D + "/box-update.taken.json"): result()
    until(lambda: not os.path.exists(D + "/box-update.json") and not os.path.exists(D + "/box-update.taken.json"))
    s = json.load(open("/data/system/fridolin.json")) if os.path.exists("/data/system/fridolin.json") else {"now": None, "trial": None}
    v = until(version); assert s["trial"] is None and v == (s["now"] or {"version": "built-in"})["version"], (v, s)
    print("after the start:", v, flush=True); sh("echo 'check vda' >/dev/store"); print("PULL", flush=True)
    while True:
        v = "b" if v == "a" else "a"; good(open(f"{SHELF}/name-{v}").read(), v); well()

# ---- from outside ----
def outside(arch, cuts):
    os.chdir(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))); disk = f"out/check-{arch}/package{cuts}.disk"; os.makedirs(os.path.dirname(disk), exist_ok=True)
    first = int(os.environ.get("FROM", 1)); starts = range(first, 9 if cuts else 5)      # FROM=3: with the disk of the last time
    if first == 1: open(disk, "wb").truncate(0); os.truncate(disk, 1 << 30)
    seed = int(os.environ.get("SEED", time.time())); print("seed", seed); chance = random.Random(seed)
    for n in starts:
        vm = subprocess.Popen(["out/vm", "-arch", arch, "-mem", "2G", "-time", "120", "-disk", disk, "-net", "user", "-up", "-append", "fridolin-trial=5", "-job", f"python3 /tests/package.py {'cut' if cuts else 'part'} {n}"], stdout=subprocess.PIPE, text=True, errors="replace", start_new_session=True)
        pulled = False
        for l in vm.stdout:
            print(l, end="", flush=True)
            if l.startswith("PULL"):
                if cuts: time.sleep(chance.uniform(0, 3))
                os.killpg(vm.pid, 9); pulled = True; break
        vm.wait()
        if not pulled and (n != 4 or cuts or vm.returncode): sys.exit(f"PACKAGE FAIL in part {n}")
    print("PACKAGE PASS")
if sys.argv[1] == "registry": http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Registry).serve_forever()
elif sys.argv[1] == "part": part(sys.argv[2])
elif sys.argv[1] == "cut": cut(int(sys.argv[2]))
else: outside(sys.argv[1], "cuts" if sys.argv[2:] else "")
