#!/usr/bin/env python3
# The core moves: from an ordinary computer, where it runs in Docker, to a machine with this
# system, from there to a second one, and back again, as its owner would ask for it in the
# chat. Between them lie a Tailscale network of our own and a store for the core's exports,
# both on this computer. usage: tests/move.py ARCH [own] (make fridolin-move). Needs Docker,
# for the ordinary computer alone, which is one container with a Docker of its own inside.
# With "own" there is none: the core begins on a machine with this system, and at the end a
# move is broken off, which takes the 15 minutes that fridolin waits for the new place. Both
# can run at the same time.
# The core is an empty one without WhatsApp, the AI is the fake one.
import base64, http.client, json, os, re, subprocess, sys, time
if "own" in sys.argv[2:]: os.environ.setdefault("FOLDER", f"out/move-own-{sys.argv[1]}")
import fleet
from fleet import *
IMAGE = os.environ.get("CORE_IMAGE", "ghcr.io/icewater1337/fridolin-core:main"); RUN = str(int(time.time())); CHAT = "15550100001@s.whatsapp.net"
STORE = free_port(); os.makedirs(f"{folder}/store-{RUN}")
OWN = "own" in sys.argv[2:]
if not OWN: subprocess.run(["docker", "build", "-q", "-t", "fos-old-home", "tests/old-home"], check=True, stdout=subprocess.DEVNULL)
helpers.append(subprocess.Popen(["rclone", "--config", "", "-q", "serve", "webdav", f"{folder}/store-{RUN}", "--addr", f"127.0.0.1:{STORE}"]))
SETTINGS = fleet.SETTINGS + f"FRIDOLIN_CORE_STORE=test:vault RCLONE_CONFIG_TEST_TYPE=webdav RCLONE_CONFIG_TEST_VENDOR=other RCLONE_CONFIG_TEST_URL=http://10.0.2.2:{STORE}".split()
NOBODY = fleet.NOBODY + " web.whatsapp.com g.whatsapp.net"; PORT = {}; BARE = {}

class OldHome(Said):
    "the ordinary computer"
    box = f"fos-old-home-{RUN}"
    def __init__(self):
        PORT["old-home"] = free_port()
        self.begin("old-home", ["docker", "run", "--rm", "--name", self.box, "--privileged", "--memory", "4g", "--cpus", "4", "-v", "fos-old-home:/var/lib/docker", "-v", f"{os.getcwd()}/out/fridolin-{arch}:/fridolin:ro",
            "-e", f"CONTROL=http://10.0.2.2:{net}", "-e", f"NOBODY={NOBODY}", "-e", "SETTINGS=" + " ".join(SETTINGS), "-p", f"127.0.0.1:{PORT['old-home']}:8766", "fos-old-home"], True)
    def do(self, command, may_fail=False):
        r = subprocess.run(["docker", "exec", self.box, "bash", "-c", command], capture_output=True, text=True)
        if r.returncode and not may_fail: self.said += (r.stdout + r.stderr).splitlines(); end(f"{command[:80]}: {r.returncode}")
        return r.stdout
    def plug(self): subprocess.run(["docker", "kill", self.box], capture_output=True); super().plug()

# What the core would do with WhatsApp, it does here with the page: on a real machine nobody
# says --no-whatsapp, so the node of this test starts the core through a file that does.
def home(name, join="", first=""):
    "a machine with this system; with a code it joins the core first, or something else is first"
    PORT[name], BARE[name] = free_port(), free_port()
    job = f"""echo 127.0.0.1 {NOBODY} >>/etc/hosts
printf '#!/bin/sh\\nexec /opt/fridolin/fridolin "$@" --no-whatsapp\\n' >/opt/fridolin/entrypoint.sh; chmod 755 /opt/fridolin/entrypoint.sh
"""
    if join: job += f"""export {' '.join(SETTINGS)}; fridolin-join {join} {name} || echo JOIN FAIL
printf 'set %s\\n' {' '.join(SETTINGS[1:])} >>/data/system/services/node; sys load; sys stop node; sys start node
"""
    job += first + "sys; echo it is up; tail -n +1 -F /data/system/log/node.log & while sleep 5; do cat /data/node/core-role.json 2>/dev/null; echo; done"
    return Machine(name, job, f"user,hostfwd=tcp:127.0.0.1:{PORT[name]}-:18766,hostfwd=tcp:127.0.0.1:{BARE[name]}-:{INSIDE}", bool(join or first), ("-append", f"window=18766:{INSIDE}"))

