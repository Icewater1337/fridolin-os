# Drives an interactive Claude Code in a terminal (PTY) against the fake server.
# Runs on Linux and on our kernel alike; Linux is the reference.
import os, pty, re, select, signal, struct, sys, time, fcntl, termios, json, subprocess
HOME = os.environ.setdefault("HOME", "/h")
WORK = "/work"
SPEED = float(os.environ.get("SLOW", "1"))   # stretch the time limits on slow machines
os.makedirs(HOME, exist_ok=True); os.makedirs(WORK, exist_ok=True)
env = dict(os.environ, TERM="xterm-256color", ANTHROPIC_BASE_URL="http://127.0.0.1:9999",
           ANTHROPIC_API_KEY="dummy-not-a-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
           DISABLE_AUTOUPDATER="1", IS_SANDBOX="1")
with open(HOME + "/.claude.json", "w") as f:
    json.dump({"hasCompletedOnboarding": True, "theme": "dark",
               "customApiKeyResponses": {"approved": ["dummy-not-a-key"], "rejected": []},
               "projects": {WORK: {"hasTrustDialogAccepted": True, "allowedTools": []}},
               "bypassPermissionsModeAccepted": True}, f)
cmd = os.environ.get("CLAUDE", "claude").split() + ["--dangerously-skip-permissions"] + sys.argv[1:]
pid, fd = pty.fork()
if pid == 0:
    os.chdir(WORK)
    os.execvpe(cmd[0], cmd, env)
from_start = time.time()
def size(rows, cols): fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
size(40, 120)
raw = b""; mark = 0
def text():
    t = raw[mark:].decode("utf-8", "replace")
    t = re.sub(r"\x1b\[(\d*)C", " ", t)
    t = re.sub(r"\x1b\][^\x07\x1b]*(\x07|\x1b\\)", "", t)
    t = re.sub(r"\x1b[\[(][0-9;?<>=]*[ -/]*[@-~]", "", t)
    # The screen is drawn piecemeal, and the logo moves while one types:
    # compare without spaces and without line and block characters.
    return re.sub(r"[\s\u2500-\u259f]+", "", t)
def pump(t):
    global raw
    r, _, _ = select.select([fd], [], [], t)
    if r:
        try: d = os.read(fd, 65536)
        except OSError: return False
        if not d: return False
        raw += d
    return True
def expect(what, limit):
    end = time.time() + limit * SPEED
    while time.time() < end:
        if re.search(what, text()): print("ok  ", what, flush=True); return
        if not pump(0.2): break
    print("FAIL", what, "\n--- screen since last step:\n" + text()[-3000:], flush=True)
    os.kill(pid, signal.SIGKILL); sys.exit(1)
def keys(s):
    for c in s: os.write(fd, c.encode()); pump(0.02)
def step(): global mark; mark = len(raw)
expect(r"(\?forshortcuts|bypasspermissions)", 30)
for _ in range(10): pump(0.1)
step(); keys("try the tools"); expect("trythetools", 10)
step(); keys("\r"); expect("done", 60)
for _ in range(10): pump(0.1)
step(); size(30, 100); expect(".", 10)                 # a resize must redraw
for _ in range(10): pump(0.1)
step(); keys("!echo typed-$((40+2))\r"); expect("typed-42", 30)
for _ in range(10): pump(0.1)
step(); keys("/exit"); expect("/exit", 10)
for _ in range(5): pump(0.1)
keys("\r")
end = time.time() + 20 * SPEED
while time.time() < end and pump(0.2): pass
for _ in range(int(100 * SPEED)):
    p, st = os.waitpid(pid, os.WNOHANG)
    if p: break
    time.sleep(0.1)
else:
    print("FAIL claude did not exit"); os.kill(pid, signal.SIGKILL); sys.exit(1)
print("exit", os.waitstatus_to_exitcode(st))
log = subprocess.run(["git", "-C", WORK, "log", "--oneline"], capture_output=True, text=True).stdout
print("ok   git log:", log.strip()) if log.strip().endswith(" x") else (print("FAIL no commit"), sys.exit(1))
print("INTERACTIVE PASS in %.1f s" % (time.time() - from_start))
