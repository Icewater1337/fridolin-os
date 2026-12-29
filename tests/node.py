#!/usr/bin/env python3
# This system as a node: two machines, one with fridolin's core and one that
# joins it with "fridolin-join", as its user would. They see each other only over
# a Tailscale network of our own on the computer (tests/tailnet). Runs on the
# computer: tests/node.py ARCH [MINUTES] (make fridolin-node). With MINUTES it
# goes on that long, pulls a plug or stands still now and then, and shows memory.
# The core is unpaired and empty, the AI is the fake one.
import base64, http.client, json, os, random, re, signal, socket, subprocess, sys, threading, time
os.chdir(os.path.dirname(os.path.abspath(__file__)) + "/.."); arch = sys.argv[1]; minutes = float(sys.argv[2]) if len(sys.argv) > 2 else 0
folder = os.environ.get("FOLDER", f"out/node-{arch}"); image = os.environ.get("IMAGE", f"out/system-{arch}.img"); os.makedirs(folder, exist_ok=True); slow = 1 if arch == "arm64" else 6 # emulated on the Mac
PACE = float(os.environ.get("PACE", 1)) # 0: one round right after the other
helpers = []; machines = {}; token = ""; PORT = 0

def helper(*command):
    p = subprocess.Popen(command, stdout=subprocess.PIPE, text=True); helpers.append(p); port = p.stdout.readline().strip()
    threading.Thread(target=lambda: [0 for _ in p.stdout], daemon=True).start(); return port
ai = helper(sys.executable, "tests/claude-run/mock.py", "0"); net = helper("out/tailnet-for-tests")
SETTINGS = f"TS_CONTROL_URL=http://10.0.2.2:{net} ANTHROPIC_BASE_URL=http://10.0.2.2:{ai} CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1".split()

# Nothing of a test goes to anybody outside.
ALONE = "echo 127.0.0.1 acme-v02.api.letsencrypt.org api.anthropic.com platform.claude.com console.anthropic.com claude.ai statsig.anthropic.com >>/etc/hosts"

def end(why=""):
    for m in machines.values(): m.plug()
    for p in helpers: p.kill()
    if why:
        for m in machines.values(): print(f"--- {m.name}\n" + "\n".join(l[:300] for l in m.said[-40:]))
        print("NODE FAIL", why)
    sys.stdout.flush(); os._exit(bool(why))

signal.signal(signal.SIGTERM, lambda *_: end("stopped"))

class Machine:
    def __init__(self, name, job, card="user", new=False):
        self.name = name; self.said = []; self.began = time.time(); disk = f"{folder}/{name}.disk"
        if new:
            with open(disk, "wb") as f: f.truncate(4 << 30)
        self.p = subprocess.Popen(["out/vm", "-arch", arch, "-mem", "3G", "-image", image, "-net", card, "-disk", disk, "-monitor", f"unix:{folder}/{name}.monitor,server,nowait", "-up", "-job", job],
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True)
        machines[name] = self; self.log = open(f"{folder}/{name}.log", "w" if new else "a"); self.reader = threading.Thread(target=self.listen, daemon=True); self.reader.start()
    def listen(self):
        for l in self.p.stdout:
            l = l.decode(errors="replace").rstrip(); self.said.append(l); self.log.write(l + "\n"); self.log.flush()
            # Somebody opens the link and signs in.
            for link in re.findall(r"http://10\.0\.2\.2:\d+(/auth/\S+)", l):
                c = http.client.HTTPConnection("127.0.0.1", int(net), timeout=10); c.request("GET", "/yes" + link); c.getresponse().read()
    def wait_for(self, pattern, most=60):
        stop = time.time() + most * slow; n = 0
        while time.time() < stop and (self.p.poll() is None or n < len(self.said)):
            while n < len(self.said):
                if m := re.search(pattern, self.said[n]): return m
                n += 1
            time.sleep(.02)
        end(f"{self.name} never said {pattern}")
    def stand_still(self, seconds):
        "what happens to it when its computer sleeps"
        with socket.socket(socket.AF_UNIX) as m: m.connect(f"{folder}/{self.name}.monitor"); m.sendall(b"stop\n"); time.sleep(seconds); m.sendall(b"cont\n"); time.sleep(.5)
    def plug(self):
        "pulls it: no goodbye"
        try: os.killpg(self.p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError): pass
        self.p.wait(); self.reader.join(10)

