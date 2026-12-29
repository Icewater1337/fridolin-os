#!/usr/bin/python3
# Very long chains: folders in folders, watchers of watchers, sockets on their
# way through sockets. Clearing them away must not need a deep stack, and what
# holds itself must not stay for ever. Runs as root and, by itself, in cells.
import array, ctypes, os, select, signal, socket, subprocess, sys, time
C = ctypes.CDLL(None, use_errno=True); ME = os.path.abspath(__file__)
def mem(): return next(int(l.split()[1]) for l in open("/proc/meminfo") if l.startswith("MemFree")) // 1024
def folders(top, n=20000):
    "deep, with somebody still at the bottom when the names go"
    os.mkdir(top); os.chdir(top)
    for i in range(n): os.mkdir("d"); os.chdir("d")
    open("file", "w").write("at the bottom")
    try: assert len(os.getcwd()) > 4096
    except OSError: pass
    r, w = os.pipe()
    if (pid := os.fork()) == 0: os.close(w); f = open("file"); os.read(r, 1); assert f.read() == "at the bottom"; os._exit(0)
    os.close(r); os.chdir("/"); return pid, w
def climb(top, n=20000):
    "takes such a chain apart from below, as rm -r does"
    fd = os.open(top, os.O_RDONLY)
    for i in range(n): m = os.open("d", os.O_RDONLY, dir_fd=fd); os.close(fd); fd = m
    os.unlink("file", dir_fd=fd)
    for i in range(n): m = os.open("..", os.O_RDONLY, dir_fd=fd); os.rmdir("d", dir_fd=m); os.close(fd); fd = m
    os.close(fd); os.rmdir(top)
def watchers():
    e = [select.epoll()]
    try:
        for _ in range(900): n = select.epoll(); n.register(e[-1].fileno(), select.EPOLLIN); e.append(n)
        deep = True
    except OSError as x: assert x.errno in (22, 40), x; deep = False
    r, w = os.pipe(); e[0].register(r, select.EPOLLIN); os.write(w, b"x"); assert e[min(len(e) - 1, 3)].poll(1) or not deep
    a, b = select.epoll(), select.epoll(); a.register(b.fileno(), select.EPOLLIN)
    try: b.register(a.fileno(), select.EPOLLIN); raise AssertionError("each watches the other")
    except OSError as x: assert x.errno == 40, x
def give(s, *files): s.sendmsg([b"x"], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", files))])
def packed(n=20000):
    "a socket in a socket in a socket"
    a, b = socket.socketpair(socket.AF_UNIX)
    for i in range(n):
        c, d = socket.socketpair(socket.AF_UNIX)
        try: give(c, a.fileno(), b.fileno())
        except OSError as x: assert x.errno == 109 and i > 1000, (x, i); break # too many on their way
        a.close(); b.close(); a, b = c, d
    return a, b
def own_tail(mb=2):
    "a socket that waits in itself, with something heavy"
    a, b = socket.socketpair(socket.AF_UNIX); f = os.memfd_create("x"); os.write(f, bytes(mb << 20)); give(a, b.fileno(), a.fileno(), f); os.close(f)
def huge():
    "one write of a gigabyte where a few bytes are expected"
    import mmap
    m = mmap.mmap(-1, 1 << 30, prot=1)
    a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM); u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); n = socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, 0)
    for f in [os.open(p, os.O_WRONLY) for p in ("/proc/self/comm", "/proc/self/oom_score_adj", "/dev/null")] + [a.fileno(), n.fileno()]:
        try: os.write(f, m)
        except OSError: pass
    try: u.sendto(m, ("127.0.0.1", 9)); raise AssertionError
    except OSError: pass
def locks():
    "a file with a lock on every other byte: they come to an end, and other files stay quick"
    import fcntl
    f = os.memfd_create("x"); n = 0
    try:
        while n < 100000: fcntl.lockf(f, fcntl.LOCK_EX | fcntl.LOCK_NB, 1, n * 2); n += 1
    except OSError as x: assert x.errno == 37 and n > 1000, (x, n)
    g = os.memfd_create("y"); fcntl.lockf(g, fcntl.LOCK_EX | fcntl.LOCK_NB, 1, 0); fcntl.lockf(f, fcntl.LOCK_UN); fcntl.lockf(f, fcntl.LOCK_EX | fcntl.LOCK_NB, 1, 0); os.close(f); os.close(g)
def step(name, f): t = time.time(); f(); print(f"{name}: ok ({time.time() - t:.1f} s)", flush=True)
def in_cell(what): return subprocess.Popen(["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--", "python3", ME, what]).wait()
def all_folders(top):
    pid, w = folders(top); climb(top); os.write(w, b"x"); assert os.waitpid(pid, 0)[1] == 0
def leak():
    a = mem(); [own_tail() for _ in range(50)]; time.sleep(0.1); b = mem(); assert a - b < 20, f"{a - b} MB stay"
if __name__ == "__main__":
    what = sys.argv[1] if len(sys.argv) > 1 else ""
    if what == "stay": folders("/tmp/deep"); packed(); os._exit(0) # the cell ends around them
    if what == "tails": [own_tail() for _ in range(30)]; os._exit(0)
    if what: globals()[what](); sys.exit()
    step("folders", lambda: all_folders("/tmp/deep"))
    if os.path.ismount("/tmp"): step("names of files on a disk go when memory is short", lambda: (folders("/tmp/deep2", 5000), subprocess.run(["python3", "-c", "import mmap\nl=[]\ntry:\n while 1: m=mmap.mmap(-1,1<<24); [m.__setitem__(i,1) for i in range(0,1<<24,4096)]; l.append(m)\nexcept BaseException: pass"])))
    step("huge writes", huge); step("locks", locks); step("watchers", watchers); step("packed", packed); step("packed, all at once", lambda: packed() and None)
    def cells(): a = mem(); assert in_cell("stay") == 0; assert in_cell("watchers") == 0; assert in_cell("tails") == 0; time.sleep(0.3); b = mem(); assert a - b < 20, f"{a - b} MB stay"
    step("a cell ends with all that in it", cells); step("what holds itself goes", leak)
    print("DEEP PASS")
