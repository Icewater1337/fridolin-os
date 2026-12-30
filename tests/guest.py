#!/usr/bin/python3
"""A PC in a machine of ours, with an ordinary Linux in it: Debian's kernel and Intel's
driver, which know nothing of us. They notice what a guest of our own would never notice.

    guest.py            from outside: `make guest-check` calls it
    guest.py inside     in the system"""
import hashlib, http.server, os, re, subprocess, sys, threading, time, urllib.request

BIG = bytes(range(251)) * 120_000  # 30 MB
SUM = hashlib.sha256(BIG).hexdigest()


class Far(http.server.BaseHTTPRequestHandler):
    def answer(self, b):
        self.send_response(200)
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_GET(self):
        self.answer(BIG)

    def do_POST(self):
        self.answer(hashlib.sha256(self.rfile.read(int(self.headers["Content-Length"]))).hexdigest().encode())

    def log_message(self, *a):
        pass


def outside():
    for port in 18996, 18997:
        threading.Thread(target=http.server.ThreadingHTTPServer(("127.0.0.1", port), Far).serve_forever, daemon=True).start()
    with open("out/guest/data.disk", "wb") as f:
        f.truncate(4 << 30)
    p = subprocess.run(["out/vm", "-arch", "amd64", "-machines", "-mem", "3G", "-cpus", "2", "-net", "user", "-up", "-time", "400",
                        "-disk", "out/guest/data.disk", "-disk", "out/guest/guest.disk", "-job", "python3 /tests/guest.py inside"])
    sys.exit(p.returncode)


def pc(*a):
    p = subprocess.run(["pc", *a], capture_output=True, text=True, errors="replace")
    return p.stdout + p.stderr


def inside():
    os.makedirs("/data/pc/files", mode=0o700, exist_ok=True)
    subprocess.Popen(["/usr/lib/fridolin-os/pcs"], stdout=open("/tmp/pcs.log", "w"), stderr=subprocess.STDOUT)
    time.sleep(2)
    print(pc("new", "guest", "--memory", "1G", "--cpus", "2", "--disk", "1G", "--allow", "10.0.2.2:18996", "--publish", "8000", "--publish", "8001"))
    subprocess.run("dd if=/dev/vdb of=/data/pc/machines/guest/disk bs=1M conv=notrunc,sparse status=none", shell=True, check=True)
    print(pc("start", "guest"))
    began, seen, bad = time.time(), 0, []
    want = {"address": "10.77.0.15", "internet": "Microsoft Connect Test", "tls": "200", "names": "Microsoft Connect Test", "down": SUM + " -", "up": SUM, "lost": "0 0 0 0", "counted": "", "serves": "", "off": ""}
    while want and time.time() < began + 300:
        for what, how in re.findall(r"GUEST (\w+) ?(.*)", pc("log", "guest"))[seen:]:
            seen += 1
            if what == "speed":
                s = [int(float(x)) // 1_000_000 for x in how.split()]
                print(f"     down {max(s[::2])} MB/s, up {max(s[1::2])} MB/s")
                continue
            if what == "clock":
                continue
            good = want.pop(what, None) == " ".join(how.split())
            print(f"{'ok  ' if good else 'BAD '} {time.time() - began:4.0f} s  {what} {how}", flush=True)
            bad += [] if good else [what]
            if what == "serves":
                got = urllib.request.urlopen("http://127.0.0.1:8000/big", timeout=100).read()
                print("ok  " if got == BIG else "BAD ", "from outside", len(got), flush=True)
                bad += [] if got == BIG else ["from outside"]
                subprocess.run("echo > /dev/tcp/127.0.0.1/8001", shell=True, executable="/bin/bash")
        time.sleep(0.5)
    for _ in range(40):
        if " off " in pc("ls"):
            break
        time.sleep(0.5)
    else:
        bad.append("it is not off")
    pc("start", "guest")
    for _ in range(120):
        clocks = re.findall(r"GUEST clock (\d+)", pc("log", "guest"))
        if len(clocks) > 1:
            break
        time.sleep(0.5)
    ahead = [int(c) - time.time() for c in clocks]
    good = len(ahead) == 2 and -400 < ahead[0] < 5 and 7100 < ahead[1] < 7205
    print("ok  " if good else "BAD ", "its clock is what it was set to, after the next start:", *(round(a) for a in ahead))
    bad += [] if good else ["clock"]
    pc("stop", "--force", "guest")
    told = "to reach tcp 10.0.2.2:18997, which is not allowed" in pc("log", "guest")
    print("ok  " if told else "BAD ", "what it may not do is in its log")
    bad += [] if told else ["the log"]
    told = "it has switched itself off" in pc("log", "guest")
    print("ok  " if told else "BAD ", "and that it switched itself off")
    bad += [] if told else ["the log, at the end"]
    if bad or want:
        print(pc("log", "guest")[-5000:], open("/tmp/pcs.log").read()[-2000:])
        sys.exit(f"GUEST FAIL {bad} {list(want)}")
    print(f"GUEST PASS, {time.time() - began:.0f} s")


inside() if sys.argv[1:] == ["inside"] else outside()
