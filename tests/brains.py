#!/usr/bin/env python3
# The real fridolin with two brains, each in a cell, with the real Claude Code
# and the fake AI server. A brain gets messages as from WhatsApp; the fake AI
# lets it run what the message says. In our system's image, as root: see
# inside.py. WhatsApp is off, the data folder new and empty. The fake AI
# server is outside the machine, as the real one: a cell reaches only its own
# core on the machine itself.
# usage: brains.py ADDRESS_OF_THE_FAKE_AI [-v]
import http.client, json, os, re, subprocess, sys, threading, time
HOST = ("127.0.0.1", 18765); DATA = "/data/fridolin"; bad = 0
env = dict(os.environ, ANTHROPIC_BASE_URL=sys.argv[1], ANTHROPIC_API_KEY="dummy-not-a-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1")
os.makedirs(DATA, exist_ok=True); os.chown(DATA, 10001, 10001)
subprocess.run(["/usr/lib/fridolin-os/fridolin/start", "paths"], env=env, stdout=subprocess.DEVNULL, check=True)
with open(DATA + "/config.json") as f: c = json.load(f)
c["allowed_numbers"] = ["15550100001@s.whatsapp.net", "15550100002@s.whatsapp.net"]; c["debounce"] = {"quiet_ms": 0}; c["sandbox"] = {**c.get("sandbox", {}), "enabled": True}
with open(DATA + "/config.json", "w") as f: json.dump(c, f)
log = open("/tmp/core.log", "wb"); core = subprocess.Popen(["/usr/lib/fridolin-os/fridolin/start", "run", "--container", "--no-whatsapp"], env=env, stdout=log, stderr=log)
def give_up(why): print(open("/tmp/core.log").read()[-6000:]); print("BRAINS FAIL", why); os._exit(1)
def ask(method, path, body=None):
    c = http.client.HTTPConnection(*HOST, timeout=20); h = {"X-Bridge-Token": token, "X-Bridge-Dashboard": "1", "Content-Type": "application/json"}
    c.request(method, path, None if body is None else json.dumps(body), h); r = c.getresponse(); return r.status, r.read().decode()
token = ""; end = time.time() + 60
while True:
    try:
        if ask("GET", "/health")[0] == 200: break
    except OSError: pass
    if time.time() > end or core.poll() is not None: give_up("the core does not answer")
    time.sleep(.05)
token = open(DATA + "/dashboard.token").read().strip()
for name in ("one", "two"):
    s, b = ask("POST", "/api/brains", {"path": f"{DATA}/brains-folders/{name}", "create_dir": True, "manifest": {"id": name, "name": name.title(), "routing": {"handles_dms": name == "one"}}})
    if s != 200: give_up(f"new brain {name}: {s} {b}")
def brain(name, command, most=int(os.environ.get("MOST", 110))):
    "what the brain's Claude Code says after it ran that"
    chat = {"one": "15550100001@s.whatsapp.net", "two": "15550100002@s.whatsapp.net"}[name]; t = time.time()
    def outbox(): return [(m["ts"], m["text"]) for m in json.loads(ask("GET", "/api/dev/outbox")[1]) if m["jid"] == chat]
    old = set(outbox()); s, b = ask("POST", "/api/dev/inbound", {"jid": chat, "text": f"please run: {command} :end", "brain": name})
    if s != 202 or "ignored" in b: give_up(f"message to {name}: {s} {b}")
    while time.time() < t + most:
        new = [m for _, m in sorted(set(outbox()) - old)]
        if any("it said" in m or "went wrong" in m for m in new): return "\n".join(new)
        time.sleep(.1)
    give_up(f"no answer from {name} to {command}: {outbox()}")
def check(what, name, command, *wanted, never=()):
    global bad
    t = time.time(); said = brain(name, command); ok = all(re.search(w, said) for w in wanted) and not any(re.search(w, said) for w in never); bad += not ok
    print(("ok   " if ok else "FAIL ") + f"{what}, {time.time() - t:.1f} s" + ("" if ok and "-v" not in sys.argv else "\n" + said), flush=True)
