#!/usr/bin/env python3
# fridolin as it is published: one machine with the core fetches the newest version from
# fridolin's registry, as its owner would at the console, and its node, another machine, is
# brought to the same by "Update" on the page Nodes. Then all of fridolin's tools have to
# start, a brain has to work, and the way back. Needs the internet: about 1 GB for each
# machine. Runs on the computer: tests/published.py ARCH [VERSION] (make fridolin-published).
# The core is unpaired and empty, the AI is the fake one.
import base64, json, re, sys, time
from fleet import *
NEWEST = sys.argv[2] if len(sys.argv) > 2 else ""; PORT = free_port(); token = ""; CHAT = "15550100001@s.whatsapp.net"
SIGNED = "export GH_PROMPT_DISABLED=1" # nobody is signed in at GitHub: none of this needs it
TOOLS = "claude --version; codex --version; agy --version; plaud --help; node --version; npm --version; gh --version; cloudflared --version; restic version; rclone version; litestream version; yt-dlp --version; python3 -c 'import sys; print(sys.prefix)'; fridolin version"
set_up = "import json\nn='/data/fridolin/config.json'\nc=json.load(open(n))\nc['nodes']={**c.get('nodes',{}),'enabled':True}\nc['allowed_numbers']=['15550100001@s.whatsapp.net']; c['debounce']={'quiet_ms':0}; c['core']={**c.get('core',{}),'tailnet':{'enabled':True}}\njson.dump(c,open(n,'w'),indent=1)"
LOG = "tail -n 0 -F /data/system/log/fridolin-update.log /data/system/log/node.log 2>/dev/null & sleep 9999"
def machine(name, job, card="user"):
    with open(f"{folder}/{name}.disk", "wb") as f: f.truncate(16 << 30)
    jobs[name] = f"{ALONE}\n{SIGNED}\n{job}"; return Machine(name, f"until curl -fs -o /tmp/job http://10.0.2.2:{shelf.server_address[1]}/{name}; do sleep .1; done; . /tmp/job", card)
def tools(home): return f"""{{ . /usr/lib/fridolin-os/fridolin/env; cd /; i=0
while read -r t; do out=$(setpriv --reuid=10001 --regid=10001 --clear-groups env HOME={home} AGY_CLI_DISABLE_AUTO_UPDATE=true bash -c "$t" 2>&1 </dev/null) && echo "tool good $(echo "$out" | head -1) <- $t" || echo "tool BAD $t: $(echo "$out" | tail -3 | tr '\\n' ' ')"; done <<'X'
{TOOLS.replace('; ', chr(10)).replace('sys' + chr(10) + 'print', 'sys; print')}
X
echo "tools over"; }}"""
def good_tools(m, since=0):
    m.wait_for("^tools over", 120, since); l = [x for x in m.said[since:] if x.startswith("tool ")]; expect(l and not [x for x in l if "BAD" in x], f"{m.name}: all {len(l)} tools start:\n      " + "\n      ".join(x[5:150] for x in l))

