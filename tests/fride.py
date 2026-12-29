#!/usr/bin/env python3
# FrIDE and its buckets in the whole system. Runs on the computer: tests/fride.py ARCH
# [NAME...] (make fride-check). Two machines at a time (JOBS); without names, everything:
#   two      milestone 3: tasks in two buckets at once, one crashes (tests/two-buckets.py)
#   guards, takes, walls    FrIDE's own tests with real sandboxes (tests/fride-tests.sh)
#   clear    a login does not cross a network without encryption
import http.server, os, re, subprocess, sys, threading, time
os.chdir(os.path.dirname(os.path.abspath(__file__)) + "/.."); arch, only = sys.argv[1], sys.argv[2:]
folder = f"out/fride-check-{arch}"; os.makedirs(folder, exist_ok=True)
ai = subprocess.Popen([sys.executable, "tests/claude-run/mock.py", "0"], stdout=subprocess.PIPE, text=True); port = ai.stdout.readline().strip()
heard = []
class Hears(http.server.BaseHTTPRequestHandler):
    def do_GET(self): heard.append(self.headers.get("Authorization")); self.send_response(200); self.send_header("Content-Length", "0"); self.end_headers()
    def log_message(self, *a): pass
other = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Hears); threading.Thread(target=other.serve_forever, daemon=True).start()
CLEAR = f"""cd /; as() {{ setpriv --reuid=10002 --regid=10002 --clear-groups "$@"; }}; until [ -S /data/buckets/socket ]; do sleep .1; done
as sbx create --name one --memory 1024m shell; as sbx policy allow network --sandbox one 10.0.2.2:{other.server_port}; as sbx secret set-custom --sandbox one --host 10.0.2.2 --placeholder stand-in-0123456789 --command 'echo the-real-one'
as sbx exec one curl -sS -H 'Authorization: Bearer stand-in-0123456789' http://10.0.2.2:{other.server_port}/ && echo CLEAR PASS"""
# Where Claude Code talks to the fake server, nobody else can be reached.
alone = f"user,restrict=on,guestfwd=tcp:10.0.2.100:9999-cmd:nc 127.0.0.1 {port}"
jobs = {"two": (alone, "python3 /tests/two-buckets.py 10.0.2.100:9999", "TWO BUCKETS PASS"), "guards": ("user", "/tests/fride-tests.sh TestRealSandboxGuardsLogins", "FRIDE TESTS PASS"),
        "takes": ("user", "/tests/fride-tests.sh TestSandboxTakesATask", "FRIDE TESTS PASS"), "walls": ("user", "/tests/fride-tests.sh TestSandboxWalls", "FRIDE TESTS PASS"), "clear": ("user", CLEAR, "CLEAR PASS")}
bad = []; lock = threading.Lock(); todo = iter([(n, *jobs[n]) for n in only or jobs])
def work():
    while True:
        with lock: j = next(todo, None)
        if not j: return
        name, net, job, good = j; t = time.time(); disk = f"{folder}/{name}.disk"
        with open(disk, "wb") as f: f.truncate(16 << 30)
        with open(f"{folder}/{name}.log", "w") as f: subprocess.run(["out/vm", "-arch", arch, "-machines", "-mem", "6G", "-image", f"out/fride-check-{arch}.img", "-disk", disk, "-net", net, "-up", "-time", "600", "-job", job], stdin=subprocess.DEVNULL, stdout=f, stderr=f)
        said = open(f"{folder}/{name}.log", errors="replace").read(); ok = re.search("^" + good, said, re.M) is not None
        if name == "clear" and heard != ["Bearer stand-in-0123456789"]: ok = False; said += f"\nthe other computer heard {heard}"
        with lock:
            print(f"{'ok  ' if ok else 'FAIL'}  {name:<8} {time.time() - t:4.0f} s", flush=True)
            print("\n".join("        " + l for l in re.findall(r"^ *[0-9.]+ s  .*", said, re.M)) if ok and name == "two" else "" if ok else said[-6000:], end="\n" if not ok or name == "two" else "")
            if not ok: bad.append(name)
        with open(disk, "wb"): pass # takes no room any more
threads = [threading.Thread(target=work) for _ in range(int(os.environ.get("JOBS", 2)))]
for t in threads: t.start()
for t in threads: t.join()
ai.kill(); print("FRIDE PASS" if not bad else f"FRIDE FAIL {bad}"); sys.exit(bool(bad))
