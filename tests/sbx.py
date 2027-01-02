#!/usr/bin/python3
# The service that keeps buckets, and its command "sbx" with the words FrIDE uses:
# what runs in a bucket, what stays, what gets out and what does not.
import base64, hashlib, http.server, json, os, re, signal, socket, ssl, subprocess, sys, threading, time
F = "/tmp/buckets"; os.environ["BUCKETS_FOLDER"] = F; T0 = time.monotonic(); T1 = time.time()
def need(ok, what="", *more):
    if not ok: raise AssertionError(" ".join(map(str, (what,) + more)))
def sbx(*a, stdin=None, ok=True, text=True):
    p = subprocess.run(["sbx", *a], input=stdin if stdin is None or not text else stdin.encode(), stdin=subprocess.DEVNULL if stdin is None else None, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=150)
    if ok: need(p.returncode == 0, "sbx", a, p.returncode, p.stderr[-600:])
    return (p.stdout.decode(errors="replace") if text else p.stdout) if ok else p
def sh(name, script, *a, **k): return sbx("exec", *(["-i"] if k.get("stdin") is not None else []), name, "sh", "-c", script, "x", *a, **k)
TESTS = []
def test(f): TESTS.append(f); return f

@test
def what_fride_asks_first():
    need(re.search(r"v([0-9]+)\.([0-9]+)\.[0-9]+", sbx("version")).groups() >= ("0", "50"))
    need({c["name"]: c["status"] for c in json.loads(sbx("diagnose", "--json"))["checks"]} == {"Daemon": "pass", "Authentication": "pass", "Virtual machines": "pass"})
    r = json.loads(sbx("policy", "ls", "--json"))["rules"]; need([x for x in r if x["scope"] == "global" and x["decision"] == "deny" and x["resources"] == ["**"] and x["status"] == "active"], r)
    s = {x["key"]: x["value"] for x in json.loads(sbx("settings", "ls", "--json"))}; need(s["ssh.agentForwardingEnabled"] is False and s["claude.chrome"] is False)
    need(json.loads(sbx("mcp", "ls", "--json")) == [] and json.loads(sbx("ls", "--json")) == [])
    for bad in (["nonsense"], ["create", "--name", "../x", "shell"], ["create", "--name", "a", "--mount", "/", "shell"], ["exec", "none", "true"], ["policy", "allow", "network", "a.b:1"], ["create", "--name", "socket"]):
        p = sbx(*bad, ok=False); need(p.returncode != 0 and p.stderr, bad)
@test
def two_are_made():
    for n in ("one", "two"): sbx("create", "--name", n, "--memory", "1024m", "-t", "docker.io/docker/sandbox-templates:claude-code-docker", "--pull", "missing", "--skills", "off", "-p", "7788", "shell")
    need([(r["name"], r["status"]) for r in json.loads(sbx("ls", "--json"))] == [("one", "stopped"), ("two", "stopped")])
    t = [threading.Thread(target=lambda n=n: got.__setitem__(n, sh(n, "id -un; echo $HOME; pwd; uname -s"))) for n in ("one", "two")]; got = {}; [x.start() for x in t]; [x.join() for x in t]
    need(got == {n: "agent\n/home/agent\n/home/agent\nLinux\n" for n in ("one", "two")}, got)
    need([r["status"] for r in json.loads(sbx("ls", "--json"))] == ["running"] * 2)
