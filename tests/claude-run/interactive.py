# Drives an interactive Claude Code in a terminal (PTY) against the fake server.
# Runs on Linux and on our kernel alike; Linux is the reference.
import codecs, os, pty, re, select, signal, struct, sys, time, fcntl, termios, json, subprocess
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
from_start = time.time()
pid, fd = pty.fork()
if pid == 0:
    os.chdir(WORK)
    os.execvpe(cmd[0], cmd, env)
def size(rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    screen.resize(rows, cols)

class Screen:
    """What a person would see: a small terminal, enough for Claude Code."""
    TOKEN = re.compile(r"\x1b\[([0-9;?<>=]*)[ -/]*([@-~])|\x1b[\]P_][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()].|\x1b[^\[\]P_()]|[^\x1b]", re.S)
    def __init__(self): self.rest = ""; self.saved = (0, 0); self.resize(24, 80)
    def resize(self, rows, cols):
        self.rows, self.cols = rows, cols; self.cells = [[" "] * cols for _ in range(rows)]; self.y = self.x = 0
    def text(self): return "\n".join("".join(r).rstrip() for r in self.cells)
    def down(self):
        if self.y < self.rows - 1: self.y += 1
        else: self.cells.pop(0); self.cells.append([" "] * self.cols)
    def feed(self, data):
        data = self.rest + data; at = 0
        while at < len(data):
            m = self.TOKEN.match(data, at)
            if not m: break                             # the end of a sequence is still to come
            at = m.end(); t = m.group(0)
            if m.group(2): self.control(m.group(1), m.group(2))
            elif t == "\x1b7": self.saved = (self.y, self.x)
            elif t == "\x1b8": self.y, self.x = self.saved
            elif t[0] == "\x1b": pass
            elif t == "\r": self.x = 0
            elif t == "\n": self.down()
            elif t == "\b": self.x = max(0, self.x - 1)
            elif t == "\t": self.x = min(self.cols - 1, (self.x // 8 + 1) * 8)
            elif t >= " ":
                if self.x >= self.cols: self.x = 0; self.down()
                self.cells[self.y][self.x] = t; self.x += 1
        self.rest = data[at:]
    def control(self, args, what):
        if args[:1] in "?<>=" and args:
            if args == "?1049": self.resize(self.rows, self.cols)
            return
        n = [int(a or 0) for a in args.split(";")] if args else [0]; k = max(1, n[0])
        line = self.cells[self.y]; x = min(self.x, self.cols - 1)
        if what == "A": self.y = max(0, self.y - k)
        elif what == "B": self.y = min(self.rows - 1, self.y + k)
        elif what == "C": self.x = min(self.cols - 1, self.x + k)
        elif what == "D": self.x = max(0, x - k)
        elif what == "G": self.x = min(self.cols, k) - 1
        elif what == "d": self.y = min(self.rows, k) - 1
        elif what in "Hf": self.y = min(self.rows, k) - 1; self.x = min(self.cols, max(1, n[1] if len(n) > 1 else 1)) - 1
        elif what == "K":
            a, b = (x, self.cols) if n[0] == 0 else (0, x + 1) if n[0] == 1 else (0, self.cols)
            line[a:b] = [" "] * (b - a)
        elif what == "J":
            if n[0] == 0: line[x:] = [" "] * (self.cols - x); ys = range(self.y + 1, self.rows)
            elif n[0] == 1: line[:x + 1] = [" "] * (x + 1); ys = range(0, self.y)
            else: ys = range(self.rows)
            for y in ys: self.cells[y] = [" "] * self.cols
        elif what == "X": line[x:x + k] = [" "] * len(line[x:x + k])
        elif what == "P": line[x:] = (line[x + k:] + [" "] * self.cols)[:self.cols - x]
        elif what == "@": line[x:] = ([" "] * k + line[x:])[:self.cols - x]
        elif what == "s": self.saved = (self.y, self.x)
        elif what == "u": self.y, self.x = self.saved
screen = Screen()
decode = codecs.getincrementaldecoder("utf-8")("replace")
size(40, 120)
def pump(t):
    r, _, _ = select.select([fd], [], [], t)
    if r:
        try: d = os.read(fd, 65536)
        except OSError: return False
        if not d: return False
        screen.feed(decode.decode(d))
    return True
def expect(what, limit):
    end = time.time() + limit * SPEED
    while time.time() < end:
        if re.search(what, screen.text()): print("ok  ", what, flush=True); return
        if not pump(0.2): break
    print("FAIL", what, "\n--- the screen:\n" + screen.text().strip() + "\n---", flush=True)
    os.kill(pid, signal.SIGKILL); sys.exit(1)
def keys(s):
    for c in s: os.write(fd, c.encode()); pump(0.02)
def rest(n):
    for _ in range(n): pump(0.1)
expect(r"\? for shortcuts|bypass permissions", 30)
rest(10)
keys("try the tools"); expect(r"(?m)^\W*try the tools", 10)
keys("\r"); expect(r"(?m)^\W*done\s*$", 60)          # the server says so only if the tools printed the right things
rest(10)
size(30, 100); expect(r"bypass permissions", 10)      # a resize must redraw
rest(10)
keys("!echo typed-$((40+2))\r"); expect("typed-42", 30)
rest(10)
keys("/exit"); expect(r"(?m)^\W*/exit", 10)
rest(5)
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
