#!/usr/bin/python3
# From the stick to the disk and through updates, as a person does it: types at the
# console of a machine that starts with firmware. Runs outside of it.
# usage: install.py arch stick|bad|cuts|whole [virtio|nvme] [512|4096]
#   stick  install from a stick, update twice, install again and keep the data
#   bad    updates that do not work, each in its own way
#   cuts   the power goes in the middle of updates
#   whole  the same as stick, shorter, with fridolin and all: needs "make system"
import functools, http.server, os, pty, random, re, select, signal, subprocess, sys, threading, time
os.chdir(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
arch, part, kind, sector = sys.argv[1:] + ["nvme", "512"][len(sys.argv) - 3:]
out = f"out/check-{arch}/{part}-{kind}-{sector}"
os.makedirs(out, exist_ok=True)
began = time.time()
def run(*a): return subprocess.run(a, check=True, capture_output=True, text=True).stdout
def path(n): return f"{out}/{n}"

# Versions of a small system: out of one breaks, and nothing runs in another.
if not os.path.exists(path("key")): open(path("key.pub"), "w").write(run("out/mkimage", "-newkey", "-o", path("key")))
key = open(path("key.pub")).read().strip()
small, memory = (f"out/small-{arch}.img", "2G") if part != "whole" else (f"out/system-{arch}.img", "6G")
def make(v, options="", pack=True, made=None):
    run("out/mkimage", "-system", f"out/kernel-{arch}", "-version", v, "-made", str(made or int(v[1:])), "-options", f"init=/sbin/init well=3 again=1 {options} {os.environ.get('MORE', '')}".strip(), "-o", path(v), small)
    if pack: run("out/mkimage", "-update", path("key"), "-o", path(v + ".update"), path(v))
def installed(v): run("out/mkimage", "-disk", f"out/loader-{arch}.efi", "-size", "3", "-sector", sector, "-o", disk, path(v))
disk = path("disk")

class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass
class Web(http.server.ThreadingHTTPServer):
    def handle_error(self, *_):
        """A pulled plug ends connections, that is nothing to report. A report while Python ends would make it crash."""


web = Web(("127.0.0.1", 0), functools.partial(Quiet, directory=out))
threading.Thread(target=web.serve_forever, daemon=True).start()
url = f"http://10.0.2.2:{web.server_port}/"

log = open(path("log"), "w")
class Machine:
    def __init__(self, *more):
        self.seen = ""
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.execv("out/vm", ["out/vm", "-arch", arch, "-uefi", "-mem", memory, "-net", "user", "-disk", disk, "-sector", sector, *(["-nvme"] if kind == "nvme" else []), *more])
    def pump(self, t):
        if not select.select([self.fd], [], [], t)[0]: return True
        try: b = os.read(self.fd, 65536)
        except OSError: b = b""
        s = re.sub(r"\x1b\[[?0-9;]*[a-zA-Z]", "", b.decode("utf-8", "replace")).replace("\r", "")
        log.write(s); log.flush(); self.seen += s
        return b != b""
    def expect(self, what, limit=40):
        end = time.time() + limit
        while not (m := re.search(what, self.seen)):
            if time.time() > end or not self.pump(0.2) and not re.search(what, self.seen):
                print(f"INSTALL FAIL: no {what!r}. The end of what was said:\n" + self.seen[-3000:]); self.kill(); sys.exit(1)
        self.seen = self.seen[m.end():]
        print(f"ok   {time.time() - began:4.0f} s  {m.group(0).strip()[:100]}", flush=True)
        return m
    def type(self, s):
        time.sleep(0.3)
        for c in s + "\r": os.write(self.fd, c.encode()); time.sleep(0.004)
    def sh(self, command, what, limit=60):
        self.type(command + "; echo end-$((40+2))"); m = self.expect(what, limit); self.expect("end-42"); return m
    def open(self, word): self.expect("Password: "); self.type(word)
    def prompt(self): self.expect(r"fridolin:~# ", 120)
    def expect_well(self): self.sh("until sys | grep '^system: .*, works'; do sleep 0.3; done", ", works\n")
    def kill(self):
        subprocess.run(["pkill", "-KILL", "-P", str(self.pid)]); os.kill(self.pid, signal.SIGKILL); self.wait()
    def wait(self, limit=60):
        end = time.time() + limit
        while self.pump(0.2) and time.time() < end: pass
        os.close(self.fd); os.waitpid(self.pid, 0)

def need(ok, what):
    if not ok: print("INSTALL FAIL:", what); sys.exit(1)
def everything(): log.flush(); return open(path("log")).read()
def state(): # the partition with what is known about the two versions
    with open(disk, "rb") as f: f.seek(273 << 20); return f.read(1 << 20)

if part == "stick":
    word = "correct horse"; mark = "%016x" % random.getrandbits(64)
    make("v1", pack=False); make("v2"); make("v3")
    run("out/mkimage", "-stick", f"out/loader-{arch}.efi", "-o", path("stick"), path("v1"))
    b = bytearray(open(path("v2.update"), "rb").read()); b[len(b) // 2] ^= 1; open(path("damaged.update"), "wb").write(b)
    with open(disk, "wb") as f: f.truncate(3 << 30)
    # The stick, and an empty disk.
    m = Machine("-stick", path("stick"))
    m.expect("fridolin-os v1, from a stick\n"); m.expect("only look at it"); m.type("1")
    m.expect(r"  1  \w+, 3 GB\. On it: nothing that is known here"); m.type("1")
    m.expect("write ERASE"); m.type("erase"); m.expect("Not installed: it was not confirmed")
    m.expect("only look at it"); m.type("4"); m.expect("us, uk, de, ch"); m.type("fr"); m.expect("none of them"); m.type("4"); m.expect("Which one"); m.type("de"); m.expect("layout, now de"); m.type("2"); m.prompt(); m.sh("ls /data /dev/ours | wc -l; mount | grep -c ' /data '", "\n0\n"); m.type("exit")
    m.expect("only look at it"); m.type("1"); m.expect("On which"); m.type("1"); m.expect("write ERASE"); m.type("ERASE")
    m.expect("  2  do not"); m.type("1"); m.expect("The new password"); m.type("short"); m.expect("too short"); m.expect("The new password"); m.type(word); m.expect("once more"); m.type(word + "x"); m.expect("not the same"); m.expect("The new password"); m.type(word); m.expect("once more"); m.type(word)
    m.expect("version v1: 100 %"); m.expect("The system is installed"); m.type(""); m.wait()

    # From the disk now.
    # Nobody types the password, and the power goes: that does not speak against the system.
    for n in range(4): m = Machine("-again"); m.expect("Password: "); m.kill()
    m = Machine("-again")
    m.expect("Password: "); need("has not come up" not in everything(), "starts without a password count"); [(time.sleep(0.3), os.write(m.fd, b"\x04"), m.expect("Password: ")) for _ in range(3)]
    m.type("wrong " + word); m.expect("That is not it"); m.open(word); m.prompt(); m.sh("sys", r"system: v1 in slot a\b(?s:.*)data: on the disk \S+5, encrypted\n")
    m.type("sys password"); m.expect("up to now"); m.type("nothing"); m.expect("that is not the password"); m.type("sys password"); m.expect("up to now"); m.type(word); word = "ein anderes Wort"; m.expect("The new"); m.type(word); m.expect("once more"); m.type(word); m.prompt(); m.sh("sys keys; sys keys fr; sys keys ch", "de, of us, (?s:.*)there are the layouts"); m.sh("cat /proc/cmdline", "slot=a disk=[0-9a-f]{32}")
    m.sh("echo precious " + mark + " > /data/root/x; mkdir -p /data/system; for i in 1 2 3; do sys update " + url + "v2.update later; echo $? again; done", "knows no key(?s:.*)1 again")
    m.sh(f"echo {key} > /data/system/update-keys; sys update {url}nothing", "404")
    m.sh(f"sys update {url}damaged.update; echo status $?", r"sys: (?s:.*)status 1")
    m.sh(f"sys update {url}v2; echo status $?", r"not signed\n(?s:.*)status 1")
    m.sh("sys", "system: v1 in slot a")
    m.type(f"sys update {url}v2.update"); m.expect("version v2 is on trial"); m.expect("a new version is on trial"); m.open(word); m.prompt()
    m.expect("the new version works"); m.sh("sys; cat x", r"system: v2 in slot b\b(?s:.*)precious")
    m.type(f"sys update {url}v3.update"); m.expect("a new version is on trial"); m.open(word); m.prompt(); m.expect("the new version works"); m.sh("sys; cat x", r"system: v3 in slot a\b(?s:.*)precious")
    # The version before stays where it is, whatever is wrong with an update.
    m.sh(f"sys update {url}v2.update; echo status $?", r"older than what runs(?s:.*)status 1"); m.sh(f"sys update {url}damaged.update; echo status $?", r"sys: (?s:.*)status 1"); m.sh("head -c 7 /dev/ours/system-b; echo; ls /data/system", "FOSSYS1\nupdate-keys\n")
    m.type("sys off"); m.expect(r"power off \(0\)"); m.wait()
    # The stick again: the system new, the data still there.
    m = Machine("-stick", path("stick"))
    m.expect("only look at it"); m.type("1"); m.expect(r"On it: fridolin loader(?s:.*)data"); m.type("1"); m.expect("on this disk already"); m.type("1")
    m.expect("The system is installed"); m.type(""); m.wait()
    m = Machine("-again"); m.open(word); m.prompt(); m.sh("sys; sys keys; cat x", r"system: v1 in slot a\b(?s:.*)ch, of us(?s:.*)precious " + mark)
    m.type("sys off"); m.expect(r"power off \(0\)"); m.wait()
    with open(disk, "rb") as f:
        while b := f.read(1 << 24):
            # The blocks of its file system are not there, nor what is in the files.
            if mark.encode() in b or any(b[i:i + 4] == b"FNOD" for i in range(0, len(b), 4096)): sys.exit("INSTALL FAIL: the data can be read on the disk")
    if word in everything() or "correct horse" in everything(): sys.exit("INSTALL FAIL: a password was shown")
    # And everything erased: nothing of before is left to start with.
    m = Machine("-again", "-append", "leftover=1"); m.open(word); m.prompt(); m.sh("cat /proc/cmdline", "leftover=1"); m.type("sys off"); m.expect(r"power off \(0\)"); m.wait(); need(b"leftover" in state(), "the test looks at the wrong place")
    m = Machine("-stick", path("stick")); m.expect("only look at it"); m.type("1"); m.expect("On which"); m.type("1"); m.expect("on this disk already"); m.type("2"); m.expect("write ERASE"); m.type("ERASE"); m.expect("  2  do not"); m.type("2")
    m.expect("The system is installed"); m.type(""); m.wait(); need(b"leftover" not in state(), "options of before are still there")
    m = Machine("-again"); m.expect("the data is not encrypted"); m.prompt(); m.sh("head -c 7 /dev/ours/system-b | od -An -c; ls /data/root", r"\\0 +\\0"); m.type("sys off"); m.expect(r"power off \(0\)"); m.wait()
elif part == "whole":
    make("v1", pack=False); make("v2"); run("out/mkimage", "-stick", f"out/loader-{arch}.efi", "-o", path("stick"), path("v1"))
    with open(disk, "wb") as f: f.truncate(16 << 30)
    m = Machine("-stick", path("stick")); word = "correct horse"
    m.expect("only look at it", 120); m.type("1"); m.expect("On which"); m.type("1"); m.expect("write ERASE"); m.type("ERASE"); m.expect("  2  do not"); m.type("1")
    m.expect("The new password"); m.type(word); m.expect("once more"); m.type(word); m.expect("The system is installed", 200); m.type(""); m.wait()
    def works(v):
        m.open(word); m.prompt(); m.expect("the new version works|fridolin:~# ") if v == "v2" else None
        m.sh("until python3 -c 'import urllib.request as u; print(\"dashboard\", u.urlopen(\"http://127.0.0.1:18765/\").status)' 2>/dev/null; do sleep 0.3; done", "dashboard 200", 90)
        m.expect_well(); m.sh("sys; free -m; df -h /data", rf"system: {v} in slot [ab], works(?s:.*)fridolin +runs since(?s:.*)Mem.*\n")
    m = Machine("-again"); works("v1"); m.sh(f"mkdir -p /data/system; echo {key} > /data/system/update-keys; echo kept > x", "")
    m.type(f"sys update {url}v2.update"); m.expect("version v2 is on trial", 200); m.expect("a new version is on trial"); works("v2"); m.sh("cat x", "kept")
    m.type("sys off"); m.expect(r"power off \(0\)"); m.wait()
elif part == "bad":
    make("v2", pack=False); make("v3", "panic=2"); make("v4", "broken trial=6"); installed("v2")
    m = Machine("-again"); m.prompt()
    m.sh(f"mkdir -p /data/system; echo {key} > /data/system/update-keys; cd /data/root; echo precious > x; sys", "system: v2 in slot a"); m.expect_well()
    # One that breaks: twice, and then it is the old one again.
    m.type(f"sys update {url}v3.update")
    for i in range(2): m.expect("a new version is on trial"); m.expect("system v3"); m.expect("PANIC"); m.expect("this is kept on the disk")
    m.expect("back to the one before"); m.expect("the kernel broke before this start"); m.prompt()
    m.sh("sys", "system: v2 in slot a"); m.sh("sys log crash", "found at (?s:.*)PANIC(?s:.*)asked for")
    m.expect_well()

    # One in which a service does not run: it notices that itself.
    m.sh("mkdir -p /data/system/services; printf 'run /bin/sh -c \"! grep -q broken /proc/cmdline && exec sleep 100000\"\\n' > /data/system/services/works; sys load; sleep 1; sys", "works +runs since")
    m.type(f"sys update {url}v4.update"); m.expect("system v4"); m.expect("does not work here: works does not run. Back"); m.expect("system v2"); m.expect("the version in slot b did not work")
    m.prompt(); m.sh("sys", r"system: v2 in slot a\b(?s:.*)works +runs since")
    m.type("sys off"); m.expect(r"power off \(0\)"); m.wait()
    # The table of partitions at the beginning is damaged; there is another one at the end.
    with open(disk, "r+b") as f: f.seek(int(sector) + 60); f.write(b"garbage")
    m = Machine("-again"); m.prompt(); m.sh("sys; cat x", r"system: v2 in slot a"); m.type("sys off"); m.expect(r"power off \(0\)"); m.wait()
elif part == "cuts":
    make("v2", made=7); make("v5", made=7); installed("v2")
    # In the middle of an update, again and again. What starts then is whole: the kernel
    # looks at every page, and all files are read.
    r, came = random.Random(), {}
    for n in range(5):
        m = Machine("-again")
        v = m.expect(r"system (v\d)\n").group(1); m.prompt()
        if n == 0: m.sh(f"mkdir -p /data/system; echo {key} > /data/system/update-keys; echo precious > /data/root/x; cd /data/root; sync", "end")
        m.expect_well()
        m.sh("sys; cat x; find / -xdev -type f | xargs cat | wc -c", r"system: " + v + r" in slot \w\b(?s:.*)precious\n\d{8,}")
        came[v] = came.get(v, 0) + 1
        other = "v5" if v == "v2" else "v2"; m.type(f"sys update {url}{other}.update")
        # While it is written, twice, the moment it is on trial, and while it starts.
        if n == 2: m.expect("is on trial from the next")
        if n == 3: m.expect(f"system {other}")
        end = time.time() + r.uniform(*[(0.5, 9), (0.5, 9), (0, 0.5), (0, 3), (0, 0)][n])
        while time.time() < end: m.pump(0.05)
        m.kill()
    print("after a cut:", came)
    if len(came) != 2: sys.exit("INSTALL FAIL: always the same version")
print(f"INSTALL PASS: {part} on {kind} with sectors of {sector}, {time.time() - began:.0f} s")