def core(new=False):
    global PORT
    with socket.socket() as f: f.bind(("127.0.0.1", 0)); PORT = f.getsockname()[1]
    set_up = "import json\nn='/data/fridolin/config.json'\nc=json.load(open(n))\nc['nodes']={**c.get('nodes',{}),'enabled':True}\nc['allowed_numbers']=['15550100001@s.whatsapp.net']; c['debounce']={'quiet_ms':0}; c['policy']={**c.get('policy',{}),'max_runs_per_hour':9999}; c['core']={**c.get('core',{}),'tailnet':{'enabled':True}}\njson.dump(c,open(n,'w'),indent=1)"
    job = f"""{ALONE}
sys stop fridolin
install -d -o fridolin -g fridolin -m 700 /data/fridolin; /opt/fridolin/start paths >/dev/null
mkdir -p /data/system/services
{{ grep -v '^#' /etc/system/services/fridolin; printf 'set %s\\n' {' '.join(SETTINGS)} ANTHROPIC_API_KEY=dummy-not-a-key FRIDOLIN_RESTIC_NODE_BOX=a-password-of-this-test; }} >/data/system/services/fridolin
echo {base64.b64encode(set_up.encode()).decode()} | base64 -d >/tmp/set-up.py; python3 /tmp/set-up.py; sys load; sys start fridolin""" if new else ALONE
    job += "\nuntil curl -fs -o /dev/null http://127.0.0.1:18765/health; do sleep .2; done; echo \"token $(cat /data/fridolin/dashboard.token)\"\ntail -n +1 -F /data/system/log/fridolin.log"
    m = Machine("core", job, f"user,hostfwd=tcp:127.0.0.1:{PORT}-:18765", new); globals()["token"] = m.wait_for(r"^token (\S+)").group(1); return m

def ask(method, path, body=None, most=60):
    stop = time.time() + 30 * slow
    while True:
        try:
            c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=most * slow); h = {"Host": "127.0.0.1:18765", "X-Bridge-Token": token, "X-Bridge-Dashboard": "1", "Content-Type": "application/json"}
            c.request(method, path, None if body is None else json.dumps(body), h); r = c.getresponse(); return r.status, r.read().decode()
        except (OSError, http.client.HTTPException) as e:
            if time.time() > stop: end(f"{method} {path}: {e}")
            time.sleep(.2)
def the_node():
    s, b = ask("GET", "/api/nodes"); l = json.loads(b).get("nodes") or [] if s == 200 else end(f"/api/nodes: {s} {b}")
    return l[0] if l else {}
def call(method, may_fail=False, **params):
    s, b = ask("POST", f"/api/nodes/{ident}/call", {"method": method, "params": params})
    if s != 200:
        if may_fail: return None
        end(f"{method} {str(params)[:200]}: {s} {b[:500]}")
    return json.loads(b)["result"]
def until(what, f, most=60):
    t = time.time()
    while time.time() < t + most * slow:
        if v := f(): return v, time.time() - t
        time.sleep(.05)
    end(what)
def expect(ok, what):
    print("ok   " if ok else "WRONG", what, flush=True)
    if not ok: end(what)

LOGIN = json.dumps({"env": {"ANTHROPIC_API_KEY": "dummy-not-a-key", **dict(x.split("=", 1) for x in SETTINGS[1:])}}) # the node's own, as somebody would set it up there
NODE = ALONE + "; tail -n 0 -F /data/system/log/node.log 2>/dev/null & while sleep 5; do set -- $(ps -eo rss,args | awk '/[f]ridolin node run/{if ($1 > a) a = $1} {s += $1} END{print a, s}'); echo \"state agent $1 KB, all programs $2 KB, files in memory $(du -skxc /tmp /run /var /root /home /etc 2>/dev/null | tail -1 | cut -f1) KB, $(awk '/^(MemFree|Cached|Slab)/{printf \"%s %d MB, \", $1, $2 / 1024}' /proc/meminfo) cells $(tail -n +2 /proc/cells | wc -l)\"; done"
c = core(new=True); print(f"ok    the core runs after {time.time() - c.began:.1f} s", flush=True)
c.wait_for(r"(?i)tailnet.*(test\.ts\.net|100\.64\.)")
s, b = ask("POST", "/api/nodes/join-code"); j = json.loads(b); expect(s == 200 and j["code"].startswith("fj-"), f"a code to join: the core is {j.get('core')}")
n = Machine("node", f"{ALONE}; export {' '.join(SETTINGS)}; install -d -o fridolin -g fridolin /data/home /data/home/.claude; echo '{LOGIN}' >/data/home/.claude/settings.json; fridolin-join {j['code']} {j['core']} box-of-ours || echo JOIN FAIL; sys; {NODE}", new=True)
until("the node does not come", the_node, 120); ident = the_node()["id"]; expect(True, f"the node asks to join after {time.time() - n.began:.1f} s")
n.wait_for("This machine is a node now")
s, b = ask("POST", f"/api/nodes/{ident}/approve"); expect(s == 200, "the device is approved"); s, b = ask("POST", f"/api/nodes/{ident}/approve-commands"); expect(s == 200, "what it offers is approved")
online = lambda: the_node().get("online") and call("host.info", may_fail=True)
i, _ = until("the node is not online", online); expect(True, f"online: {json.dumps(i)[:200]}")
r = call("exec", argv=["uname", "-a"]); expect(r["exit_code"] == 0, f"it runs a command: {r['stdout'].strip()}")
expect(call("exec", may_fail=True, argv=["cat", "/etc/passwd"]) is None, "but no other")
data = base64.b64encode(os.urandom(700 << 10)).decode(); call("fs.write", path="/data/shared/a file", data=data); expect(call("fs.read", path="/data/shared/a file")["data"] == data, "a file there and back")
expect(call("fs.read", may_fail=True, path="/data/node/node.key") is None, "its key stays with it")

