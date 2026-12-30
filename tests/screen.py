#!/usr/bin/python3
# A computer without a serial line: types on its USB keyboard, which is behind a hub,
# and reads its screen, by comparing the picture with the font. Runs outside.
# usage: screen.py arch
import atexit, os, re, signal, socket, subprocess, sys, time
os.chdir(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
arch = sys.argv[1]; out = f"out/check-{arch}/screen"; os.makedirs(out, exist_ok=True)
began = time.time()
subprocess.run(["out/mkimage", "-system", f"out/kernel-{arch}", "-version", "seen", "-options", "init=/sbin/init", "-o", f"{out}/system", f"out/small-{arch}.img"], check=True)
subprocess.run(["out/mkimage", "-disk", f"out/loader-{arch}.efi", "-size", "3", "-o", f"{out}/disk", f"{out}/system"], check=True)

# The font: rows of dots of each character.
font, l = {(0,) * 16: " "}, open("kernel/src/font.txt").read().split("\n")
for i in range(0, len(l) - 1, 14):
    for k, c in enumerate(l[i][::7]):
        font[(0, 0) + tuple(sum(64 >> x for x in range(6) if l[i + 1 + y][7 * k + x:][:1] == "#") for y in range(13)) + (0,)] = c
seen = os.path.abspath(f"{out}/seen.ppm"); where = os.path.abspath(f"{out}/monitor")
vm = subprocess.Popen(["out/vm", "-arch", arch, "-uefi", "-nvme", "-mem", "2G", "-disk", f"{out}/disk", "-screen", "-keys", "-append", "keys=us", "-monitor", f"unix:{where},server,nowait", "-time", "75"],
                      stdin=subprocess.PIPE, stdout=open(f"{out}/log", "w"), stderr=subprocess.STDOUT)
atexit.register(lambda: vm.poll() is None and vm.send_signal(signal.SIGTERM))
for _ in range(100):
    time.sleep(0.1)
    try: s = socket.socket(socket.AF_UNIX); s.connect(where); break
    except OSError: pass
def order(what, tail=b"(qemu) "):
    s.sendall(what.encode() + b"\n"); b = b""
    while not b.endswith(tail): b += s.recv(65536)
s.settimeout(20); b = b""
while not b.endswith(b"(qemu) "): b += s.recv(4096)
def look():
    order("screendump " + seen)
    b = open(seen, "rb").read(); m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", b)
    w, h = int(m[1]), int(m[2]); b = b[m.end():]; text = []
    for y in range(h // 16):
        lines = [b[3 * w * (y * 16 + j):3 * w * (y * 16 + j + 1)] for j in range(16)]
        if not any(map(any, lines)): text.append(""); continue
        row = ""
        for x in range(w // 8):
            cell = [r[24 * x:24 * x + 24] for r in lines]; back = cell[0][:3]
            row += font.get(tuple(0 if r == back * 8 else sum(128 >> i for i in range(8) if r[3 * i:3 * i + 3] != back) for r in cell), "?")
        text.append(row.rstrip())
    return "\n" + "\n".join(text) + "\n"
def fail(why): print("SCREEN FAIL", why, "\n" + (look() if vm.poll() is None else "the machine is off")); sys.exit(1)
def expect(what, limit=15):
    end = time.time() + limit
    while time.time() < end:
        if re.search(what, look()): print(f"ok {time.time() - began:4.0f} s  {what}", flush=True); return
        time.sleep(0.2)
    fail(f"no {what!r}")
names = {" ": "spc", "\n": "ret", "-": "minus", "=": "equal", "/": "slash", ".": "dot", ",": "comma", ";": "semicolon", "'": "apostrophe", "`": "grave_accent", "\\": "backslash", "[": "bracket_left", "]": "bracket_right"}
names |= dict(zip("!@#$%^&*()_+{}|:\"<>?~", ["shift-" + k for k in "1 2 3 4 5 6 7 8 9 0 minus equal bracket_left bracket_right backslash semicolon apostrophe comma dot slash grave_accent".split()]))
def key(k): order(f"sendkey {k} 15"); time.sleep(0.03)
def type(t):
    for c in t: key(names.get(c, "shift-" + c.lower() if c.isupper() else c))

expect(r"fridolin:~#"); expect("a keyboard is there")
signs = "Az09 !@#$%^&*()_+-=[]{}|;:\",.<>/?\\"; type(f"clear; stty size; echo '{signs}'\n"); expect(re.escape("\n50 160\n" + signs + "\n"))
# The arrow keys, home, delete; what a key that stays down does; control and a letter.
type("echo bc"); key("left"); key("left"); type("a"); key("home"); key("delete"); key("delete"); type("ec"); key("end"); type("\n"); expect(r"\nabc\n")
type("echo "); order("sendkey x 1500"); time.sleep(2); type("\n"); expect(r"\nx{12,60}\n")
type("sleep 1000\n"); time.sleep(0.5); key("ctrl-c"); type("echo rc=$?\n"); expect("rc=130")
key("up"); key("up"); key("ctrl-u"); key("caps_lock"); type("echo"); key("caps_lock"); expect("# ECHO"); key("ctrl-u")
# Another layout: y and z, a sign with the right alt key, one that waits for its letter.
type("clear; echo ch > /dev/keys\n"); type("echo "); [key(k) for k in ["y", "z", "alt_r-bracket_left", "bracket_left", "equal", "o", "shift-7", "ret"]]; expect(r"\nzy\[\?\?/")
if "zy[üô/" not in open(f"{out}/log").read(): fail("the letters are not the right ones")
# Out and in again: by itself, and with the hub.
order("device_del keyboard"); time.sleep(1); order("device_add usb-kbd,port=1.3,id=again"); time.sleep(2)
type("echo us "); key("shift-less"); type(" "); key("shift-7"); type("dev"); key("shift-7"); type("kezs\nclear\necho back\n"); expect(r"\nback\n")
order("device_del hub"); time.sleep(1); order("device_add usb-kbd,port=2,id=direct"); time.sleep(2); type("clear; echo without a hub\n"); expect(r"\nwithout a hub\n")
# A program that fills the screen, and what was there before it.
type("less /etc/passwd\n"); expect(r"(?s)root:x:0.*\(END\)"); type("q"); expect(r"\nwithout a hub\n")
type("sys off\n"); vm.wait(30)
print(f"SCREEN PASS, {time.time() - began:.0f} s")
