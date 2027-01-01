#!/usr/bin/python3
"""A PC in a machine of ours, day by day: not Windows but our own system is in it, which
starts from its disk with firmware, as on a real PC, and uses its disk, screen and
keyboard. Then the page with its screen, and what its keeper can reach.

    pc.py ARCH      from outside: makes the guest's disk and starts the system
    pc.py inside    in there
    pc.py ARCH off  the whole system is switched off while the PC runs, and started again:
                    "off" and "after" in there. Here the system's own service keeps the PC"""
import base64, http.client, json, os, re, socket, struct, subprocess, sys, threading, time, zlib

began = time.time()
heard = "/tmp/pcs.log"  # what the service says


def ok(what, good=True, *more):
    print(f"{'ok  ' if good else 'BAD '} {time.time() - began:4.0f} s  {what}", *more, flush=True)
    if not good:
        b = subprocess.run(["pc", "picture", "own"], capture_output=True).stdout
        print("PICTURE", base64.b64encode(b).decode())
        print(pc("log", "own").stdout[-3000:], open(heard).read()[-2000:])
        sys.exit("PC FAIL " + what)


def pc(*a):
    return subprocess.run(["pc", *a], capture_output=True, text=True, errors="replace")


def good(*a):
    p = pc(*a)
    ok("pc " + " ".join(a)[:60], p.returncode == 0, p.stderr.strip())
    return p.stdout


def until(what, limit=40):
    end = time.time() + limit
    while time.time() < end:
        if m := re.search(what, pc("log", "own").stdout[mark:]):
            return ok(m[0][:100])
        time.sleep(0.3)
    ok(f"no {what!r}", False)


def words(text):
    keys = {" ": "space", "/": "slash", ".": "period", "-": "minus", "\n": "enter", ">": "shift+period"}
    good("type", "own", *[keys.get(c, c) for c in text])


def ask(method, path, body=None, **head):
    c = http.client.HTTPConnection("127.0.0.1", 17779, timeout=20)
    c.request(method, path, body, {k.replace("_", "-"): v for k, v in head.items()})
    r = c.getresponse()
    return r.status, r.read()


def new():
    good("new", "own", "--memory", "1G", "--cpus", "2", "--disk", "4G", "--screen", "1024x768")
    subprocess.run("dd if=/dev/vdb of=/data/pc/machines/own/disk bs=1M conv=notrunc,sparse status=none", shell=True, check=True)
    good("start", "own")


def whole(text):
    """The service as the whole system has it, kept by the first program."""
    global mark, heard
    mark, heard = 0, "/data/system/log/pc.log"
    if "\npc:" not in open("/etc/passwd").read():
        open("/etc/passwd", "a").write("pc:x:10003:10003::/data/pc:/bin/false\n")
    os.makedirs("/data/system/services", exist_ok=True)
    open("/data/system/services/pc", "wb").write(base64.b64decode(text))
    subprocess.run(["sys", "load"], check=True)
    for _ in range(300):
        if pc("ls").returncode == 0:
            return
        time.sleep(0.2)
    sys.exit("PC FAIL no service")


def off():
    """Ends while the PC runs. The system goes off then."""
    whole(sys.argv[2])
    new()
    until("the data is not encrypted")
    until("fridolin")
    time.sleep(2)
    print("PC PASS")


def after():
    global mark
    whole(sys.argv[2])
    end = time.time() + 20
    while " on " not in pc("ls").stdout and time.time() < end:
        time.sleep(0.2)
    ok("it is on again by itself", " on " in pc("ls").stdout)
    said = open(heard).read()
    ok("it had switched itself off", "own is off (well)" in said and "plug" not in said, said[-600:])
    until("the power button was pressed", 1)
    mark = pc("log", "own").stdout.rindex("BdsDxe: starting")
    until("fridolin")
    print("PC PASS")