@test
def running_things():
    p = sbx("exec", "one", "sh", "-c", "echo out; echo err >&2; exit 7", ok=False); need((p.returncode, p.stdout, p.stderr) == (7, b"out\n", b"err\n"), p)
    p = sbx("exec", "one", "sh", "-c", "kill -9 $$", ok=False); need(p.returncode == 137, p)
    p = sbx("exec", "one", "no-such-thing", ok=False); need(p.returncode != 0 and b"no-such-thing" in p.stderr, p)
    big = os.urandom(20 << 20); t = time.monotonic(); back = sbx("exec", "-i", "one", "cat", stdin=big, text=False); need(back == big, "20 MB there and back", len(back), next((i for i in range(0, len(back), 4096) if back[i:i + 4096] != big[i:i + 4096]), None)); t = time.monotonic() - t; print(f"     {40 / t:.0f} MB/s through the line")
    # Nobody reads what is said; the rest goes on, and with the caller goes who only talks. What stays running does not hold the caller up.
    hang = subprocess.Popen(["sbx", "exec", "one", "sh", "-c", "yes"], stdout=subprocess.PIPE); time.sleep(.5); need(sh("one", "echo still here") == "still here\n"); hang.kill(); hang.wait()
    for _ in range(50):
        if sh("one", "pgrep -x yes; true") == "": break
        time.sleep(.1)
    need(sh("one", "pgrep -x yes; true") == "", "it talks to nobody for ever")
    t = time.monotonic(); need(sh("one", "sleep 60 & echo done") == "done\n"); need(time.monotonic() - t < 10, "waited for what stays")
    t = [threading.Thread(target=lambda i=i: res.append(sh("one", 'echo "$1"; sleep .2', str(i)) == f"{i}\n")) for i in range(20)]; res = []; [x.start() for x in t]; [x.join() for x in t]; need(res == [True] * 20, res)
    need(sh("one", "stat -c '%a %U' /tmp ~") == "1777 root\n755 agent\n"); need(sh("one", "sudo -n id -u; sudo sh -c 'echo x > /etc/of-root; echo echo I stay > /usr/bin/of-root; chmod 755 /usr/bin/of-root'; stat -c %U /etc/of-root") == "0\nroot\n")
@test
def two_know_nothing_of_each_other():
    sh("one", "echo secret-of-one > ~/mine; echo x > /tmp/x"); need(sh("two", "ls -A ~ /tmp; cat ~/mine 2>&1; true").find("secret-of-one") < 0)
    need(sh("two", "ls /data /tmp 2>&1; cat /proc/[0-9]*/cmdline | tr '\\0' ' '").find("buckets") < 0)
    need(sh("two", "hostname; cat /proc/net/tcp | wc -l").startswith("bucket\n")); need(not os.path.exists("/home/agent/mine"))