# The workstation: a shell and Claude Code in a folder, each in a cell.
def shell(line, wanted):
    call("terminal.send", id=term, data=line + "\n"); seen = b""; at = 0; stop = time.time() + 30 * slow
    while time.time() < stop:
        o = call("terminal.read", id=term, offset=at, wait_ms=500); seen += base64.b64decode(o["data"] or ""); at = o["next"]
        if m := re.search(wanted, seen.decode(errors="replace")): return m
    end(f"the terminal, asked {line!r}, showed {seen[-600:]}")
t = call("terminal.open", folder="/data/work"); term = t["id"]; expect(t["sandbox"] == "bwrap", f"a shell in a cell: {t['shell']}")
shell("id -u; cat /proc/cells | wc -c; echo here >file; echo no >/data/node/x; echo no >/data/shared/x; echo done-$((40+2))", r"done-42"); expect(True, "it takes what is typed")
expect(base64.b64decode(call("fs.read", path="/data/shared/a file", max_bytes=9)["data"]) != b"" and call("fs.read", may_fail=True, path="/data/shared/x") is None, "it writes nothing outside its folder")
shell("ls /data/node; echo done-$((40+3))", r"(?s)(No such file|cannot access|denied|done-43)"); call("terminal.close", id=term)
s, b = ask("POST", "/api/vault/targets", {"name": "box", "kind": "node", "node": ident, "folder": "/data/backups/fridolin", "include_data_dir": True}); expect(s == 200, f"the node keeps backups: {b[:200] if s != 200 else 'yes'}")
s, b = ask("POST", "/api/brains", {"path": "/data/fridolin/brains-folders/main", "create_dir": True, "manifest": {"id": "main", "name": "Main", "role": "core", "backup": {"enabled": True, "targets": {"node:box": True}}, "routing": {"handles_dms": True}}}); expect(s == 200, "the core gets its brain" + (f": {s} {b}" if s != 200 else ""))
CHAT = "15550100001@s.whatsapp.net"
def brain(tool, **params):
    "what the core's brain, in a cell there, hears from one of fridolin's tools"
    outbox = lambda: {(m["ts"], m["text"]) for m in json.loads(ask("GET", "/api/dev/outbox")[1]) if m["jid"] == CHAT}; old = outbox()
    s, b = ask("POST", "/api/dev/inbound", {"jid": CHAT, "text": f"please call: {tool} {json.dumps(params)} :done", "brain": "main"}); s == 202 or end(f"message to the brain: {s} {b}")
    return until(f"the brain does not answer: {outbox() - old}", lambda: next((m for _, m in sorted(outbox() - old) if "it said" in m), None), 110)[0]
def agent(wish):
    "Claude Code on the node, asked for by the brain; its questions and its end go to the chat"
    known = {x["id"] for x in call("agent.list")["sessions"] or []}; began = time.time(); told = brain("node_agent_run", node="box-of-ours", folder="/data/work", provider="claude", prompt=f"please run: {wish} :end")
    def over():
        new = [x for x in call("agent.list")["sessions"] or [] if x["id"] not in known]
        return new and new[0]["state"] != "running" and new[0]
    return until(f"no session on the node: {told}", over, 120)[0], time.time() - began
