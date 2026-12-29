#!/usr/bin/python3
# Milestone 3 in one go, inside the whole system: FrIDE has a real task done by Claude
# Code in two buckets at the same time, neither finds the other, and a bucket that
# crashes leaves the other one, FrIDE and above all fridolin as they were.
# usage: two-buckets.py AI, the host:port of the fake server (tests/claude-run/mock.py)
import base64, http.client, json, os, re, socket, struct, subprocess, sys, threading, time
AI, FRIDE, CORE = sys.argv[1], 17777, 18765; IDS = ("private", "work"); T0 = time.monotonic()
def need(ok, what="", *more):
    if not ok: raise AssertionError(" ".join(map(str, (what,) + more)))
def say(*a): print(f"{time.monotonic() - T0:6.1f} s ", *a, flush=True)
def ask(method, path, body=None, port=FRIDE, most=120):
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=most); c.request(method, path, None if body is None else json.dumps(body), {"Content-Type": "application/json"})
    r = c.getresponse(); b = r.read(); c.close(); return r.status, b
def call(method, path, body=None):
    s, b = ask(method, path, body); need(s < 300, method, path, s, b[:600]); return json.loads(b) if b[:1] in b"{[" and b else None
def both(f):
    "f for both buckets at once"
    got, bad = {}, []
    def one(i):
        try: got[i] = f(i)
        except BaseException as e: bad.append(f"{i}: {type(e).__name__} {e}")
    t = [threading.Thread(target=one, args=(i,)) for i in IDS]; [x.start() for x in t]; [x.join() for x in t]; need(not bad, *bad); return got
def machine(i): return json.load(open(f"/data/fride/state/buckets/{i}/state.json"))["sandbox"]
AS = ["setpriv", "--reuid=10002", "--regid=10002", "--clear-groups"]
def sh(i, script, *a, ok=True, most=120):
    p = subprocess.run(AS + ["sbx", "exec", machine(i), "sh", "-c", script, "x", *a], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=most)
    if ok: need(p.returncode == 0, i, script[:80], p.returncode, p.stderr[-500:])
    return p.stdout
class Terminal:
    "one of FrIDE's tabs, as the browser has it: a websocket"
    def __init__(self, i, task, kind):
        ident = call("POST", f"/api/node/@{i}/tasks/{task}/terminals", {"kind": kind})["id"]; self.seen = ""; self.s = socket.create_connection(("127.0.0.1", FRIDE))
        self.s.sendall(f"GET /ws/term?node=@{i}&id={ident} HTTP/1.1\r\nHost: 127.0.0.1:{FRIDE}\r\nOrigin: http://127.0.0.1:{FRIDE}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {base64.b64encode(os.urandom(16)).decode()}\r\n\r\n".encode())
        self.f = self.s.makefile("rb"); need(b" 101 " in self.f.readline(), "no terminal")
        while self.f.readline().strip(): pass
        threading.Thread(target=self.listen, daemon=True).start(); self.put({"type": "resize", "cols": 160, "rows": 50})
    def listen(self):
        try:
            while h := self.f.read(2):
                n = h[1] & 127; n = struct.unpack(">H", self.f.read(2))[0] if n == 126 else struct.unpack(">Q", self.f.read(8))[0] if n == 127 else n; b = self.f.read(n)
                if h[0] & 15 in (0, 1, 2): self.seen += b.decode(errors="replace")
                elif h[0] & 15 == 9: self.frame(10, b)
        except (OSError, ValueError, struct.error): pass
    def frame(self, kind, b): self.s.sendall(bytes([128 | kind]) + (bytes([128 | len(b)]) if len(b) < 126 else bytes([254]) + struct.pack(">H", len(b))) + bytes(4) + b)
    def put(self, m): self.frame(1, json.dumps(m).encode())
    def type(self, t): self.put({"type": "data", "data": t})
    def text(self): return re.sub(r"\x1b\[[0-9;?<>=]*[ -/]*[@-~]|\x1b[\]P_][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b.", " ", self.seen)
    def wait(self, pattern, most=120):
        end = time.monotonic() + most
        while time.monotonic() < end:
            if m := re.search(pattern, self.text(), re.S): return m
            time.sleep(.1)
        raise AssertionError(f"the terminal never showed {pattern!r}: {self.text()[-1500:]}")