def inside():
    global mark
    mark = 0
    os.makedirs("/data/pc/files", mode=0o700, exist_ok=True)
    subprocess.run("chown -R 10003:10003 /data/pc", shell=True, check=True)  # the user "pc" of the whole system
    before = memory()
    service = subprocess.Popen(["/usr/lib/fridolin-os/pcs"], user=10003, group=10003, extra_groups=[], stdout=open(heard, "w"), stderr=subprocess.STDOUT)
    while pc("ls").returncode:
        time.sleep(0.1)
    ok("the service")
    # What makes no sense is refused with a word.
    for a in (["new", "../x"], ["new", "a", "--memory", "1"], ["new", "a", "--installer", "../../etc/passwd"], ["new", "a", "--allow", "x"], ["new", "a", "--publish", "0"],
              ["new", "a", "--screen", "1x1"], ["start", "nobody"], ["picture", "nobody"], ["rm"], ["what"]):
        p = pc(*a)
        ok("no: pc " + " ".join(a), p.returncode == 1 and len(p.stderr) > 8 and "panic" not in p.stderr)
    new()
    until("BdsDxe: starting")
    until("the data is not encrypted")
    until("fridolin")

    # What there is for whoever looks for a mistake.
    os.system("pkill -USR1 pc-machine")
    until("processor 1: ", 10)
    os.system("pkill -USR1 pc-machine")

    # Its keeper has nothing around it.
    keeper = subprocess.run("pgrep -o pc-machine", shell=True, capture_output=True, text=True).stdout.strip()
    status = open(f"/proc/{keeper}/status").read()
    ok("its keeper is no root", "Uid:\t10003" in status and re.search(r"CapEff:\s0+$", status, re.M), status)
    ok("and sees only itself", os.listdir(f"/proc/{keeper}/root") == ["pc-machine"], os.listdir(f"/proc/{keeper}/root"))
    ok("and no network", len(open(f"/proc/{keeper}/net/dev").read().split("\n")) <= 4, open(f"/proc/{keeper}/net/dev").read())

    # The page: only with a link, and only for itself.
    ok("nothing without a link", b"own" not in ask("GET", "/")[1].split(b"<script>")[0].split() and ask("GET", "/list")[0] == 403 and ask("GET", "/screen/own")[0] == 403)
    link = re.search(r"/login\?key=\S+", good("open"))[0]
    status, b = ask("GET", link)
    key = re.search(r"'pc', '([\w-]{32})'", b.decode())[1]
    ok("the link", status == 200)
    let_in = {"Authorization": "Bearer " + key}
    ok("works once", ask("GET", link)[0] == 403)
    # A browser would send a cookie to the PC's own ports too.
    ok("no cookie", ask("GET", "/list", Cookie="pc=" + key)[0] == 403)
    status, b = ask("GET", "/list", **let_in)
    ok("the list", status == 200 and [(p["name"], p["status"]) for p in json.loads(b)["pcs"]] == [("own", "on")], b.decode())
    here = "http://127.0.0.1:17779"
    ok("not for other pages", ask("POST", "/do", '["stop","own","--force"]', **let_in, Origin="http://example.com")[0] == 403 and ask("POST", "/do", '["stop","own","--force"]', **let_in)[0] == 403)
    ok("nor all commands", ask("POST", "/do", '["log","own"]', **let_in, Origin=here)[0] == 400)

    s = socket.create_connection(("127.0.0.1", 17779), 20)
    s.sendall(f"GET /screen/own HTTP/1.1\r\nHost: 127.0.0.1:17779\r\nOrigin: {here}\r\nSec-WebSocket-Protocol: pc, {key}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {base64.b64encode(bytes(16)).decode()}\r\n\r\n".encode())
    f = s.makefile("rb")
    ok("a socket", b" 101 " in f.readline())
    while f.readline() != b"\r\n":
        pass
    kind, n = f.read(2)
    n = struct.unpack(">H", f.read(2))[0] if n == 126 else struct.unpack(">Q", f.read(8))[0] if n == 127 else n
    b = f.read(n)
    w, h, tiles = struct.unpack("<HHH", b[:6])
    ok("its screen in the page", (w, h) == (1024, 768) and tiles > 0 and len(zlib.decompressobj(-15).decompress(b[6:])) > 1000, f"{tiles} pieces, {n} bytes")
    s.close()

    # Its keyboard, screen and disk.
    seen = subprocess.run(["pc", "picture", "own"], capture_output=True).stdout
    ok("a picture", seen[:8] == b"\x89PNG\r\n\x1a\n" and len(seen) > 2000, len(seen))
    words("sha256sum /dev/ours/system-a >x\n")
    words("cat x\n")
    until("[0-9a-f]{64} +/dev/ours/system-a", 150) # one and a half gigabytes
    ok("and the picture is another one", subprocess.run(["pc", "picture", "own"], capture_output=True).stdout != seen)
    words("sync\n")
    time.sleep(1)

    # The plug, and what is left.
    good("stop", "own", "--force")
    ok("it is off", " off " in pc("ls").stdout)
    mark = len(pc("log", "own").stdout)
    good("start", "own")
    until("the data is not encrypted")
    until("fridolin")
    time.sleep(1)
    words("cat x\n")
    until("[0-9a-f]{64} +/dev/ours/system-a")
    good("stop", "own")
    until("the power button was pressed", 1)
    ok("it has switched itself off", " off " in pc("ls").stdout)
    good("rm", "own")
    ok("nothing of it is left", os.listdir("/data/pc/machines") == [])
    time.sleep(1)
    now = memory()
    ok("nor in memory", now > before - 60, f"{before} MB free before, {now} MB after")
    service.terminate()
    ok("the service ends", service.wait(20) == 0)
    print("PC PASS")