INSIDE = 18765 if OWN else 8765 # where the core listens, which its data says; a core that began here has another port
at = "old-home"; token = ""
def ask(method, path, body=None, where=None, most=60):
    "the core's page, where the core is"
    c = http.client.HTTPConnection("127.0.0.1", PORT[where or at], timeout=most * slow)
    try: c.request(method, path, None if body is None else json.dumps(body), {"Host": f"127.0.0.1:{INSIDE}", "X-Bridge-Token": token, "X-Bridge-Dashboard": "1", "Content-Type": "application/json"}); r = c.getresponse(); return r.status, r.read().decode()
    except (OSError, http.client.HTTPException): return 0, ""
def must(method, path, body=None):
    s, b = ask(method, path, body); return json.loads(b or "null") if s in (200, 201, 202) else end(f"{method} {path}: {s} {b[:400]}")
def nodes(): s, b = ask("GET", "/api/nodes"); return {n["name"]: n for n in (json.loads(b).get("nodes") or [] if s == 200 else [])}
def outbox(): s, b = ask("GET", "/api/dev/outbox"); return [m for m in (json.loads(b) or [] if s == 200 else []) if m["jid"] == CHAT]
def say(text): must("POST", "/api/dev/inbound", {"jid": CHAT, "text": text})
def heard(pattern, old=(), most=60): return until(lambda: f"nobody said {pattern}: {[m['text'][:400] for m in outbox()][-6:]}", lambda: next((m for m in outbox() if m["ts"] not in old and re.search(pattern, m["text"], re.S)), None), most)[0]
def brain(command):
    "the brain's answer after it ran that"
    old = {m["ts"] for m in outbox()}; say(f"please run: {command} :end"); return heard("it said", old, 110)["text"]
def approve(name):
    until(f"{name} does not come", lambda: nodes().get(name), 120); i = nodes()[name]["id"]; must("POST", f"/api/nodes/{i}/approve"); must("POST", f"/api/nodes/{i}/approve-commands")
    until(f"{name} is not online: {nodes()}", lambda: nodes().get(name, {}).get("online"), 120); expect(True, f"{name} is a node of the core")
def code(): j = must("POST", "/api/nodes/join-code"); return f"{j['code']} {j['core']}"

def ask_to_move(to):
    "!movecore in the chat, up to the owner's vote"
    old = {m["ts"] for m in outbox()}; say(f"!movecore {to}"); poll = heard(f"(?i)move the core from {at} to {to}", old, 180)
    while not poll.get("poll"): poll = until(f"no vote: {[m['text'][:900] for m in outbox()][-3:]}", lambda: next((m for m in outbox() if m["ts"] not in old and m.get("poll") and to in m["text"]), None), 120)[0]
    must("POST", "/api/dev/vote", {"poll": poll["id"], "voter": CHAT, "options": [next(o for o in poll["poll"] if "Move now" in o)]}); return old
def move(to):
    global at
    came = at; t = time.time(); before = len(machines[came].said); ask_to_move(to)
    until(lambda: f"the core does not stop at {came}: {[m['text'][:600] for m in outbox()][-3:]}", lambda: not ask("GET", "/health")[0], 300); gone = time.time(); at = to
    until(f"the core does not answer at {to}", lambda: ask("GET", "/health")[0] == 200, 300); back = time.time()
    done = heard("Running on|failed|did not say", most=120)["text"]; expect("Running on" in done, f"{came} -> {to}: {time.time() - t:.0f} s, {back - gone:.0f} s of it without a core")
    q = next((m for m in outbox() if m.get("poll") and "Keep" in str(m["poll"])), None) or heard("host secrets on", most=60)
    must("POST", "/api/dev/vote", {"poll": q["id"], "voter": CHAT, "options": [next(o for o in q["poll"] if "Keep" in o)]})
    for other in PORT:
        if other != to: expect(ask("GET", "/health", where=other)[0] == 0, f"no core at {other}")
    if to in BARE:
        PORT["from outside"] = BARE[to]; expect(ask("GET", "/health", where="from outside")[0] == 0, "its page is closed to the local network"); del PORT["from outside"]
    until(f"{came} is not online", lambda: nodes().get(came, {}).get("online"), 120); machines[came].wait_for(r"\(source\): done", 120, before); said = brain("cat note; pwd; echo from $(hostname) >>note"); expect("remember this" in said, f"the brain remembers: {' '.join(said.split())[:160]}")