@test
def the_way_out():
    saw = []; got = lambda name: saw[-1].get(name)
    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        def do_GET(s):
            n = int(s.headers.get("Content-Length") or 0); body = s.rfile.read(n); saw.append(s.headers)
            b = json.dumps({"path": s.path, "method": s.command, "auth": s.headers.get("Authorization"), "token": s.headers.get("Private-Token"), "other": s.headers.get("X-Other"), "sum": hashlib.sha256(body).hexdigest()}).encode()
            s.send_response(200); s.send_header("Content-Length", str(len(b))); s.end_headers(); s.wfile.write(b)
        do_POST = do_GET
        def log_message(*a): pass
    plain = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H); port = plain.server_address[1]; threading.Thread(target=plain.serve_forever, daemon=True).start()
    safe = http.server.ThreadingHTTPServer(("127.0.0.1", 443), H); c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); c.load_cert_chain("/tmp/srv.pem"); safe.socket = c.wrap_socket(safe.socket, server_side=True); threading.Thread(target=safe.serve_forever, daemon=True).start()
    url = f"http://host.docker.internal:{port}/a?b=c"; get = 'curl -sS -m 20 -w " %{http_code}" "$@" 2>&1; true'
    need("403" in sh("one", get, url), "nothing is allowed at first"); need("may not reach" in sh("one", get, url))
    need("Could not resolve" in sh("one", "curl -sS -m 5 --noproxy '*' http://example.com 2>&1; true"), "past the proxy")
    need("" == sh("one", "ls /sys/class/net 2>/dev/null | grep -v lo; true"))
    sbx("policy", "allow", "network", "--sandbox", "one", f"localhost:{port},localhost:443")
    r = json.loads(sbx("policy", "ls", "--json"))["rules"]; mine = [x for x in r if x["scope"] == "sandbox:one"]; need([x["resources"] for x in mine] == [[f"localhost:{port}"], ["localhost:443"]] and all(x["editable"] and x["decision"] == "allow" for x in mine), r)
    o = sh("one", get, url); need(o.endswith("200") and '"/a?b=c"' in o, o); need("403" in sh("two", get, url), "a rule of one counts for two")
    big = os.urandom(5 << 20); o = sh("one", 'head -c 5242880 /dev/urandom > /tmp/b; sha256sum < /tmp/b; ' + get, "-T", "/tmp/b", "-X", "POST", url); need(o.split()[0] in o.split("\n", 1)[1], o)
    # Encrypted: end to end without a login ...
    s = "https://host.docker.internal/x"; o = sh("one", get, "-k", s); need(o.endswith("200") and "null" in o, o); need("issuer" not in o)
    who = "echo | openssl s_client -proxy 127.0.0.1:3128 -connect localhost:443 2>/dev/null | grep -i issuer; true"; need("this bucket" not in sh("one", who))
    # ... and opened for the hosts of one, where the real one takes the place of the stand-in.
    open("/tmp/login", "w").write("the-real-one\n"); sbx("secret", "set-custom", "--sandbox", "one", "--host", "localhost", "--placeholder", "fride-guarded-0123456789", "--command", "cat /tmp/login")
    l = json.loads(sbx("secret", "ls", "--sandbox", "one", "--json")); need(l == {"secrets": [], "custom_secrets": [{"targets": ["localhost"], "placeholder": "fride-guarded-0123456789"}]}, l); need(json.loads(sbx("secret", "ls", "-g", "--json"))["custom_secrets"] == [])
    need("this bucket" in sh("one", who)); o = sh("one", get, "-H", "Authorization: Bearer fride-guarded-0123456789", "-H", "PRIVATE-TOKEN: fride-guarded-0123456789", s.replace("host.docker.internal", "localhost"), "--noproxy", ""); need((got("Authorization"), got("Private-Token")) == ("Bearer the-real-one", "the-real-one"), o)
    # The host quotes them in its answer: the bucket gets stars, and the stand-in stays in headers that are not for logins.
    need('"Bearer ************"' in o and '"token": "************"' in o and "the-real" not in o, o); o = sh("one", get, "-H", "X-Other: fride-guarded-0123456789", "https://localhost/", "--noproxy", ""); need(got("X-Other") == "fride-guarded-0123456789", o)
    o = sh("one", get, "-X", "TRACE", "-H", "Authorization: Bearer fride-guarded-0123456789", "https://localhost/", "--noproxy", ""); need("405" in o, o)
    o = sh("one", get, "-u", "x:fride-guarded-0123456789", "https://localhost/", "--noproxy", ""); b = base64.b64encode(b"x:the-real-one").decode(); need(got("Authorization") == "Basic " + b and b not in o, o)
    open("/tmp/login", "w").write("a-renewed-one\n"); o = sh("one", get, "-H", "Authorization: token fride-guarded-0123456789", "https://localhost/", "--noproxy", ""); need(got("Authorization") == "token a-renewed-one", o); saw.clear()
    # Also at another port, and to this computer without encryption, as nothing crosses a network then (tests/fride.py: what does goes without).
    o = sh("one", get, "-H", "Authorization: token fride-guarded-0123456789", url); need(got("Authorization") == "token a-renewed-one", o); saw.clear()
    other = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H); other.socket = c.wrap_socket(other.socket, server_side=True); threading.Thread(target=other.serve_forever, daemon=True).start()
    sbx("policy", "allow", "network", "--sandbox", "one", f"localhost:{other.server_address[1]}"); o = sh("one", get, "-H", "Authorization: token fride-guarded-0123456789", f"https://localhost:{other.server_address[1]}/", "--noproxy", ""); need(got("Authorization") == "token a-renewed-one", o)
    for n in ("one", "two"): need("a-renewed-one" not in sh(n, "env; cat /proc/*/environ 2>/dev/null | tr '\\0' '\\n'; cat /etc/ssl/bucket.crt"), "the real one is in the bucket")
    # Another name inside than outside, and a rule that goes away with a connection open.
    o = sh("one", get, "-H", "Host: github.com", "https://localhost/", "--noproxy", ""); need("421" in o, o)
    slow = subprocess.Popen(["sbx", "exec", "one", "python3", "-c", f"import socket,time; s=socket.create_connection(('127.0.0.1',3128)); s.sendall(b'CONNECT localhost:{port} HTTP/1.1\\r\\nHost: x\\r\\n\\r\\n'); print(s.recv(99)[:12], flush=True); print(len(s.recv(99)), flush=True)"], stdout=subprocess.PIPE); need(b"200" in slow.stdout.readline())
    sbx("policy", "rm", "network", "--sandbox", "one", "--id", mine[0]["id"], "--force"); need(slow.stdout.readline() == b"0\n", "an open connection outlives its rule"); slow.wait(20); need("403" in sh("one", get, url))
    sbx("secret", "rm", "--placeholder", "fride-guarded-0123456789", "--sandbox", "one", "-f"); need("this bucket" not in sh("one", who))
    sbx("policy", "allow", "network", "--sandbox", "one", "this-machine.test:80"); need("this computer" in sh("one", get, "http://this-machine.test/"), "a name that points here")
    # A star means neither this computer, however it is spelled, nor the local network.
    sbx("policy", "allow", "network", "--sandbox", "one", f"**:{port}"); raw = lambda b: sh("one", "exec python3 -c 'import socket,sys; s=socket.create_connection((\"127.0.0.1\",3128)); s.settimeout(20)\ntry:\n  s.sendall(sys.stdin.buffer.read())\n  while b := s.recv(4096): sys.stdout.buffer.write(b); sys.stdout.flush()\nexcept (ConnectionError, BrokenPipeError): pass'", stdin=b)
    saw.clear()
    for name in ("localhost", "localhost.", "localhost..", "host.docker.internal..", "[localhost]", "[localhost.].", "LOCALHOST..", "\uff4cocalhost", "127.0.0.1", "[::1]", "[::ffff:127.0.0.1]", "2130706433", "this-machine.test"):
        o = raw(f"GET http://{name}:{port}/ HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"); need(o[9:12] in ("", "400", "403", "502") and not saw, name, o)
    o = raw(f"GET http://a.local-net.test:{port}/ HTTP/1.1\r\nHost: x\r\n\r\n"); need("in the local network" in o, o)
    # Heads without end.
    for head in ("x: " + "y" * 100000, "".join(f"x{i}:\r\n" for i in range(5000))): o = raw(f"GET http://a.b:{port}/ HTTP/1.1\r\n{head}"); need(o == "", o[:200])