def memory():
    subprocess.run("sync; echo 3 > /proc/sys/vm/drop_caches", shell=True, stderr=subprocess.DEVNULL)
    return int(re.search(r"MemAvailable:\s+(\d+)", open("/proc/meminfo").read())[1]) >> 10


def outside(arch, *parts):
    out = f"out/check-{arch}/pc" + "-off" * (len(parts) > 1)
    os.makedirs(out, exist_ok=True)
    run = lambda *a: subprocess.run(a, check=True)
    run("out/mkimage", "-system", f"out/kernel-{arch}", "-version", "v1", "-made", "1", "-options", "init=/sbin/init well=3 again=1", "-o", f"{out}/v1", f"out/small-{arch}.img")
    run("out/mkimage", "-disk", f"out/loader-{arch}.efi", "-size", "3", "-o", f"{out}/guest", f"{out}/v1")
    with open(f"{out}/data", "wb") as f:
        f.truncate(6 << 30)
    service = base64.b64encode(open("image/system/etc/system/services/pc", "rb").read()).decode()
    for part in parts:
        p = subprocess.Popen(["out/vm", "-arch", arch, "-machines", "-mem", "3G", "-cpus", "2", "-net", "user", "-time", "400", *["-up"] * (part != "inside"),
                            "-disk", f"{out}/data", "-disk", f"{out}/guest", "-job", f"python3 /tests/pc.py {part} {service}"], stdout=subprocess.PIPE, text=True, errors="replace")
        said, passed = "", 0
        for l in p.stdout:
            if l.startswith("PICTURE "):
                open(f"{out}/screen.png", "wb").write(base64.b64decode(l[8:]))
                continue
            print(l, end="", flush=True)
            said += l
            passed = passed or "PC PASS" in l and time.time()
        code = p.wait()
        if not passed or code:
            sys.exit(code or 1)
        if "not closed" in said:
            sys.exit("PC FAIL the disk is not closed")
        print(f"after that the system needed {time.time() - passed:.0f} s to go off", flush=True)


if __name__ == "__main__":
    if sys.argv[1] in ("inside", "off", "after"):
        {"inside": inside, "off": off, "after": after}[sys.argv[1]]()
    else:
        outside(sys.argv[1], *(("off", "after") if sys.argv[2:] == ["off"] else ("inside",)))
