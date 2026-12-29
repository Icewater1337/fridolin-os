#!/usr/bin/python3
# What a cell may take of a disk (docs/CELLS.md): never more than it leaves to
# the others, and the last sixteenth only those outside. Runs as root, with /tmp
# on our own file system (tests/on-disk.sh).
import mmap, os, subprocess, sys
ME = os.path.abspath(__file__); KB = 1024; MB = KB * KB
def free(at="/tmp"): s = os.statvfs(at); return s.f_bavail * s.f_bsize
def fill(name, piece=64 * KB, most=1 << 40):
    n = 0; f = os.open(name, os.O_CREAT | os.O_WRONLY | os.O_APPEND)
    try:
        while n < most: n += os.write(f, os.urandom(piece))
    except OSError as e: assert e.errno == 28, e
    os.close(f); return n

# ---- inside: does what it is told, one word a line
def inside():
    os.chdir("/w")
    for l in sys.stdin:
        w = l.split()
        if w[0] == "fill": r = fill("big")
        elif w[0] == "free": r = free("/w")
        elif w[0] == "clear": [os.unlink(x) for x in os.listdir(".")]; r = 0
        elif w[0] == "names":
            r = 0
            try:
                while True: os.close(os.open(f"{r}", os.O_CREAT | os.O_WRONLY)); r += 1
            except OSError as e: assert e.errno == 28, e
        elif w[0] == "links":
            open("one", "w").close(); r = 0
            try:
                while True: os.link("one", f"{r}{'x' * 200}"); r += 1
            except OSError as e: assert e.errno == 28, e
        elif w[0] in ("holes", "mapped"):
            f = os.open("sparse", os.O_CREAT | os.O_RDWR); os.ftruncate(f, 1 << 30); r = 0
            if w[0] == "holes":
                try:
                    while True: r += os.pwrite(f, bytes(4096), r * 2)
                except OSError as e: assert e.errno == 28, e
            else:
                if (p := os.fork()) == 0: m = mmap.mmap(f, 1 << 30); [m.__setitem__(i, 1) for i in range(0, 1 << 30, 4096)]; os._exit(0)
                r = os.waitpid(p, 0)[1]; assert r == 7, r; r = os.stat("sparse").st_blocks * 512
            os.close(f)
        elif w[0] == "again": # the same place many times is not more
            f = os.open("same", os.O_CREAT | os.O_RDWR); r = 0
            for _ in range(int(w[1])): r += os.pwrite(f, os.urandom(MB), 0); os.fsync(f)
            os.close(f)
        print(r, flush=True)
class Cell:
    def __init__(self, name):
        os.makedirs(f"/tmp/{name}", exist_ok=True)
        self.p = subprocess.Popen(["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--bind", f"/tmp/{name}", "/w", "--", "python3", ME, "inside"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    def __call__(self, what): self.p.stdin.write(what + "\n"); self.p.stdin.flush(); l = self.p.stdout.readline(); assert l, f"{what}: ended"; return int(l)
    def end(self): self.p.stdin.close(); assert self.p.wait() == 0
def outside(n=2 * MB): "those outside can still write"; assert fill("/tmp/mine", most=n) == n; os.sync(); os.unlink("/tmp/mine")
def near(a, b, by): assert abs(a - b) <= by, (a, b)

if __name__ == "__main__":
    if sys.argv[1:]: inside(); sys.exit()
    os.sync(); all = free(); a, b = Cell("a"), Cell("b")
    said = a("free"); took = a("fill"); print(f"{all // KB} KB free outside, {said // KB} KB for the first cell; it took {took // KB} KB", flush=True)
    assert 0.3 * all < took < 0.5 * all; near(took, said, 0.15 * all); outside()
    second = b("fill"); print(f"the second cell still got {second // KB} KB; {free() // KB} KB left outside", flush=True); assert second > 0.12 * all; outside(); assert a("fill") < MB
    b("clear"); b.end(); a("clear"); os.sync(); os.sync(); os.sync(); again = a("fill"); print(f"after clearing, the first gets {again // KB} KB again", flush=True); near(again, took, 0.1 * all)
    a("clear"); a("again 100"); near(a("fill"), took, 0.15 * all); a("clear")
    for what in ("holes", "mapped", "names", "links"): n = a(what); os.sync(); print(f"{what}: {n}, {free() // KB} KB left outside", flush=True); assert free() > all / 20; outside(MB); a("clear"); os.sync()
    a.end(); os.sync(); os.sync(); os.sync(); print(f"in the end {free() // KB} KB free"); near(free(), all, 0.05 * all); print("FULL PASS")