@test
def ports():
    port = lambda n: next(r["host_port"] for r in json.loads(sbx("ports", n, "--json")) if r["sandbox_port"] == 7788 and r["host_ip"] == "127.0.0.1")
    for n in ("one", "two"): subprocess.Popen(["sbx", "exec", n, "python3", "-c", f"import http.server,os; os.makedirs('/tmp/w',exist_ok=True); os.chdir('/tmp/w'); open('who','w').write('{n}'); http.server.test(http.server.SimpleHTTPRequestHandler, port=7788, bind='0.0.0.0')"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    def ask(n):
        for _ in range(100):
            try:
                s = socket.create_connection(("127.0.0.1", port(n)), 5); s.sendall(b"GET /who HTTP/1.0\r\n\r\n"); b = b""
                while d := s.recv(4096): b += d
                if b: return b.rsplit(b"\r\n", 1)[-1]
            except OSError: pass
            time.sleep(.1)
    need([ask("one"), ask("two")] == [b"one", b"two"]); sbx("ports", "one", "--publish", "9000"); need({r["sandbox_port"] for r in json.loads(sbx("ports", "one", "--json"))} == {7788, 9000})
@test
def one_that_lies():
    # Its own root says what it likes on the line. It loses the line and is switched off, and nobody else notices.
    sh("two", "echo mine > ~/of-two; sync"); deaf = socket.create_server(("127.0.0.1", 0)); port = deaf.getsockname()[1]; sbx("policy", "allow", "network", "--sandbox", "two", f"localhost:{port}")
    lie = "import json,os,struct,sys,time\nw = open('/dev/wire', 'wb', 0)\ndef part(i, kind, b=b''): w.write(struct.pack('<II', i, kind | len(b) << 8) + b)\nopen_ = lambda i, **k: part(i, 1, json.dumps(k).encode())\n"
    lies = {"a part without end": "w.write(struct.pack('<II', 2000, 2 | 0xffffff << 8) + bytes(4000))", "a number of ours": "open_(1, do='proxy')\nopen_(3001, do='proxy')",
            "more than there is room for": f"open_(3000, do='proxy')\npart(3000, 2, b'CONNECT localhost:{port} HTTP/1.1\\r\\nHost: x\\r\\n\\r\\n')\nfor i in range(1000): part(3000, 2, bytes(32768))", "no such kind": "open_(3000, do='proxy')\npart(3000, 99)", "noise": "while True: w.write(os.urandom(4096))"}
    rss = lambda: next(int(l.split()[1]) for l in open(f"/proc/{D.pid}/status") if l.startswith("VmRSS")) >> 10
    for what, how in lies.items():
        subprocess.run(["sbx", "exec", "two", "sudo", "python3", "-c", lie + how + "\ntime.sleep(60)"], capture_output=True, timeout=30)
        for _ in range(100):
            if [r["status"] for r in json.loads(sbx("ls", "--json"))] == ["running", "stopped"]: break
            time.sleep(.1)
        else: need(False, "still running after", what)
        need(sh("one", "echo here") == "here\n", what); need(sh("two", "cat ~/of-two") == "mine\n", "after", what)
    # What is allowed on the line, but asks for things that only the service may ask for, or for a lot.
    p = subprocess.run(["sbx", "exec", "two", "sudo", "python3", "-c", lie + "w = open('/dev/wire', 'wb', 1 << 16) # in few steps, as each takes long\nfor i, d in enumerate(('exec', 'begin', 'connect', 'off', 'time', '', 'proxy')): open_(4000 + 2 * i, do=d, args=['touch', '/tmp/it-got-out'], port=22, now=1)\nfor i in range(3000): open_(5000 + 2 * i, do='proxy'); part(5000 + 2 * i, 2, b'GET http://x')\nfor i in range(3000): part(5000 + 2 * i, 4)\nw.flush(); time.sleep(1)\nprint('done')"], capture_output=True, timeout=60)
    need(p.stdout == b"done\n", p); need(not os.path.exists("/tmp/it-got-out") and abs(time.time() - T1 - (time.monotonic() - T0)) < 5); need(sh("one", "echo here") == "here\n" and sh("two", "echo here") == "here\n"); need(rss() < 300, rss(), "MB")
@test
def one_that_is_deaf():
    # It takes nothing from its line any more. It can be switched off all the same, and the service goes on for the others.
    os.kill(keeper("two"), signal.SIGSTOP); full = subprocess.Popen(["sbx", "exec", "-i", "two", "cat"], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); threading.Thread(target=lambda: full.communicate(bytes(4 << 20)), daemon=True).start(); time.sleep(1)
    t = time.monotonic(); sbx("policy", "allow", "network", "--sandbox", "two", "a.b:1000"); sbx("policy", "ls", "--json"); need(state("two") == "running" and sh("one", "echo here") == "here\n"); need(time.monotonic() - t < 5, "the others wait", time.monotonic() - t)
    sbx("stop", "two"); need(time.monotonic() - t < 35, "it cannot be switched off", time.monotonic() - t); full.wait(20); need(sh("two", "cat ~/of-two") == "mine\n")
@test
def containers_in_one():
    # A project with containers, as its agent starts it: an image made there, a folder of the project in it, the way out by the rules of the bucket, and a port that the bucket has.
    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(s): s.send_response(200); s.send_header("Content-Length", "7"); s.end_headers(); s.wfile.write(b"outside")
        def log_message(*a): pass
    there = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H); port = there.server_address[1]; threading.Thread(target=there.serve_forever, daemon=True).start(); sbx("policy", "allow", "network", "--sandbox", "one", f"localhost:{port}")
    sh("one", """set -e; mkdir -p ~/p/out; cd ~/p; cat > serve.py <<'P'
import os, socket
open("/out/" + os.environ["NAME"], "a").write("started\\n"); s = socket.create_server(("", 80))
while True: c, _ = s.accept(); c.recv(999); c.sendall(b"HTTP/1.0 200 OK\\r\\n\\r\\nfrom " + os.environ["NAME"].encode()); c.close()
P
        cat > Dockerfile <<'P'
FROM scratch
ADD base.tar /
RUN mkdir -p /out && id -u >/made
COPY serve.py /
CMD ["python3.11", "/serve.py"]
P
        cat > compose.yaml <<'P'
services:
  web: {build: ., environment: {NAME: web}, ports: ["8090:80"], volumes: ["./out:/out"], restart: always, depends_on: [db]}
  db: {build: ., environment: {NAME: db}, volumes: ["./out:/out", "kept:/kept"], restart: always}
volumes: {kept: }
P
        L=$(echo /bin/sh; for p in sh id cat mkdir curl python3.11; do p=$(command -v $p); echo $p; ldd $p | grep -o '/[^ ]*'; done; python3.11 -c 'import socket, sys, encodings.idna
for m in list(sys.modules.values()): print(getattr(m, "__file__", None) or "")'); tar chf base.tar -C / $(printf '%s\\n' $L | sort -u | sed 's,^/,,') 2>/dev/null""")
    t = time.monotonic(); p = sbx("exec", "one", "sh", "-c", "cd ~/p && docker compose up -d 2>&1", ok=False); o = p.stdout.decode(errors="replace"); assert p.returncode == 0, o[-1500:]; print(f"     up, with making the image, in {time.monotonic() - t:.1f} s"); need("Container p-web-1  Started" in o, o); inside = lambda c: sh("one", f"cd ~/p; {c}")
    def must(ok, *what): need(ok, *what, "" if ok else inside("docker compose ps -a; docker compose logs 2>&1 | tail -20; sudo tail -5 /run/log/containers.log; true"))
    must(inside("while ! [ -s out/web -a -s out/db ]; do sleep .1; done; cat out/web; stat -c %U out/web; docker compose exec -T web cat /made; docker compose exec -T db sh -c 'echo x > /kept/x'") == "started\nagent\n0\n")
    # Its containers get out as the bucket does, by the same rules and by no other way.
    call = "docker compose exec -T web curl -sS -m 20 -w ' %{http_code}' "; must(inside(call + f"http://host.docker.internal:{port}/") == "outside 200"); must("403" in inside(call + f"http://host.docker.internal:{port + 1}/; true")); must(inside(call + "http://db/") == "from db 200", "each other")
    o = inside(f"(python3 -m http.server 7799 >/dev/null 2>&1 & echo $! >/tmp/pid); sleep 2; curl -s -o /dev/null -w '%{{http_code}} ' --noproxy '*' http://127.0.0.1:7799/; {call} --noproxy '*' http://$(docker network inspect -f '{{{{(index .IPAM.Config 0).Gateway}}}}' p_default):7799/ 2>/dev/null; echo \" $?\"; {call} --noproxy '*' http://10.9.8.7/ 2>/dev/null; echo \" $?\"; kill $(cat /tmp/pid)"); must(o == "200  000 7\n 000 7\n", repr(o))
    # Seen from outside, and after the bucket was off.
    sbx("ports", "one", "--publish", "8090"); ask = lambda: subprocess.run(["curl", "-s", "-m", "20", f"http://127.0.0.1:{next(r['host_port'] for r in json.loads(sbx('ports', 'one', '--json')) if r['sandbox_port'] == 8090)}/"], capture_output=True, text=True).stdout
    must(ask() == "from web"); t = time.monotonic(); sbx("stop", "one"); print(f"     switched off in {time.monotonic() - t:.1f} s"); sh("one", "true")
    for _ in range(100):
        if ask() == "from web": break
        time.sleep(.2)
    else: must(False, inside("docker compose ps -a; docker compose logs; sudo cat /run/log/containers.log"))
    must(inside("cat out/web; docker compose exec -T db cat /kept/x") == "started\nstarted\nx\n"); inside("docker compose down -v --rmi all 2>&1"); must(inside("docker ps -aq; docker volume ls -q") == ""); must("docker" in inside("sbx 2>&1; command -v docker")); there.shutdown()
@test
def what_stays():
    sh("one", "echo kept > ~/kept; mkdir -p ~/d; head -c 30000000 /dev/zero > ~/d/big"); t = time.monotonic(); sbx("stop", "one"); a = time.monotonic(); need([r["status"] for r in json.loads(sbx("ls", "--json"))] == ["stopped", "running"])
    b = time.monotonic(); need(sh("one", "cat ~/kept ~/mine; stat -c %s ~/d/big; ls /tmp") == "kept\nsecret-of-one\n30000000\n"); need(sh("one", "cat /etc/of-root; /usr/bin/of-root") == "x\nI stay\n" and sh("two", "ls /etc/of-root 2>&1; true").count("No such") == 1, "what root installs"); print(f"     switched off in {a - t:.1f} s, on in {time.monotonic() - b:.1f} s")
    # The keeper of one is killed: the other does not notice, and what was safe is there.
    sh("one", "echo safe > ~/safe; sync"); os.kill(keeper("one"), 9); time.sleep(.5)
    need([r["status"] for r in json.loads(sbx("ls", "--json"))] == ["stopped", "running"]); need(sh("two", "echo here") == "here\n"); need(sh("one", "cat ~/safe ~/kept") == "safe\nkept\n")
    sbx("rm", "-f", "one"); need([r["name"] for r in json.loads(sbx("ls", "--json"))] == ["two"]); need(not os.path.exists(F + "/one")); sbx("create", "--name", "one", "--memory", "1024m", "shell"); need(sh("one", "ls ~") == "", "a new one of the same name")
@test
def the_service_starts_anew():
    global D
    D.terminate(); need(D.wait(60) == 0); D = service(); need([(r["name"], r["status"]) for r in json.loads(sbx("ls", "--json"))] == [("one", "stopped"), ("two", "stopped")]); need(sh("two", "echo again") == "again\n")
    os.kill(keeper("two"), signal.SIGSTOP); D.kill(); D.wait(); time.sleep(1); left = [l for l in subprocess.run(["ps", "-eo", "pid,args"], capture_output=True, text=True).stdout.split("\n") if "-wire" in l and "machine" in l]; need(not left, "machines without a keeper", left); D = service("-idle", "2s"); need(sh("two", "echo again") == "again\n")
    # Nothing to do: it goes to sleep. A command that runs keeps it awake, and so does somebody at one of its ports.
    long = subprocess.Popen(["sbx", "exec", "one", "sleep", "7"]); subprocess.Popen(["sbx", "exec", "two", "sh", "-c", "(python3 -c \"import socket; s = socket.create_server(('', 7788)); open('/tmp/up', 'w'); s.accept()[0].recv(9)\" &); while ! [ -e /tmp/up ]; do sleep .1; done"]).wait()
    for _ in range(600): # the first one may still be on its way
        if state("one") == "running": break
        time.sleep(.1)
    c = socket.create_connection(("127.0.0.1", next(r["host_port"] for r in json.loads(sbx("ports", "two", "--json")) if r["sandbox_port"] == 7788))); time.sleep(4.5); need([state(n) for n in ("one", "two")] == ["running"] * 2, "asleep too early"); c.close(); need(long.wait(30) == 0); time.sleep(4); need([state(n) for n in ("one", "two")] == ["stopped"] * 2, "it does not go to sleep"); need(sh("one", "echo awake") == "awake\n")

def service(*a):
    p = subprocess.Popen(["/lib/fridolin-os/buckets", "-folder", F, *a], stdout=open("/tmp/buckets.log", "a"), stderr=subprocess.STDOUT, env=dict(os.environ, SSL_CERT_FILE="/tmp/srv.pem"))
    for _ in range(200):
        if os.path.exists(F + "/socket") and subprocess.run(["sbx", "version"], capture_output=True).returncode == 0: return p
        time.sleep(.05)
    raise AssertionError("the service does not start")
def keeper(n):
    pid = [l.split()[0] for l in subprocess.run(["ps", "-eo", "pid,args"], capture_output=True, text=True).stdout.split("\n") if f"/buckets/{n}/disk" in l]; need(len(pid) == 1, pid); return int(pid[0])
def state(n): return next(r["status"] for r in json.loads(sbx("ls", "--json")) if r["name"] == n)
subprocess.run("openssl req -x509 -newkey rsa:2048 -nodes -keyout /tmp/k.pem -out /tmp/c.pem -days 30 -subj /CN=localhost -addext subjectAltName=DNS:localhost 2>/dev/null && cat /tmp/k.pem /tmp/c.pem > /tmp/srv.pem; echo 127.0.0.1 this-machine.test >> /etc/hosts; echo 10.9.8.7 a.local-net.test >> /etc/hosts", shell=True, check=True)
D = service(); bad = 0; took = {}
for f in TESTS:
    if len(sys.argv) > 1 and f.__name__ not in sys.argv[1:]: continue
    t = time.monotonic()
    try: f(); took[f.__name__] = time.monotonic() - t; print(f"ok   {f.__name__:32} {took[f.__name__] * 1000:6.0f} ms", flush=True)
    except BaseException as e:
        bad += 1; print("FAIL", f.__name__, type(e).__name__, str(e)[:1500], flush=True); print(open("/tmp/buckets.log").read()[-1500:]); [print(n, open(f"{F}/{n}/log").read()[-1200:]) for n in ("one", "two") if os.path.exists(f"{F}/{n}/log")]; break
D.terminate(); D.wait(60)
print("SBX FAIL" if bad else "SBX PASS", f"{time.monotonic() - T0:.0f} s, longest " + ", ".join(f"{n} {t:.0f} s" for n, t in sorted(took.items(), key=lambda x: -x[1])[:3])); sys.exit(bool(bad))