SECRET = "only-two-knows-this"
check("a brain works in its folder", "two", f"echo {SECRET} > secret.txt; mkdir -p t && cd t && git init -q . && echo hi > a && git add a && git -c user.name=t -c user.email=t@example.com commit -qm x && git log --oneline | cut -d' ' -f2; python3 -c 'print(6*7)'; node -e 'console.log(1+1)'; id -un; pwd", r"x\n42\n2\nbrain-two\n/data/fridolin/brains-folders/two/t")
check("it does not see the others", "one", f"cat {DATA}/brains-folders/two/secret.txt {DATA}/dashboard.token {DATA}/bridge.db {DATA}/config.json 2>&1 | grep -c 'No such file'; ls {DATA}/brains-folders; echo $(ls /proc | grep -c '^[0-9]') processes; cat /proc/cells 2>&1", r"4\none\n\d processes", never=(SECRET, "threads"))
check("it writes nowhere else", "one", "for f in /etc/x /usr/bin/x /opt/fridolin/x /data/x /x /tmp/x; do echo a > $f && echo wrote $f; done 2>&1 | grep -v 'Read-only'", r"it said: wrote /data/x\nwrote /x\nwrote /tmp/x$") # its own empty places, see below
left = [f for f in ("/data/x", "/x", "/tmp/x") if os.path.exists(f)]; bad += len(left); print("FAIL " + str(left) if left else "ok   and nothing of that is left outside")
check("it reaches the core only with its own token", "one", "for p in health api/brains; do curl -s -o /dev/null -w '%{http_code} ' http://127.0.0.1:18765/$p; done; ls $FRIDOLIN_BRAIN_TOKEN_FILE; /opt/fridolin/fridolin memory search x 2>&1 | head -3", r"200 401 ")
# One brain does its worst; the other one works on, and the core.
WORST = {"ends every process it can reach": ("kill -9 -1", "went wrong"),
    "takes all the memory": ("python3 -c 'l=[bytearray(10**6) for _ in range(100000)]'; echo ended $?", r"ended (1|137)|went wrong"),
    "starts processes without end": ("(f() { f | f & }; f) 2>/dev/null; sleep 5; echo over", "over|went wrong|temporarily unavailable"),
    "fills the disk": (f"head -c 20G /dev/zero > {DATA}/brains-folders/one/big; ls -s {DATA}/brains-folders/one/big | cut -c1; rm {DATA}/brains-folders/one/big; echo over", "over")}
for what, (command, wanted) in WORST.items():
    done = []; w = threading.Thread(target=lambda: done.append(brain("one", command))); w.start(); n = 0; slowest = 0; t0 = time.time()
    while w.is_alive() or n < 5:
        t = time.time(); s = ask("GET", "/health")[0]; slowest = max(slowest, time.time() - t); bad += s != 200
        if n == 2: check("  meanwhile the other brain", "two", "cat secret.txt", SECRET)
        n += 1; time.sleep(.2)
    said = "".join(done); ok = bool(re.search(wanted, said)); bad += not ok
    print(("ok   " if ok else "FAIL ") + f"it {what}, {time.time() - t0:.1f} s; the core answered {n} times, at the latest after {slowest * 1000:.0f} ms" + ("" if ok and "-v" not in sys.argv else f": {said[-300:]!r}"), flush=True)
    mem = [int(l.split()[1]) // 1024 for l in open("/proc/meminfo") if l.startswith("MemFree")]; print("     free memory:", mem[0], "MB")
check("the bad brain works again", "one", "echo fine; ps ax | wc -l", "fine")
for name in ("one", "two"):
    r = subprocess.run(["/usr/lib/fridolin-os/fridolin/start", "check", "--config", DATA + "/config.json", "--try-sandbox", name], env=env, capture_output=True, text=True); ok = r.returncode == 0 and "FAIL" not in r.stdout and "hidden:" in r.stdout; bad += not ok
    print("ok   fridolin's own look into the sandbox of " + name if ok else f"FAIL {r.returncode} {r.stdout[-3000:]} {r.stderr[-1000:]}")
print(open("/proc/cells").read()); core.terminate(); core.wait(30); time.sleep(.5); left = open("/proc/cells").read().split("\n")[1:-1]
if left: bad += 1; print("cells left:", left)
print("BRAINS PASS" if not bad else f"BRAINS FAIL {bad}"); sys.exit(bad != 0)