c = machine("core", f"""sys stop fridolin
install -d -o fridolin -g fridolin -m 700 /data/fridolin; /usr/lib/fridolin-os/fridolin/start paths >/dev/null
mkdir -p /data/system/services
{{ grep -v '^#' /etc/system/services/fridolin; printf 'set %s\\n' {' '.join(SETTINGS)} ANTHROPIC_API_KEY=dummy-not-a-key; }} >/data/system/services/fridolin
echo {base64.b64encode(set_up.encode()).decode()} | base64 -d >/tmp/set-up.py; python3 /tmp/set-up.py; sys load; sys start fridolin
until curl -fs -o /dev/null http://127.0.0.1:18765/health; do sleep .2; done
fridolin-update status; time fridolin-update {NEWEST}; echo "update ended with $?"; fridolin-update status; du -shx /run/fridolin/* ; cat /dev/store | head -3
{tools('/data/fridolin/home')}
until curl -fs -o /dev/null http://127.0.0.1:18765/health; do sleep .2; done; echo "token $(cat /data/fridolin/dashboard.token)"
tail -n +1 -F /data/system/log/fridolin.log""", f"user,hostfwd=tcp:127.0.0.1:{PORT}-:18765")
m = c.wait_for(r"^update ended with (\d+)", 900); expect(m.group(1) == "0", "the core's machine fetched the published version: " + ", ".join(l for l in c.said if re.match(r"real|fridolin is|fridolin \S+:|before", l)))
good_tools(c); token = c.wait_for(r"^token (\S+)").group(1); c.wait_for(r"(?i)tailnet.*(test\.ts\.net|100\.64\.)")
VERSION = c.wait_for(r"^fridolin is version (\S+) now").group(1)
def ask(method, path, body=None, most=60):
    try:
        k = http.client.HTTPConnection("127.0.0.1", PORT, timeout=most * slow); k.request(method, path, None if body is None else json.dumps(body), {"Host": "127.0.0.1:18765", "X-Bridge-Token": token, "X-Bridge-Dashboard": "1", "Content-Type": "application/json"}); r = k.getresponse(); return r.status, r.read().decode()
    except (OSError, http.client.HTTPException) as e: return 0, str(e)
def must(method, path, body=None):
    s, b = ask(method, path, body); return json.loads(b or "null") if s in (200, 201, 202) else end(f"{method} {path}: {s} {b[:400]}")
def node(): s, b = ask("GET", "/api/nodes"); l = (json.loads(b).get("nodes") or []) if s == 200 else []; return l[0] if l else {}
j = must("POST", "/api/nodes/join-code")
n = machine("node", f"export {' '.join(SETTINGS)}; fridolin-join {j['code']} {j['core']} box-of-ours || echo JOIN FAIL; {LOG}")
until("the node does not come", node, 120); i = node()["id"]; must("POST", f"/api/nodes/{i}/approve"); must("POST", f"/api/nodes/{i}/approve-commands"); until("the node is not online", lambda: node().get("online"), 120)
was = node()["version"]; expect(was != VERSION, f"the node is online with the version that came with the system, {was}; the core has {VERSION}")
t = time.time(); must("POST", f"/api/nodes/{i}/update", {}); seen = []
def over():
    x = node(); u = x.get("update") or {}; s = f"{u.get('state')} {u.get('error', '')}".strip()
    if s not in seen: seen.append(s); print(f"      {time.time() - t:4.0f} s  {s}", flush=True)
    return x.get("online") and x.get("version") == VERSION and u.get("state") not in ("updating", "restarting", "sending") or u.get("state") == "failed"
until(lambda: f"the node does not get there: {node()}", over, 1200); time.sleep(2); x = node(); expect(x["version"] == VERSION and x["online"], f"\"Update\" on the page Nodes: the node has {x['version']} after {time.time() - t:.0f} s: {x.get('update')}")

# A brain in its cell, with the published version's tools.
must("POST", "/api/brains", {"path": "/data/fridolin/brains-folders/main", "create_dir": True, "manifest": {"id": "main", "name": "Main", "role": "core", "routing": {"handles_dms": True}}})
def outbox(): s, b = ask("GET", "/api/dev/outbox"); return [m for m in (json.loads(b) or [] if s == 200 else []) if m["jid"] == CHAT]
must("POST", "/api/dev/inbound", {"jid": CHAT, "text": "please run: codex --version; python3 -c 'import yt_dlp; print(yt_dlp.__name__)'; fridolin version; echo x >/opt/fridolin/x || echo closed :end"})
said = until(lambda: f"the brain does not answer: {outbox()}", lambda: next((m["text"] for m in outbox() if "it said" in m["text"]), None), 120)[0]; expect("codex" in said and "yt_dlp" in said and VERSION in said and "closed" in said, f"a brain works with it: {' '.join(said.split())[:300]}")
bad = [l for m in machines.values() for l in m.said if "panic" in l.lower()]; expect(not bad, f"no panic {bad[:3]}")
print("PUBLISHED PASS"); end()
