#!/usr/bin/python3
# Uses the system as a person does: starts it on a terminal, types at its
# console, talks to Claude Code there. Runs outside the machine.
# usage: console.py arch
import codecs, fcntl, os, pty, re, select, struct, sys, termios, time
top = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
code = open(top + "/tests/claude-run/interactive.py").read()
exec(code[code.index("class Screen:"):code.index("screen = Screen()")])
disk = f"{top}/out/check-{sys.argv[1]}/console.disk"
with open(disk, "wb") as f: f.truncate(1 << 30)
pid, fd = pty.fork()
if pid == 0:
    os.chdir(top); time.sleep(0.3); os.execv("out/vm", ["out/vm", "-arch", sys.argv[1], "-mem", "2G", "-disk", disk])
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 110, 0, 0))
screen = Screen(); screen.resize(36, 110); decode = codecs.getincrementaldecoder("utf-8")("replace")
def pump(t):
    end = time.time() + t
    while time.time() < end:
        if select.select([fd], [], [], max(0, end - time.time()))[0]:
            try: screen.feed(decode.decode(os.read(fd, 65536)))
            except OSError: return
def expect(what, limit=60):
    end = time.time() + limit
    while time.time() < end:
        if re.search(what, screen.text()): print("ok  ", what, flush=True); return
        pump(0.1)
    print("FAIL", what, "\n--- the screen:\n" + screen.text().strip() + "\n---"); os.kill(pid, 9); sys.exit(1)
def keys(s, wait=0.5):
    for c in s: os.write(fd, c.encode()); pump(0.02)
    pump(wait)
expect(r"(?m)# ?$")
keys("stty size\r"); expect("36 110")
keys("sleep 100\r"); keys("\x03"); keys("echo rc=$?\r"); expect("rc=130")
keys("sleep 50\r"); keys("\x1a"); expect("Stopped"); keys("kill %1\r")
keys("cat /etc/hostn\t\r"); expect("(?m)^fridolin")
keys("clear; . /tests/claude-run/env.sh; cd /work; cp /tests/claude-run/known.json ~/.claude.json; echo ready-$((40+2))\r"); expect("ready-42")
keys("claude --dangerously-skip-permissions\r"); expect(r"\? for shortcuts|bypass permissions"); pump(1)
keys("try the tools"); expect(r"(?m)^\W*try the tools"); keys("\r"); expect(r"(?m)^\W*done\s*$"); pump(1)
keys("/exit"); keys("\r"); pump(1)
keys("clear; git log --oneline\r"); expect(r"(?m)^[0-9a-f]{7} .*x$")
# The system goes on without anybody at the console; "sys off" ends it.
keys("exit\r", 1.5); keys("clear; sys | head -1\r"); expect("(?m)^services:"); keys("sys off\r", 3); expect(r"power off \(0\)")
if re.search("in use|not closed", screen.text()): print("FAIL the disk was not closed\n" + screen.text().strip()); sys.exit(1)
print("CONSOLE PASS")