x, took = agent("id -u && cat file && echo made by claude >from-claude"); expect(x["state"] == "done" and "here" in x.get("summary", "") and "from-claude" in str(x.get("changed")) and x["sandbox"] == "bwrap", f"Claude Code works in the folder: {x['state']}, {x.get('summary', '')[:80]!r}, changed {x.get('changed')}, {took:.1f} s {x.get('error', '')[:600]}")

# Backups: the core writes its own data to the node, checks it, reads it back.
def target(): return next(t for t in json.loads(ask("GET", "/api/vault/status")[1])["targets"] if t["name"] == "box")
def job(what, key):
    old = target().get(key); s, b = ask("POST", f"/api/vault/targets/box/{what}", {}); s == 202 or end(f"{what}: {s} {b}")
    return until(f"{what} does not end: {target()}", lambda: (v := target()).get(key) != old and not v.get("job") and v[key], 180)
def backup():
    r, took = job("snapshot", "last"); expect(not r.get("error") and r["files"], f"a backup on the node: {r}, {took:.1f} s")
    r, took = job("check", "last_check"); expect(r["ok"], f"checked: {r}, {took:.1f} s"); r, took = job("restore-drill", "last_drill"); expect(r["ok"], f"read back: {r}, {took:.1f} s")
backup()

# Pulled plugs: both come back by themselves.
def pull(which):
    global c, n
    machines[which].plug(); t = time.time()
    if which == "node": until("the core does not notice that the node is gone", lambda: not the_node().get("online"), 120); gone = time.time() - t; n = Machine("node", NODE)
    else: gone = 0; c = core()
    _, took = until(f"the node is not back after pulling the plug of the {which}", online, 180); return gone, took
gone, took = pull("node"); expect(True, f"the node's plug is pulled: noticed after {gone:.0f} s, back {took:.1f} s after switching on"); expect(base64.b64decode(call("fs.read", path="/data/shared/a file")["data"]) == base64.b64decode(data), "its files are still there")
gone, took = pull("core"); expect(True, f"the core's plug is pulled: the node is back {took:.1f} s after the core answers")
def sleep(seconds):
    n.stand_still(seconds); _, took = until("the node is not back after standing still", online, 180); n.wait_for("stood still for about .* the clock is right again"); return took
expect(True, f"the node stands still for 100 s: back {sleep(100):.1f} s later, and its clock is right")
m = n.wait_for(r"state agent \d+ KB.*"); print("      " + m.group(0), flush=True)

# Longer, if wanted: work all the time, now and then a pulled plug.
began = time.time(); rounds = pulled = 0; states = []; slowest = 0; next_pull = began + random.uniform(300, 900)
while time.time() < began + 60 * minutes:
    t = time.time(); r = call("exec", argv=["uptime"]); slowest = max(slowest, time.time() - t); d = base64.b64encode(os.urandom(random.randrange(1, 700 << 10))).decode()
    call("fs.write", path=f"/data/shared/{rounds % 20}", data=d); expect_same = call("fs.read", path=f"/data/shared/{rounds % 20}")["data"] == d or end("another file than was written")
    x, took = agent("cat file && echo again >again"); x["state"] == "done" or end(f"Claude Code on the node: {x}")
    rounds += 1
    if rounds % 20 == 0: backup()
    if time.time() > next_pull: what = random.choice(("node", "core", "sleep")); sleep(random.uniform(10, 200)) if what == "sleep" else pull(what); pulled += 1; next_pull = time.time() + random.uniform(300, 900); print(f"      {(time.time() - began) / 60:.0f} minutes, {rounds} rounds, {pulled} times plug pulled or asleep", flush=True)
    time.sleep(random.uniform(0, 20) * PACE)
if minutes: print(f"      {rounds} rounds in {minutes:.0f} minutes, {pulled} times plug pulled or asleep, slowest command {slowest:.2f} s"); print("\n".join("      " + l for l in [l for l in n.said if l.startswith("state")][::60][-20:]))
s, b = ask("POST", f"/api/nodes/{ident}/revoke"); expect(s == 200, "the core sends it away"); time.sleep(1); expect(call("exec", may_fail=True, argv=["uptime"]) is None, "it serves no more")
bad = [l for m in machines.values() for l in m.said if "panic" in l.lower()]; expect(not bad, f"no panic {bad[:3]}")
print("NODE PASS"); end()
