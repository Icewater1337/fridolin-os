#!/usr/bin/env python3
# The real fridolin on our system, looked at from outside, as its user would:
# opens the dashboard, changes a setting, switches off, on, pulls the plug.
# Runs on the computer, not in the machine: tests/fridolin.py ARCH (make
# fridolin-check). WhatsApp is always off. The image needs fridolin's checkout
# next to this folder, so this is not part of "make check".
import http.client, json, os, re, signal, subprocess, sys, threading, time
os.chdir(os.path.dirname(os.path.abspath(__file__)) + "/.."); arch = sys.argv[1]; PORT = 18766; HOST = "127.0.0.1:18765"
folder = f"out/check-{arch}"; os.makedirs(folder, exist_ok=True); disk = f"{folder}/fridolin.disk"
with open(disk, "wb") as f: f.truncate(4 << 30)
cookie = proof = "" # a session has both
def ask(method, path, body=None, most=20):
    "one request, as the browser sends it"
    global cookie
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=most); h = {"Host": HOST, "X-Bridge-Dashboard": "1", "Cookie": cookie, "X-Bridge-Session": proof}
    if body is not None: body = json.dumps(body); h["Content-Type"] = "application/json"
    c.request(method, path, body, h); r = c.getresponse(); b = r.read()
    if r.getheader("Set-Cookie"): cookie = r.getheader("Set-Cookie").split(";")[0]
    return r.status, b, r
class Machine:
    def __init__(self, job):
        global PORT
        PORT += 1                                           # the last one may still be taken
        self.began = time.time(); self.said = []
        self.p = subprocess.Popen(["out/vm", "-arch", arch, "-mem", "4G", "-image", f"out/system-{arch}.img", "-net", f"user,hostfwd=tcp:127.0.0.1:{PORT}-:18765", "-disk", disk, "-time", "300", "-up", "-job", job], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True)
        threading.Thread(target=self.listen, daemon=True).start()
    def listen(self):
        for l in self.p.stdout: self.said.append(l.decode(errors="replace").rstrip())
    def healthy(self):
        while time.time() < self.began + 120 and self.p.poll() is None:
            try:
                if ask("GET", "/health", most=.2)[0] == 200: return time.time() - self.began
            except (OSError, http.client.HTTPException): pass
            time.sleep(.02) # knocking too early makes QEMU wait, so with little patience
        self.fail("fridolin does not answer")
    def wait_for(self, pattern, most=90):
        end = time.time() + most
        while time.time() < end:
            for l in list(self.said):
                if m := re.search(pattern, l): return m
            time.sleep(.05)
        self.fail(f"never said {pattern}")
    def fail(self, why):
        print("\n".join(self.said[-40:])); self.p.poll() is None and os.killpg(self.p.pid, signal.SIGKILL); sys.exit(f"FRIDOLIN FAIL {why}")
    def expect(self, ok, why): ok or self.fail(why)
    def plug(self):
        os.killpg(self.p.pid, signal.SIGKILL); self.p.wait()
        while True: # until really gone: it holds the disk that long
            try: os.killpg(self.p.pid, 0)
            except ProcessLookupError: return
            except PermissionError: pass # macOS says so while it is ending
            time.sleep(.05)
    def end(self): self.p.wait(200)
def setting(m, want=None):
    s, b, r = ask("GET", "/api/config"); m.expect(s == 200, f"/api/config: {s} {b[:200]}"); c = json.loads(b); inner = c["config"]
    if want is None: return inner.get("timezone")
    inner["timezone"] = want; s, b, r = ask("PUT", "/api/config", {"etag": c["etag"], "config": inner}); m.expect(s == 200, f"changing a setting: {s} {b[:300]}")

m = Machine("until curl -fs -o /dev/null http://127.0.0.1:18765/health; do sleep .1; done; runuser -u fridolin -- /usr/lib/fridolin-os/fridolin/start open --print; sleep 200")
first = m.healthy(); r = json.loads(ask("GET", "/ready")[1]); m.expect(r["ready"] and r["whatsapp"] == "disabled", f"not ready, or with WhatsApp: {r}")
s, page, _ = ask("GET", "/"); m.expect(s == 200 and b"<html" in page, "no page"); s = ask("GET", "/api/brains")[0]; m.expect(s == 401, f"open without a login: {s}")
code = m.wait_for(r"#login=(\S+)").group(1); s, b, _ = ask("POST", "/api/login", {"code": code}); m.expect(s == 200, "the link does not work"); proof = json.loads(b)["binding"]; m.expect(ask("GET", "/api/brains")[0] == 200, "not logged in")
setting(m, "America/New_York"); m.expect(setting(m) == "America/New_York", "the setting is not there")
files = sorted(set(re.findall(rb'(?:src|href)="(/[^"#]+)"', page)))
for f in files: s, b, _ = ask("GET", f.decode()); m.expect(s == 200 and b, f"{f}: {s}")
m.plug()                                                    # no goodbye at all
m = Machine("until [ -e /data/off ]; do sleep .2; [ $SECONDS -gt 12 ] && touch /data/off; done; sys; free -m | head -2; ps -eo rss,comm | sort -n | tail -2; rm /data/off")
second = m.healthy(); m.expect(ask("GET", "/api/brains")[0] == 200, "the login is gone"); m.expect(setting(m) == "America/New_York", "the setting is gone after pulling the plug"); setting(m, "Asia/Tokyo"); m.end()
m.expect("power off (0)" in m.said[-1], "no orderly end: " + m.said[-1]); print("\n".join(m.said[-12:]))
m = Machine(open("tests/tools.sh").read()); third = m.healthy(); m.expect(setting(m) == "Asia/Tokyo", "the setting is gone after switching off"); m.end(); m.expect("TOOLS PASS" in m.said, "a tool does not work")
print(f"FRIDOLIN PASS, {len(files) + 1} files of the page; from starting the machine to the dashboard: {first:.1f} s with an empty disk, then {second:.1f} s and {third:.1f} s")