if OWN:
    set_up = "import json\nn='/data/fridolin/config.json'\nc=json.load(open(n))\nc['allowed_numbers']=['" + CHAT + "']; c['debounce']={'quiet_ms':0}; c['policy']={**c.get('policy',{}),'max_runs_per_hour':9999}; c['core']={**c.get('core',{}),'lease':{'enabled':True,'renew_seconds':30,'stale_seconds':120}}\njson.dump(c,open(n,'w'),indent=1)"
    at = "new-home"; one = home("new-home", first=f"""sys stop fridolin
install -d -o fridolin -g fridolin -m 700 /data/fridolin; fridolin paths >/dev/null; echo {base64.b64encode(set_up.encode()).decode()} | base64 -d >/tmp/set-up.py; python3 /tmp/set-up.py
mkdir -p /data/system/services; {{ grep -v '^#' /etc/system/services/fridolin; printf 'set %s\\n' {' '.join(SETTINGS)} CLAUDE_CODE_OAUTH_TOKEN=not-a-real-token-{RUN}; }} >/data/system/services/fridolin; sys load; sys start fridolin
until curl -fs -o /dev/null http://127.0.0.1:18765/health; do sleep .2; done; export TS_CONTROL_URL={SETTINGS[0].split('=', 1)[1]} CLAUDE_CODE_OAUTH_TOKEN=not-a-real-token-{RUN}
fridolin-join --own new-home; export {' '.join(SETTINGS)}; until curl -fs -o /dev/null http://127.0.0.1:18765/health; do sleep .2; done; fridolin-node core-host export; echo "token $(cat /data/fridolin/dashboard.token)"
""")
    token = one.wait_for(r"^token (\S+)", 180).group(1); until("its own core does not answer", lambda: ask("GET", "/health")[0] == 200); expect(True, f"a core that began on this system is now its node's, after {time.time() - one.began:.0f} s"); approve("new-home")
else:
    old = OldHome(); old.wait_for("the computer is up"); out = old.do(f"bash /core.sh {IMAGE} {RUN}"); token = re.search(r"runs, token (\S+)", out).group(1); expect(ask("GET", "/health")[0] == 200, f"a core in Docker on an ordinary computer, after {time.time() - old.began:.0f} s")
    old.wait_for(r"dashboard at http://fridolin-core\.test\.ts\.net"); k, where = code().split() # the name service of a real Tailscale would know the core's name
    old.do(f"echo $(tailscale ip -4 fridolin-core) {where.split(':')[0]} >>/etc/hosts; cd; /fridolin node join {k} --core {where} --name old-home --no-service >>/var/log/node 2>&1; (/fridolin node run >>/var/log/node 2>&1 &)"); approve("old-home")
must("POST", "/api/brains", {"path": "/data/fridolin/brains-folders/main" if OWN else "/data/brains-folders/main", "create_dir": True, "manifest": {"id": "main", "name": "Main", "role": "core", "routing": {"handles_dms": True}}})
brain("echo remember this >note")
def pulled():
    "the plug of the core's own machine: it starts again by itself"
    global one
    one.plug(); t = time.time(); one = home("new-home"); until("the core does not start again", lambda: ask("GET", "/health")[0] == 200, 120); expect("remember this" in brain("cat note"), f"the plug of the core's own machine is pulled: it answers again {time.time() - t:.0f} s after switching on")
    until(f"the nodes are not back: {nodes()}", lambda: nodes() and all(n.get("online") for n in nodes().values()), 120)
if not OWN:
    old.do("docker exec fridolin-core fridolin core export") # a first move needs one
    one = home("new-home", code()); one.wait_for("This machine is a node now", 120); approve("new-home"); move("new-home"); pulled(); move("old-home")
else:
    other = home("other-home", code()); other.wait_for("This machine is a node now", 120); approve("other-home"); move("other-home"); move("new-home"); pulled()
    # The new place's plug is pulled in the middle of a move: the core is where it was.
    before = len(one.said); ask_to_move("other-home"); one.wait_for("is ready. Stopping the core", 120, before); other.plug(); t = time.time() # in its log: the core is gone a moment later
    until("the core does not come back", lambda: ask("GET", "/health")[0] == 200 and heard(r"runs on \*new-home\* again|did not say", most=900), 1200); expect("runs on *new-home* again" in heard(r"runs on \*new-home\* again|did not say")["text"], f"a move to a place whose plug is pulled: the core is back at the old one after {time.time() - t:.0f} s")
    expect("remember this" in brain("cat note"), "and it remembers")
    other = home("other-home"); until("other-home is not back", lambda: nodes().get("other-home", {}).get("online"), 180); expect(ask("GET", "/health", where="other-home")[0] == 0, "the other one comes back as a node, without a core")
at_end = {n: x.get("online") for n, x in nodes().items()}; expect(all(at_end.values()) and len(at_end) == 2, f"both are nodes: {at_end}")
bad = [l for m in machines.values() for l in m.said if "panic" in l.lower()]; expect(not bad, f"no panic {bad[:3]}")
print("MOVE PASS"); end()
