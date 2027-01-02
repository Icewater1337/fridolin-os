# What the tests with several machines share (node.py, move.py): a Tailscale network of
# our own on the computer (tests/tailnet), the fake AI, and machines that are switched
# on, stand still and lose their plug. Nothing of it goes to anybody outside.
import http.client, http.server, os, re, signal, socket, subprocess, sys, threading, time, traceback
os.chdir(os.path.dirname(os.path.abspath(__file__)) + "/..")
NAME = os.path.basename(sys.argv[0])[:-3]; arch = sys.argv[1]; slow = 1 if arch == "arm64" else 6 # emulated on the Mac
folder = os.environ.get("FOLDER", f"out/{NAME}-{arch}"); image = os.environ.get("IMAGE", f"out/system-{arch}.img"); os.makedirs(folder, exist_ok=True)
helpers = []; machines = {}

def helper(*command):
    p = subprocess.Popen(command, stdout=subprocess.PIPE, text=True); helpers.append(p); port = p.stdout.readline().strip()
    threading.Thread(target=lambda: [0 for _ in p.stdout], daemon=True).start(); return port
ai = helper(sys.executable, "tests/claude-run/mock.py", "0"); net = helper("out/tailnet-for-tests")
SETTINGS = f"TS_CONTROL_URL=http://10.0.2.2:{net} ANTHROPIC_BASE_URL=http://10.0.2.2:{ai} CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1".split()
NOBODY = "acme-v02.api.letsencrypt.org api.anthropic.com platform.claude.com console.anthropic.com claude.ai statsig.anthropic.com"
ALONE = f"echo 127.0.0.1 {NOBODY} >>/etc/hosts"

def end(why=""):
    for m in machines.values(): m.plug()
    for p in helpers: p.kill()
    if why:
        for m in machines.values(): print(f"--- {m.name}\n" + "\n".join(l[:300] for l in m.said[-40:]))
        print(NAME.upper(), "FAIL", why)
    sys.stdout.flush(); os._exit(bool(why))
signal.signal(signal.SIGTERM, lambda *_: end("stopped"))
def broken(kind, e, where): traceback.print_exception(kind, e, where); end(repr(e)) # no machine stays behind
sys.excepthook = broken

# A machine gets its job on the kernel's command line, which is short. A long one it fetches.
jobs = {}
class Jobs(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_): pass
    def do_GET(self): b = jobs[self.path[1:]].encode(); self.send_response(200); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
shelf = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Jobs); threading.Thread(target=shelf.serve_forever, daemon=True).start()

class Said:
    "something that talks, line by line"
    def begin(self, name, command, new):
        self.name = name; self.said = []; self.began = time.time(); machines[name] = self; self.log = open(f"{folder}/{name}.log", "w" if new else "a")
        self.p = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True)
        self.reader = threading.Thread(target=self.listen, daemon=True); self.reader.start()
    def listen(self):
        for l in self.p.stdout:
            l = l.decode(errors="replace").rstrip(); self.said.append(l); self.log.write(l + "\n"); self.log.flush()
            # Somebody opens the link and signs in.
            for link in re.findall(r"http://10\.0\.2\.2:\d+(/auth/\S+)", l):
                c = http.client.HTTPConnection("127.0.0.1", int(net), timeout=10); c.request("GET", "/yes" + link); c.getresponse().read()
        self.said.append(f"(the machine has ended: {self.p.wait()})"); self.log.write(self.said[-1] + "\n"); self.log.flush()
    def wait_for(self, pattern, most=60, since=0):
        stop = time.time() + most * slow; n = since
        while time.time() < stop and (self.p.poll() is None or n < len(self.said)):
            while n < len(self.said):
                if m := re.search(pattern, self.said[n]): return m
                n += 1
            time.sleep(.02)
        end(f"{self.name} never said {pattern}")
    def plug(self):
        "pulls it: no goodbye"
        try: os.killpg(self.p.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError): pass
        self.p.wait(); self.reader.join(10)

class Machine(Said):
    def __init__(self, name, job, card="user", new=False, more=(), memory="3G"):
        disk = f"{folder}/{name}.disk"
        if new:
            with open(disk, "wb") as f: f.truncate(4 << 30)
        if len(job) > 1200: jobs[name] = job; job = f"until curl -fs -o /tmp/job http://10.0.2.2:{shelf.server_address[1]}/{name}; do sleep .1; done; . /tmp/job"
        self.begin(name, ["out/vm", "-arch", arch, "-mem", memory, "-image", image, "-net", card, "-disk", disk, "-monitor", f"unix:{folder}/{name}.monitor,server,nowait", "-up", *more, "-job", job], new)
    def stand_still(self, seconds):
        "what happens to it when its computer sleeps"
        with socket.socket(socket.AF_UNIX) as m: m.connect(f"{folder}/{self.name}.monitor"); m.sendall(b"stop\n"); time.sleep(seconds); m.sendall(b"cont\n"); time.sleep(.5)

def free_port():
    with socket.socket() as f: f.bind(("127.0.0.1", 0)); return f.getsockname()[1]
def until(what, f, most=60):
    t = time.time()
    while time.time() < t + most * slow:
        if v := f(): return v, time.time() - t
        time.sleep(.05)
    end(what() if callable(what) else what)
def expect(ok, what):
    print("ok   " if ok else "WRONG", what, flush=True)
    if not ok: end(what)
