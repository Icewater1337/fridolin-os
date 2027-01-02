#!/usr/bin/env python3
# This system as a node: two machines, one with fridolin's core and one that
# joins it with "fridolin-join", as its user would. They see each other only over
# a Tailscale network of our own on the computer (tests/tailnet). Runs on the
# computer: tests/node.py ARCH [coding | MINUTES] (make fridolin-node). "coding" is the
# part with FrIDE and its buckets, which can run beside the rest. With MINUTES it
# goes on that long, pulls a plug or stands still now and then, and shows memory.
# The core is unpaired and empty, the AI is the fake one.
import base64, http.client, http.server, json, os, random, re, shutil, subprocess, sys, threading, time
if "coding" in sys.argv[2:]: os.environ.setdefault("FOLDER", f"out/node-coding-{sys.argv[1]}")
from fleet import *
from tab import Tab
CODING = "coding" in sys.argv[2:]; minutes = float(sys.argv[2]) if len(sys.argv) > 2 and not CODING else 0; token = ""; PORT = 0
PACE = float(os.environ.get("PACE", 1)) # 0: one round right after the other

def core(new=False):
    global PORT
    PORT = free_port()
    set_up = "import json\nn='/data/fridolin/config.json'\nc=json.load(open(n))\nc['nodes']={**c.get('nodes',{}),'enabled':True}\nc['allowed_numbers']=['15550100001@s.whatsapp.net']; c['debounce']={'quiet_ms':0}; c['policy']={**c.get('policy',{}),'max_runs_per_hour':9999}; c['core']={**c.get('core',{}),'tailnet':{'enabled':True}}\njson.dump(c,open(n,'w'),indent=1)"
    job = f"""{ALONE}
sys stop fridolin
install -d -o fridolin -g fridolin -m 700 /data/fridolin; /usr/lib/fridolin-os/fridolin/start paths >/dev/null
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

LOGIN = json.dumps({"env": {"ANTHROPIC_API_KEY": "dummy-not-a-key", **dict(x.split("=", 1) for x in SETTINGS[1:])}}) # the node's own, as somebody would set it up there
NODE = ALONE + "; tail -n 0 -F /data/system/log/node.log 2>/dev/null & while sleep 5; do set -- $(ps -eo rss,args | awk '/[f]ridolin node run/{if ($1 > a) a = $1} {s += $1} END{print a, s}'); echo \"state agent $1 KB, all programs $2 KB, files in memory $(du -skxc /tmp /run /var /root /home /etc 2>/dev/null | tail -1 | cut -f1) KB, $(awk '/^(MemFree|Cached|Slab)/{printf \"%s %d MB, \", $1, $2 / 1024}' /proc/meminfo) cells $(tail -n +2 /proc/cells | wc -l)\"; done"
c = core(new=True); print(f"ok    the core runs after {time.time() - c.began:.1f} s", flush=True)
c.wait_for(r"(?i)tailnet.*(test\.ts\.net|100\.64\.)")
s, b = ask("POST", "/api/nodes/join-code"); j = json.loads(b); expect(s == 200 and j["code"].startswith("fj-"), f"a code to join: the core is {j.get('core')}")
# What arrives at the node's port 17778 goes to its FrIDE, which only listens inside.
FRIDE = free_port()
WALLED = CODING and arch == "amd64" # its buckets are machines in the machine, each with 2 GB
def node(job, new=False): return Machine("node", job, f"user,hostfwd=tcp:127.0.0.1:{FRIDE}-:17778", new, ("-append", "window=17778:17777", *["-machines"] * WALLED), "6G" if WALLED else "3G")
n = node(f"{ALONE}; export {' '.join(SETTINGS)}; install -d -o fridolin -g fridolin /data/home /data/home/.claude; echo '{LOGIN}' >/data/home/.claude/settings.json; fridolin-join {j['code']} {j['core']} box-of-ours || echo JOIN FAIL; sys; {NODE}", new=True)
until("the node does not come", the_node, 120); ident = the_node()["id"]; expect(True, f"the node asks to join after {time.time() - n.began:.1f} s")
n.wait_for("This machine is a node now")
until(lambda: f"it does not offer FrIDE: {the_node()['declared']}", lambda: the_node()["declared"].get("fride"), 60)
s, b = ask("POST", f"/api/nodes/{ident}/approve"); expect(s == 200, "the device is approved"); s, b = ask("POST", f"/api/nodes/{ident}/approve-commands"); expect(s == 200, "what it offers is approved")
online = lambda: the_node().get("online") and call("host.info", may_fail=True)
i, _ = until("the node is not online", online); expect(True, f"online: {json.dumps(i)[:200]}")
# What a node offers.
def offers():
    global term, data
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
if not CODING: offers()
if not CODING: s, b = ask("POST", "/api/vault/targets", {"name": "box", "kind": "node", "node": ident, "folder": "/data/backups/fridolin", "include_data_dir": True}); expect(s == 200, f"the node keeps backups: {b[:200] if s != 200 else 'yes'}")
s, b = ask("POST", "/api/brains", {"path": "/data/fridolin/brains-folders/main", "create_dir": True, "manifest": {"id": "main", "name": "Main", "role": "core", "backup": {"enabled": not CODING, "targets": {} if CODING else {"node:box": True}}, "routing": {"handles_dms": True}}}); expect(s == 200, "the core gets its brain" + (f": {s} {b}" if s != 200 else ""))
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
if not CODING: x, took = agent("id -u && cat file && echo made by claude >from-claude"); expect(x["state"] == "done" and "here" in x.get("summary", "") and "from-claude" in str(x.get("changed")) and x["sandbox"] == "bwrap", f"Claude Code works in the folder: {x['state']}, {x.get('summary', '')[:80]!r}, changed {x.get('changed')}, {took:.1f} s {x.get('error', '')[:600]}")

# FrIDE on the node: whoever owns it makes two buckets and opens one to the core, which
# hands it work, is asked, answers, and hears the end. In the bucket it is Claude Code again.
def fride(method, path, body=None, may_fail=False):
    c = http.client.HTTPConnection("127.0.0.1", FRIDE, timeout=300 * slow); c.request(method, path, None if body is None else json.dumps(body), {"Host": "127.0.0.1:17777", "Content-Type": "application/json"}); r = c.getresponse(); b = r.read().decode()
    if r.status >= 300 and not may_fail: end(f"FrIDE: {method} {path}: {r.status} {b[:600]}")
    return json.loads(b) if b[:1] in "{[" and b else b
def bucket(b): x = fride("GET", f"/api/buckets/{b}"); r = (x.get("info") or {}).get("repos") or []; return x["state"] if x["state"] != "awake" or r and all(y["state"] == "ready" for y in r) else f"awake without its repositories: {r}"
def turn(b, how, wanted): fride("POST", f"/api/buckets/{b}/{how}"); until(lambda: f"the bucket {b} is {bucket(b)}, not {wanted}", lambda: bucket(b) == wanted, 120)
def decide(say="", asks=False, *actions): return f"please decide: {json.dumps({'say': say, 'needsUser': asks, 'actions': actions})} :so"
def news(): s, b = ask("GET", "/api/fride"); return {t["thread"]: t for t in json.loads(b)["threads"]}
def heard(thread, kind): return until(lambda: f"no {kind} of FrIDE #{thread}: {news()}, {fride('GET', '/api/node/@work/orchestrator', may_fail=True)}", lambda: next((x["text"] for x in news()[thread]["news"] if x["kind"] == kind), None), 120)[0]
def open_ones(): return [b["id"] for b in (the_node()["effective"].get("fride") or {}).get("buckets") or []]
shop = f"{folder}/shop"; sh = lambda *a: subprocess.run(a, check=True, stdout=subprocess.DEVNULL)
shutil.rmtree(shop, ignore_errors=True); os.makedirs(shop + "/src"); open(shop + "/src/door.txt", "w").write("shut\n")
sh("git", "-C", shop + "/src", "init", "-q", "-b", "main"); sh("git", "-C", shop + "/src", "add", "."); sh("git", "-C", shop + "/src", "commit", "-qm", "A door"); sh("git", "clone", "-q", "--bare", shop + "/src", shop + "/house.git"); sh("git", "-C", shop + "/house.git", "update-server-info")
class Shop(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a): super().__init__(*a, directory=shop)
    def log_message(self, *_): pass
goods = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Shop); threading.Thread(target=goods.serve_forever, daemon=True).start(); goods = f"10.0.2.2:{goods.server_port}"
def coding():
    wall = next(p for p in fride("GET", "/api/places")["places"] if p["id"] == "sbx")["ready"]
    for b in ("home", "work"):
        fride("POST", "/api/buckets", {"id": b, "runs_in": "sbx" if wall else "here", "repos": [f"http://{goods}/house.git"], "commit": {"name": "Jane", "email": f"jane@{b}.example.com"}, **({"network": [f"10.0.2.2:{ai}", goods], "memory_mb": 2048} if wall else {})})
        fride("PUT", f"/api/buckets/{b}/secrets", {"kind": "claude", "value": "sk-ant-oat01-made-up"})
    # What somebody answers once per bucket, when Claude Code first starts there, and where the fake AI is.
    turn("work", "start", "awake"); task = fride("POST", "/api/node/@work/tasks", {"name": "First steps", "repos": [{"name": "house"}]})["slug"]; tab = Tab(FRIDE, "@work", fride("POST", f"/api/node/@work/tasks/{task}/terminals", {"kind": "shell"})["id"])
    settings = json.dumps({"env": dict(x.split("=", 1) for x in SETTINGS[1:])}); known = '{theme: "dark", hasCompletedOnboarding: true, bypassPermissionsModeAccepted: true, projects: {($d): {hasTrustDialogAccepted: true}}}'
    tab.type(f"""d=${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}; f=${{CLAUDE_CONFIG_DIR:-$HOME}}/.claude.json; mkdir -p $d; echo '{settings}' >$d/settings.json; [ -e $f ] || echo '{{}}' >$f; jq --arg d "$(dirname "$PWD")" '. + {known}' $f >/tmp/c && cat /tmp/c >$f && echo set-$((40+2))\n"""); tab.wait("set-42"); turn("work", "stop", "asleep")
    told = brain("fride_task", message="x", bucket="work"); expect("there is no FrIDE bucket" in told and not open_ones(), "no bucket is open to the core unless somebody opens it")
    fride("PATCH", "/api/buckets/work", {"companion": True}); until(lambda: f"the node does not say that a bucket is open: {the_node()['effective'].get('fride')}, {the_node()['declared'].get('fride')}, {fride('GET', '/api/buckets/work')}", lambda: open_ones() == ["work"], 60); expect(True, f"one is open now, {'a machine of its own' if wall else 'without a wall, as this computer has none'}")
    t = time.time(); told = brain("fride_task", message=decide("Which door?", True), bucket="work", repos=["house"]); expect("Handed to FrIDE on box-of-ours, bucket work as FrIDE #" in told, f"the core hands it work, which wakes it: {time.time() - t:.1f} s" + ("" if "Handed" in told else told)); thread = max(news())
    expect("Which door?" in heard(thread, "question"), "its question arrives")
    brain("fride_reply", thread=thread, text=decide("The front one.", False, {"kind": "create_task", "name": "Open the door", "repos": [{"name": "house"}], "branch": "feat/door", "dangerous": True, "instruction": "please run: cd house && echo open >door.txt && git commit -qam 'The door is open' && git log -1 --format='by %ae' :end That is all."}))
    began = time.time(); expect("open-the-door" in heard(thread, "started"), "the answer arrives, and a task begins")
    def done(): return "door.txt" in json.dumps(fride("GET", "/api/node/@work/tasks/open-the-door/changes", may_fail=True))
    def screen(): t = fride("GET", "/api/node/@work/tasks/open-the-door"); l = [Tab(FRIDE, "@work", x["id"]) for x in t["terminals"]]; time.sleep(2); return f"{t}\n" + "\n".join(x.text()[-3000:] for x in l)
    until(lambda: f"Claude Code did not do it: {screen()}", done, 60); took = time.time() - began; until(lambda: f"not in the name of the bucket's own person: {screen()}", lambda: re.search(r"it said: +by +jane@work\.example\.com", screen()), 30); expect(True, f"Claude Code did it there, in the name of the bucket's own person, {took:.1f} s")
    turn("work", "stop", "asleep"); told = brain("fride_status", thread=thread); expect("the bucket sleeps" in told and bucket("work") == "asleep", "asked about it while the bucket sleeps, it lets it sleep")
    for what, params in (("fride.status", {"instance": "@home", "thread_id": 1}), ("fride.task", {"instance": "@home", "message": "x"}), ("fride.task.info", {"instance": "@work", "task_id": task}), ("fride.export", {"instance": "@work", "task_id": "open-the-door"}), ("fride.repo_new", {"instance": "@work", "name": "x"})): expect(call(what, may_fail=True, **params) is None, f"refused: {what} {json.dumps(params)}")
    told = brain("fride_close", thread=thread); expect("Closed task open-the-door on box-of-ours, bucket work" in told and "keeps a copy for 30 days" in told, "it closes the work" + ("" if "Closed" in told else ": " + told)); heard(thread, "done"); expect(news()[thread]["state"] == "closed", "and hears the end")
if CODING: coding(); bad = [l for m in machines.values() for l in m.said if "panic" in l.lower()]; expect(not bad, f"no panic {bad[:3]}"); print("NODE PASS"); end()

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
    if which == "node": until("the core does not notice that the node is gone", lambda: not the_node().get("online"), 120); gone = time.time() - t; n = node(NODE)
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
