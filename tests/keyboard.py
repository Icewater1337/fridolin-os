#!/usr/bin/python3
# Types into an interactive bash the moment something appears. No key may get lost.
import os, pty, select, sys, time
pid, fd = pty.fork()
if pid == 0: os.execvpe("bash", ["bash", "--norc", "-i"], dict(os.environ, PS1="$ ", TERM=sys.argv[1] if sys.argv[1:] else "dumb"))
seen = b""
def wait(what, limit=20):
    global seen
    end = time.time() + limit
    while what not in seen:
        if time.time() > end or not select.select([fd], [], [], 1)[0] and time.time() > end: sys.exit(f"TYPING FAIL: no {what} in {seen[-300:]}")
        if select.select([fd], [], [], 0)[0]: seen += os.read(fd, 1 if one else 4096)
    seen = seen[seen.index(what) + len(what):]
one = False
wait(b"$ ")
for n in range(300):
    one = n % 2 == 0
    for c in b"/bin/echo A%d\r" % n: os.write(fd, bytes([c]))
    wait(b"A%d\r\n" % n)
    if b"not found" in seen: sys.exit(f"TYPING FAIL {seen}")
# Ahead of time, while a command still runs, and then Ctrl-C.
def keys(b, pause=0.02):
    global seen
    for c in b:
        os.write(fd, bytes([c]))
        if select.select([fd], [], [], pause)[0]: seen += os.read(fd, 4096)
for n in range(12):
    keys(b"/bin/sleep 0.%d\r" % (n % 4)); keys(b"sleep 100\r"); keys(b"", 0)
    end = time.time() + 0.6
    while time.time() < end:
        if select.select([fd], [], [], 0.05)[0]: seen += os.read(fd, 4096)
    keys(b"\x03"); wait(b"^C"); keys(b"echo rc=$?\r"); wait(b"rc=130\r\n"); wait(b"$ ")
    if b"not found" in seen: sys.exit(f"TYPING FAIL {seen}")
os.write(fd, b"exit\r"); print("TYPING PASS")