# fridolin is asked all the time, from now to the end.
class Watch(threading.Thread):
    def __init__(self): super().__init__(daemon=True); self.asked = self.slow = 0; self.bad = []; self.on = True; self.start()
    def run(self):
        while self.on:
            t = time.monotonic()
            try: s, b = ask("GET", "/health", port=CORE, most=10); s == 200 or self.bad.append((s, b[:100]))
            except (OSError, http.client.HTTPException) as e: self.bad.append(repr(e))
            self.asked += 1; self.slow = max(self.slow, time.monotonic() - t); time.sleep(.05)
def core(): return subprocess.run(["pgrep", "-u", "fridolin", "-o", "-x", "fridolin"], capture_output=True, text=True).stdout.strip()
def monitors(): return subprocess.run(["pgrep", "-f", "^/machine -with"], capture_output=True, text=True).stdout.split()

def begin():
    for port, path in ((CORE, "/health"), (FRIDE, "/api/places")):
        for _ in range(600):
            try:
                if ask("GET", path, port=port)[0] == 200: break
            except OSError: time.sleep(.1)
        else: need(False, "nobody at", port)
    place = [p for p in call("GET", "/api/places")["places"] if p["id"] == "sbx"][0]; need(place["ready"] and place["isolated"], place)
def make(i):
    call("POST", "/api/buckets", {"id": i, "runs_in": "sbx", "memory_mb": 2048, "network": [AI], "commit": {"name": "Jane", "email": f"jane@{i}.example.com"}})
    call("PUT", f"/api/buckets/{i}/secrets", {"kind": "env", "name": "HUSH", "value": "whisper-of-" + i})
    call("PUT", f"/api/buckets/{i}/secrets", {"kind": "claude", "value": "sk-ant-oat01-made-up-for-" + i})
    call("POST", f"/api/buckets/{i}/start")
    sh(i, "git init -q -b main ~/repos/backend && cd ~/repos/backend && git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m base")
    call("POST", f"/api/buckets/{i}/stop"); call("POST", f"/api/buckets/{i}/start") # asleep and awake again: it finds the repository
    # Where the fake server is: that is the test's, FrIDE would never say it.
    sh(i, "mkdir -p ~/.claude; echo \"$1\" > ~/.claude/settings.json", json.dumps({"env": {"ANTHROPIC_BASE_URL": "http://" + AI, "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_AUTOUPDATER": "1"}}))
    # What somebody answers once per bucket: yes, this folder; yes, without asking for each command.
    sh(i, """[ -e ~/.claude.json ] || echo '{}' > ~/.claude.json; jq '. + {theme: "dark", hasCompletedOnboarding: true, bypassPermissionsModeAccepted: true, projects: {"/home/agent": {hasTrustDialogAccepted: true}}}' ~/.claude.json > ~/.c && mv ~/.c ~/.claude.json""")
def work(i):
    "Claude Code, in a tab of FrIDE, does something with git, Python and Node."
    task = call("POST", f"/api/node/@{i}/tasks", {"name": "Say who", "repos": [{"name": "backend"}], "dangerous": True})["slug"]
    t = Terminal(i, task, "agent"); t.wait(r"bypass permissions"); time.sleep(1); began = time.time()
    t.type(f"please run: cd ~/workspaces/{task}/backend && date +%s.%N > from && sleep 3 && python3 -c 'print(6*7)' > sum && node -e 'console.log(process.env.HUSH)' > who && date +%s.%N > to && git add . && git commit -qm 'by {i}' && git log -1 --format='it is done by %ae' :end thank you"); t.wait(r"thank\s+you"); time.sleep(1); t.type("\r")
    t.wait(rf"it\s+is\s+done\s+by\s+jane@{i}\.example\.com"); a, b, s, who = sh(i, f"cd ~/workspaces/{task}/backend; cat from to sum who").split(); need((s, who) == ("42", "whisper-of-" + i), s, who)
    return float(a), float(b), task
def walls():
    for i, other in (IDS, IDS[::-1]):
        got = sh(i, """sudo grep -rlsF "$1" /home /root /etc /run /tmp /var; sudo sh -c 'cat /proc/[0-9]*/environ /proc/[0-9]*/cmdline' | tr '\\0' '\\n' | grep -F "$1" | grep -v '^_=' | grep -vxF "$1"; ls -d /data/* 2>/dev/null; ls /sys/class/net; true""", "whisper-of-" + other).split()
        need([x for x in got if x not in ("lo",)] == [], i, "finds", got)
        port = [p["host_port"] for p in json.loads(subprocess.run(AS + ["sbx", "ports", machine(other), "--json"], capture_output=True).stdout)][0]
        for p in (CORE, FRIDE, port):
            for h in ("host.docker.internal", "127.0.0.1", "10.0.2.15", "localhost"):
                c = sh(i, 'w() { curl -s -m 5 -o /dev/null -w "%{http_code} " "$@" "http://$u/"; }; u=$1:$2; w --noproxy x; w -p --noproxy x; w --noproxy "*"; true', h, str(p)).split(); need(len(c) == 3 and set(c) <= {"000", "403"}, i, "reaches", h, p, c)
def crash(task):
    "the bucket \"work\" crashes in several ways, while \"private\" counts"
    sh("private", "(while :; do date +%s.%N >> ~/ticks; sleep .1; done) > /dev/null 2>&1 &"); before = sh("work", f"cd ~/workspaces/{task}/backend && git rev-parse HEAD; sync")
    def panic(): subprocess.run(AS + ["sbx", "exec", machine("work"), "sudo", "sh", "-c", "echo c > /proc/sysrq-trigger"], capture_output=True, timeout=60)
    def plug():
        for p in monitors():
            if machine("work") in open(f"/proc/{p}/cmdline").read(): os.kill(int(p), 9); return
        need(False, "no such machine to kill")
    def greedy(): # all memory and all processes there are, for a while, and then the plug
        sh("work", "(sudo python3 -c 'l = []\nwhile True: l.append(bytearray(b\"x\" * (16 << 20)))' > /dev/null 2>&1 &); (python3 -c 'import os\nwhile True:\n  try: os.fork()\n  except OSError: pass' > /dev/null 2>&1 &)", ok=False); time.sleep(6); plug()
    for how in (panic, plug, greedy):
        n = len(monitors()); how(); end = time.monotonic() + 30
        while len(monitors()) != n - 1: need(time.monotonic() < end, "it is still there after", how.__name__); time.sleep(.1)
        while call("GET", "/api/buckets/work")["state"] == "awake": need(time.monotonic() < end, "FrIDE does not notice"); time.sleep(.2)
        t = time.monotonic(); call("POST", "/api/buckets/work/start"); need(sh("work", f"cd ~/workspaces/{task}/backend && git rev-parse HEAD") == before, "its work is gone after", how.__name__); say(f"crashed ({how.__name__}), noticed, and {time.monotonic() - t:.1f} s later at work again")
    l = [float(x) for x in sh("private", "cat ~/ticks").split()]; gap = max(b - a for a, b in zip(l, l[1:])); need(time.time() - l[-1] < 5 and gap < 5, "private stood still", gap); say(f"private went on: {len(l)} ticks, the longest pause {gap:.1f} s")

try:
    begin(); w = Watch(); first = core(); need(first, "no fridolin"); say("fridolin and FrIDE are there")
    both(make); say("two buckets are on, each with a repository and logins"); need(len(monitors()) == 2, monitors())
    d = both(work); over = min(x[1] for x in d.values()) - max(x[0] for x in d.values()); need(over > 0, "not at the same time", d); say(f"Claude Code did a task in both, {over:.1f} s of it at the same time")
    walls(); say("neither finds the other, fridolin or FrIDE")
    crash(d["work"][2]); w.on = False; w.join(); need(not w.bad, "fridolin:", w.bad[:5]); need(core() == first, "fridolin started anew"); need(json.loads(ask("GET", "/ready", port=CORE)[1])["ready"])
    say(f"fridolin is the same process all along and answered {w.asked} times, the slowest in {w.slow:.2f} s")
    for i in IDS: call("POST", f"/api/buckets/{i}/stop")
    for _ in range(600):
        if not monitors(): break
        time.sleep(.1)
    need(not monitors(), "a machine is left"); print(f"TWO BUCKETS PASS {time.monotonic() - T0:.0f} s")
except BaseException as e:
    print("TWO BUCKETS FAIL", type(e).__name__, str(e)[:4000]); [print(subprocess.run(["sys", "log", s], capture_output=True, text=True).stdout[-3000:]) for s in ("buckets", "fride")]
    for i in IDS:
        try: print(open(f"/data/fride/state/buckets/{i}/engine.log").read()[-1500:])
        except OSError: pass
    os._exit(1)
