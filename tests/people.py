#!/usr/bin/python3
# Cells with people of their own, as containers need them (docs/CELLS.md): many
# users, of whom root can do a lot in there and nothing outside; addresses, by
# which cells of the same user reach each other, and ports that lead into them;
# going into one that runs; volumes of an ordinary user. Runs as root, needs an
# empty disk, and another machine (net.py far) that calls.
import ctypes, errno, fcntl, json, os, pty, signal, socket, stat, struct, subprocess, sys, termios, threading, time, traceback
C = ctypes.CDLL(None, use_errno=True)
ARM = os.uname().machine == "aarch64"
ME, D, E = os.path.abspath(__file__), "/tmp/people", errno
LEADER, OTHER = 10004, 10005
FIRST = LEADER << 16
def call(x86, arm, *a):
    r = C.syscall(ctypes.c_long(arm if ARM else x86), *[ctypes.c_long(x) if isinstance(x, int) else x for x in a])
    if r < 0: raise OSError(ctypes.get_errno(), os.strerror(ctypes.get_errno()))
    return r
def no(f, *errs):
    "this must fail, with one of these errors if some are given"
    try: r = f()
    except OSError as e:
        assert not errs or e.errno in errs, (e, errs); return
    raise AssertionError(f"it was allowed: {r}")
def child(f, uid=None):
    "in a process of its own; its status"
    pid = os.fork()
    if pid == 0:
        try: uid is None or become(uid); f(); os._exit(0)
        except BaseException: traceback.print_exc(); os._exit(1)
    return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
def become(uid, gid=None): gid = uid if gid is None else gid; os.setgroups([]); os.setresgid(gid, gid, gid); os.setresuid(uid, uid, uid)
def enter(words, argv):
    "does not come back, or says what was wrong with which word"
    b = b"".join(str(w).encode() + b"\0" for w in words); wrong = ctypes.c_uint(0xffffffff)
    a = (ctypes.c_char_p * (len(argv) + 1))(*[x.encode() for x in argv], None); env = (ctypes.c_char_p * 2)(b"PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin", None)
    try: call(20307, 20307, b, len(b), a[0], a, env, ctypes.byref(wrong))
    except OSError as e: e.word = wrong.value; raise
USUAL = ["users", "ro-bind", "/", "/", "tmpfs", "/tmp", "proc", "/proc", "dev", "/dev", "bind", D, D]
def start(words, argv, uid=LEADER, **keys):
    def go(): become(uid); enter(words, argv)
    return subprocess.Popen(["/bin/false"], preexec_fn=go, **keys)
def inside(name, *args, words=(), uid=LEADER, **keys): return start([*USUAL, *words], ["python3", ME, name, *map(str, args)], uid, stdout=subprocess.PIPE, text=True, **keys)
def well(p, last="fine\n"): out, _ = p.communicate(timeout=30); assert p.returncode == 0 and out.endswith(last), (p.returncode, out); return out
def line(p, want): l = p.stdout.readline(); assert l == want + "\n", l
def number(p, gone=None): "of the cell; gone when it has ended"; n = next((l.split()[0] for l in open("/proc/cells") if l.split()[1] == str(p.pid)), gone); assert n, "no cell"; return n
def caps(): return {l.split(":")[0]: int(l.split()[1], 16) for l in open("/proc/self/status") if l.startswith("Cap")}

# ---------------------------------------------------------------- inside
def root():
    assert (os.getuid(), os.geteuid(), os.getgid(), os.getgroups()) == (0, 0, 0, []) and open("/proc/self/uid_map").read().split() == ["0", str(FIRST), "65536"]
    c = caps(); assert c["CapEff"] == c["CapPrm"] == c["CapBnd"] == 0x405fb & ~0, {k: hex(v) for k, v in c.items()}
    # What is theirs is as on any system.
    os.mkdir("/tmp/a"); open("/tmp/a/f", "w").write("x"); os.chown("/tmp/a/f", 33, 44); os.chmod("/tmp/a/f", 0o600); s = os.stat("/tmp/a/f"); assert (s.st_uid, s.st_gid) == (33, 44); open("/tmp/a/f", "a").write("y"); os.chmod("/tmp/a/f", 0o640)
    for n in (65536, 70000, 10004, FIRST): (no(lambda: os.chown("/tmp/a/f", n, -1), E.EINVAL), no(lambda: os.chown("/tmp/a/f", -1, n), E.EINVAL)) if n > 65535 else None
    os.chown("/tmp/a/f", 65535, 65535); os.chown("/tmp/a/f", 33, 44); assert os.stat("/usr").st_uid == 65534 and os.stat(D + "/leaders").st_uid == 65534
    # What is outside's stays so, whatever its mode says about others.
    for f in ("roots", "leaders", "others"):
        for g in (lambda: open(f"{D}/{f}"), lambda: open(f"{D}/{f}", "w")): no(g, E.EACCES)
        for g in (lambda: os.chmod(f"{D}/{f}", 0o777), lambda: os.chown(f"{D}/{f}", 0, 0), lambda: os.utime(f"{D}/{f}", (1, 1))): no(g, E.EPERM)
    no(lambda: os.unlink(D + "/sticky/roots"), E.EPERM); no(lambda: os.listdir(D + "/closed"), E.EACCES); no(lambda: open("/usr/new", "w"), E.EROFS)
    for f in (lambda: os.mknod("/tmp/d", 0o666 | stat.S_IFCHR, os.makedev(1, 3)), lambda: call(165, 40, b"none", b"/tmp", b"tmpfs", 0, None), lambda: call(166, 39, b"/proc", 2), lambda: call(155, 41, b"/tmp", b"/tmp"), lambda: call(272, 97, 0x10000000), lambda: call(169, 142, 0xfee1dead, 672274793, 0x4321fedc, 0), lambda: socket.sethostname("mine"),
              lambda: time.clock_settime(0, 1), lambda: call(20307, 20307, b"", 0, b"/bin/true", None, None, None), lambda: call(20307, 20307, b"join\0001\0", 7, b"/bin/true", None, None, None), lambda: os.setpriority(os.PRIO_PROCESS, 0, -5), lambda: call(302, 261, 0, 7, struct.pack("QQ", 1 << 30, 1 << 30), None), lambda: os.open("/dev/store", os.O_RDWR)): no(f)
    for s in ((socket.AF_PACKET, socket.SOCK_RAW), (socket.AF_INET, socket.SOCK_RAW, 1)): no(lambda: socket.socket(*s))
    # Another root below, which does not lead out.
    def below(): os.mkdir("/tmp/r"); os.mkdir("/tmp/r/x"); os.chroot("/tmp/r"); os.chdir("/"); assert os.listdir("/..") == ["x"]
    assert child(below) == 0
    # The others: no rights, and no way back.
    def other():
        os.setgroups([5, 6]); os.setresgid(44, 44, 44); os.setresuid(33, 33, 33); assert os.getgroups() == [5, 6] and "Groups:\t5 6" in open("/proc/self/status").read(); assert caps()["CapEff"] == caps()["CapPrm"] == 0
        no(lambda: os.setuid(0), E.EPERM); no(lambda: os.chown("/tmp/a/f", 34, -1), E.EPERM); no(lambda: os.kill(os.getppid(), 0), E.EPERM); no(lambda: open("/tmp/roots", "w"), E.EACCES); no(lambda: os.setgroups([0]), E.EPERM); no(lambda: os.chroot("/tmp"), E.EPERM)
        assert open("/tmp/a/f").read() == "xy"; s = socket.socket(); s.bind(("0.0.0.0", 80)) # the ports are theirs alone
        # A program that runs as its owner does, if the owner is one of them.
        a = subprocess.check_output(["/tmp/id", "-u"], text=True).strip(); b = subprocess.check_output([D + "/suid", "-u"], text=True).strip(); assert (a, b) == ("0", "33"), (a, b)
        assert C.prctl(38, 1, 0, 0, 0) == 0 and subprocess.check_output(["/tmp/id", "-u"], text=True).strip() == "33"
    open("/tmp/roots", "w").close(); os.chmod("/tmp/roots", 0o600); os.system("cp /usr/bin/id /tmp/id; chmod 4755 /tmp/id"); assert child(other) == 0
    p = os.fork()
    if p == 0: os.setuid(77); signal.pause()
    while caps and open(f"/proc/{p}/status").read().split("Uid:\t")[1][:2] != "77": time.sleep(.01)
    os.kill(p, 15); assert os.waitpid(p, 0)[1] == 15
    # Number 1 is their first process.
    me = (1, 1, 1, 1); assert (os.getpid(), os.getpgrp(), os.getsid(0), threading.get_native_id()) == me and os.getppid() == 0, (os.getpid(), os.getpgrp(), os.getsid(0), os.getppid())
    l = {int(n) for n in os.listdir("/proc") if n.isdigit()}; assert min(l) == 1 and os.readlink("/proc/self") == "1" and os.readlink("/proc/thread-self") == "1/task/1" and "1" in os.listdir("/proc/1/task") and open("/proc/1/stat").read().split(") ")[1].split()[1:4] == ["0", "1", "1"] and "\nPid:\t1\n" in open("/proc/thread-self/status").read(), l
    def kid():
        assert os.getppid() == 1 and os.getpgrp() == 1 and os.getpid() != 1 and f"{os.getpid()} (" in open("/proc/self/stat").read(); f = open("/tmp/lock", "r+"); got = struct.unpack("hhqqi4x", fcntl.fcntl(f, fcntl.F_GETLK, struct.pack("hhqqi4x", fcntl.F_WRLCK, 0, 0, 0, 0))); assert got[4] == 1, got
        os.setpgid(0, 0); assert os.getpgrp() == os.getpid(); os.setpgid(0, 1); assert os.getpgrp() == 1; signal.pthread_sigmask(signal.SIG_BLOCK, [10]); os.kill(1, 12); assert signal.sigwaitinfo([10]).si_pid == 1
    f = open("/tmp/lock", "w"); fcntl.lockf(f, fcntl.LOCK_EX); signal.pthread_sigmask(signal.SIG_BLOCK, [12]); p = os.fork()
    if p == 0:
        try: kid(); os._exit(0)
        except BaseException: traceback.print_exc(); os._exit(1)
    i = signal.sigtimedwait([12], 10); assert i, "the child says nothing"; os.kill(i.si_pid, 10); assert os.waitpid(p, 0)[1] == 0; signal.raise_signal(12); assert signal.sigwaitinfo([12]).si_pid == 1; signal.pthread_kill(threading.get_ident(), 12); assert signal.sigwaitinfo([12]).si_pid == 1
    signal.pthread_sigmask(signal.SIG_UNBLOCK, [12]); assert subprocess.check_output(["sh", "-c", "echo $PPID"], text=True) == "1\n"
    assert os.readlink("/proc/1/exe") == os.readlink("/proc/self/exe"); os.kill(1, 0); assert child(lambda: os.kill(1, 0)) == 0
    a, b = socket.socketpair(socket.AF_UNIX); assert struct.unpack("3i", b.getsockopt(1, 17, 12)) == (os.getpid(), 0, 0)
    open(D + "/shared/theirs", "w").write("hello"); os.chown(D + "/shared/theirs", 33, 44); os.chmod(D + "/shared/theirs", 0o600); os.mkdir(D + "/shared/dir", 0o700); open(D + "/shared/dir/x", "w").close()
    subprocess.run("echo out > /dev/stdout", shell=True, check=True) # a pipe from outside that was given to them
    os.system(f"cp /usr/bin/id {D}/shared/id; chmod 4755 {D}/shared/id"); print("fine")
def few():
    "with fewer rights, as another user"
    assert (os.getuid(), os.getgid(), os.getgroups()) == (70, 71, [72, 0]) and os.getcwd() == "/usr/lib" and os.uname().nodename == "box" == open("/proc/sys/kernel/hostname").read().strip(); c = caps(); assert c["CapEff"] == 0 and c["CapBnd"] == 1, c; print("fine")
def server(ip, port, says):
    "answers with who asks"
    s = socket.socket(); s.setsockopt(1, 2, 1); s.bind((ip, int(port))); s.listen(); u = socket.socket(2, 2); u.bind((ip, int(port))); print("on", flush=True)
    if os.fork() == 0:
        while True: b, a = u.recvfrom(99); u.sendto(f"{says} {a[0]}".encode(), a)
    while True:
        try: c, a = s.accept(); c.sendall(f"{says} {a[0]} {':'.join(map(str, c.getsockname()))} {c.recv(9).decode()}".encode()); c.close()
        except OSError: pass
def ask(ip, port, kind=1, wait=5):
    s = socket.socket(2, kind); s.settimeout(wait); s.connect((ip, port)); s.send(b"hi"); got = s.recv(99).decode(); me = s.getsockname()[0]; s.close(); return got, me
def caller():
    R, H = E.ECONNREFUSED, (E.EHOSTUNREACH, E.ENETUNREACH)
    assert ask("10.99.0.3", 80) == ("B 10.99.0.2 10.99.0.3:80 hi", "10.99.0.2") and ask("10.99.0.3", 80, 2) == ("B 10.99.0.2", "10.99.0.2"); no(lambda: ask("10.99.0.3", 81), R); no(lambda: ask("10.99.0.3", 82), R) # only for itself
    for a in ("10.99.0.1", "10.99.7.7"): no(lambda: ask(a, 80), *H); no(lambda: ask(a, 80, 2), *H) # nobody has them, and nobody elsewhere is asked
    for a in ("10.99.0.4", "10.99.0.5"): no(lambda: ask(a, 80), *H); no(lambda: ask(a, 80, 2), *H) # of another network, of another user
    no(lambda: ask("127.0.0.1", 80), R); no(lambda: ask("10.99.0.2", 80), R); s = socket.socket(); s.bind(("10.99.0.2", 80)); s.listen(); c = socket.create_connection(("10.99.0.2", 80)); assert s.accept()[1][0] == "10.99.0.2"
    for a in ("10.99.0.3", "10.99.0.1", "10.9.0.1"): no(lambda: socket.socket().bind((a, 7)), E.EADDRNOTAVAIL)
    import fcntl; u = socket.socket(2, 2); assert [n for _, n in socket.if_nameindex()] == ["lo", "eth0"] and socket.inet_ntoa(fcntl.ioctl(u, 0x8915, struct.pack("16s24x", b"eth0"))[20:24]) == "10.99.0.2"
    c = socket.create_connection(("10.9.0.2", 7000), 9); assert c.getsockname()[0] == "10.99.0.2"; c.sendall(struct.pack("!cQQI", b"E", 0, 5, 0) + b"hello"); assert c.recv(5, socket.MSG_WAITALL) == b"hello"
    u.connect(("10.9.0.2", 9)); assert u.getsockname()[0] == "10.99.0.2" # as programs find out their address
    ip = sys.argv[2]; got = ask(ip, 8080); assert got[0] == "B 10.99.0.1 10.99.0.3:80 hi", got # as every other machine would
    no(lambda: ask(ip, 8081), R); no(lambda: ask("127.0.0.1", 8080), R); print("fine")
def befriended():
    "with the files of a friend, as root and as somebody else"
    p = "/tmp/p/"; me = os.getuid(); s = os.stat(p + "own"); assert (s.st_uid, s.st_gid, s.st_mode & 0o777) == (me, os.getgid(), 0o600), s
    assert open(p + "own").read() == ("own+" if me else "own"); open(p + "own", "a").write("+"); os.chown(p + "own", 33, 44); assert os.stat(p + "own").st_uid == me; os.chmod(p + "own", 0o640); os.chmod(p + "own", 0o600); os.utime(p + "own", (5, 5))
    d = f"{p}new{me}"; os.mkdir(d, 0o700); open(d + "/f", "w").write("x"); os.symlink("f", d + "/l"); os.link(d + "/f", d + "/h"); f = os.open(d, os.O_TMPFILE | os.O_RDWR, 0o600); assert os.fstat(f).st_uid == me; os.rename(d + "/h", d + "/g"); os.unlink(p + "sticky/x%d" % me); no(lambda: open(p + "roots/f"), E.EACCES); no(lambda: open(p + "roots/new", "w"), E.EACCES)
    no(lambda: call(157, 167, 20307, 0, 0, 0, 0), E.EPERM); no(lambda: os.listdir(D + "/home"), E.ENOENT, E.ENOTDIR) if me else None
    assert ask("10.99.0.1", 3129) == ("10.99.0.7 10.99.0.1:3129", "10.99.0.7"); no(lambda: ask("10.99.0.1", 3130), E.EHOSTUNREACH); no(lambda: ask("10.98.0.1", 3129), E.EHOSTUNREACH, E.ENETUNREACH)
    if me == 0: assert child(lambda: (become(7, 8), befriended())) == 0
    print("fine", flush=True)
def stay(): open("/tmp/mark", "w").write("here"); print("on", flush=True); signal.pause()
def joined():
    assert open("/tmp/mark").read() == "here" and os.getuid() == 5 and os.getcwd() == "/tmp"; no(lambda: os.kill(1, 0), E.EPERM); os.stat("/proc/1/status"); print("fine", flush=True); sys.argv[2:] and signal.pause()
def terminal(): assert os.ttyname(0).startswith("/dev/pts/"); open(os.ttyname(0), "w").write("name\n"); open("/dev/tty", "w").write("tty\n"); print("fine")

# ---------------------------------------------------------------- outside
def users():
    os.makedirs(D + "/shared"); os.makedirs(D + "/sticky"); os.chmod(D + "/sticky", 0o1777); os.mkdir(D + "/closed", 0o700); os.chmod(D, 0o755); os.chown(D + "/shared", FIRST, FIRST)
    for n, u in (("roots", 0), ("leaders", LEADER), ("others", OTHER), ("sticky/roots", 0)): open(f"{D}/{n}", "w").write("keep"); os.chown(f"{D}/{n}", u, u); os.chmod(f"{D}/{n}", 0o600)
    os.system(f"cp /usr/bin/id {D}/suid; chmod 4755 {D}/suid")
    def leader():
        r, w = os.pipe(); os.fchown(w, FIRST, FIRST) # whoever leads them can give them something
        p = subprocess.Popen(["/bin/false"], preexec_fn=lambda: enter(USUAL, ["python3", ME, "root"]), stdout=w); os.close(w); out = os.fdopen(r).read(); assert p.wait() == 0 and out == "out\nfine\n", (p.returncode, out)
    assert child(leader, LEADER) == 0
    for n in ("roots", "leaders", "others", "sticky/roots"): assert open(f"{D}/{n}").read() == "keep" and os.stat(f"{D}/{n}").st_mode & 0o777 == 0o600
    s = os.stat(D + "/shared/theirs"); assert (s.st_uid, s.st_gid) == (FIRST + 33, FIRST + 44)
    # Whoever leads them may do with what is theirs as root may; nobody else.
    def other(): no(lambda: open(D + "/shared/theirs"), E.EACCES); no(lambda: os.listdir(D + "/shared/dir"), E.EACCES); assert subprocess.check_output([D + "/shared/id", "-u"], text=True).strip() == str(FIRST)
    assert child(other, OTHER) == 0
    def lead():
        f = D + "/shared/theirs"; assert open(f).read() == "hello"; open(f, "w").write("new"); os.chown(f, FIRST + 1, FIRST + 1); os.chown(f, LEADER, LEADER); os.chown(f, FIRST + 2, -1); os.chmod(f, 0o644); os.unlink(D + "/shared/dir/x"); os.rmdir(D + "/shared/dir")
        for n in (0, 1, OTHER, FIRST - 1, FIRST + 65536, OTHER << 16): no(lambda: os.chown(f, n, -1), E.EPERM); no(lambda: os.chown(f, -1, n), E.EPERM)
        for n in ("roots", "others"): no(lambda: open(f"{D}/{n}"), E.EACCES); no(lambda: os.chown(f"{D}/{n}", LEADER, LEADER), E.EPERM)
        no(lambda: os.setuid(FIRST), E.EPERM); os.unlink(f)
    assert child(lead, LEADER) == 0
    well(inside("few", words=["uid", 70, "gid", 71, "group", 72, "group", 0, "rights", 1, "host", "box", "chdir", "/usr/lib"]))
    for uid, words, errs, at in ((0, ["users"], [E.EPERM], 0), (65534, ["users"], [E.EPERM], 0), (LEADER, ["name", "x", "users"], [E.EINVAL], 1), (LEADER, ["users", "uid", 65536], [E.EINVAL], 1), (LEADER, ["users", "users"], [E.EINVAL], 1), (LEADER, ["group", 1], [E.EINVAL], 0)):
        def wrong():
            become(uid)
            try: enter([*words, "ro-bind", "/", "/"], ["true"])
            except OSError as e: assert e.errno in errs and e.word == at, (e, e.word, words); return
            assert False, words
        assert child(wrong) == 0
def signals():
    "from outside: by who leads them, and root"
    p = inside("stay", words=["uid", 9]); line(p, "on"); assert child(lambda: no(lambda: os.kill(p.pid, 0), E.EPERM), OTHER) == 0; assert child(lambda: os.kill(p.pid, 15), LEADER) == 0 and p.wait() == -15
def networks():
    R = E.ECONNREFUSED; me, far = "10.9.0.1", "10.9.0.2"; open("/dev/net", "w").write(f"address eth0 {me}/24")
    for _ in range(300): # until the other machine is there
        try: socket.create_connection((far, 7000), 1).close(); break
        except OSError: time.sleep(.1)
    b = [inside("server", ip, port, "B", words=w) for ip, port, w in (("0.0.0.0", 80, ["network", "red", "10.99.0.3"]),)]; line(b[0], "on")
    for n, (ip, port) in enumerate((("127.0.0.1", 82),)): q = start(["join", number(b[0])], ["python3", ME, "server", ip, str(port), "L"], stdout=subprocess.PIPE, text=True); line(q, "on")
    c = inside("server", "0.0.0.0", 80, "C", words=["network", "blue", "10.99.0.4"]); line(c, "on"); d = inside("server", "0.0.0.0", 80, "D", words=["network", "red", "10.99.0.5"], uid=OTHER); line(d, "on")
    def publish(port, to, ip="0.0.0.0"): s = socket.socket(); s.setsockopt(1, 2, 1); s.bind((ip, port)); s.setsockopt(20307, 1, struct.pack("<H", 2) + struct.pack(">H", to[1]) + socket.inet_aton(to[0]) + bytes(8)); s.listen(); return s
    def leader():
        held = [publish(8080, ("10.99.0.3", 80)), publish(8081, ("10.99.0.3", 82)), publish(8082, ("10.99.0.5", 80)), publish(8083, ("10.99.0.9", 80))]
        for ip in ("127.0.0.1", me): got = ask(ip, 8080); assert got == ("B 10.99.0.1 10.99.0.3:80 hi", ip), got
        for port in (8081, 8082, 8083): no(lambda: ask("127.0.0.1", port), R)
        assert ask("10.99.0.3", 80) == ("B 10.99.0.1 10.99.0.3:80 hi", "10.99.0.1") and ask("10.99.0.4", 80)[0][0] == "C"; no(lambda: ask("10.99.0.5", 80), E.EHOSTUNREACH); no(lambda: ask("10.99.0.3", 80, 2, 1))
        no(lambda: socket.socket().bind(("10.99.0.3", 9)), E.EADDRNOTAVAIL)
        p = subprocess.Popen(["/bin/false"], preexec_fn=lambda: enter([*USUAL, "network", "red", "10.99.0.2"], ["python3", ME, "caller", me]), stdout=subprocess.PIPE, text=True); well(p)
        # From another machine, which the cell sees as it is, and the other way round.
        def back(port): c = socket.create_connection((far, 7000), 9); c.settimeout(9); c.sendall(struct.pack("!cQQI", b"C", 0, port, 0)); return c.recv(99, socket.MSG_WAITALL).decode().strip()
        assert (got := back(8080)) == f"B {far} 10.99.0.3:80 hi", got; assert (got := [back(p) for p in (8081, 8082, 8083, 8084)]) == ["Connection refused"] * 4, got
        # A cell without an address is no neighbour of anybody, and the door is none for it.
        for words in ([], ["no-net"]): p = subprocess.Popen(["/bin/false"], preexec_fn=lambda: enter([*USUAL, *words], ["python3", "-c", f"import socket\nfor a in (('10.99.0.3',80),('{me}',8080),('127.0.0.1',8080)):\n try: socket.create_connection(a,1); print(a)\n except OSError: pass\nprint('fine')"]), stdout=subprocess.PIPE, text=True); assert well(p) == "fine\n"
        # The port leads to whoever has the address at that time.
        os.kill(b[0].pid, 9)
        while " Z " not in open(f"/proc/{b[0].pid}/stat").read(): time.sleep(.01)
        no(lambda: ask("127.0.0.1", 8080), R); p = subprocess.Popen(["/bin/false"], preexec_fn=lambda: enter([*USUAL, "network", "red", "10.99.0.3"], ["python3", ME, "server", "0.0.0.0", "80", "N"]), stdout=subprocess.PIPE, text=True); line(p, "on"); assert ask("127.0.0.1", 8080)[0][0] == "N"; p.kill(); p.wait()
    assert child(leader, LEADER) == 0
    no(lambda: ask("10.99.0.4", 80), E.EHOSTUNREACH); assert child(lambda: no(lambda: ask("10.99.0.4", 80), E.EHOSTUNREACH), OTHER) == 0
    for net, ip, e in (("x", "10.99.0.4", E.EADDRINUSE), ("x", "8.8.8.8", E.EINVAL), ("x", "10.99.0.1", E.EINVAL), ("x", "10.99.0", E.EINVAL)):
        def wrong():
            try: enter(["users", "network", net, ip], ["true"])
            except OSError as x: assert x.errno == e and x.word == 1, (x, ip); return
            assert False
        assert child(wrong, LEADER) == 0
    [p.kill() or p.wait() for p in (*b, c, d)]; q.wait()
def friends():
    "who may use the files of somebody, and the server at the door"
    h = D + "/home"; p = h + "/p"; os.makedirs(p + "/sticky"); os.mkdir(p + "/roots"); open(p + "/own", "w").write("own"); [open(f"{p}/{n}", "w").close() for n in ("sticky/x0", "sticky/x7", "roots/f")]; [os.chown(f"{p}/{n}", 1000, 1000) for n in ("..", "", "own", "sticky", "sticky/x0", "sticky/x7")]; os.chmod(h, 0o700); os.chmod(p + "/own", 0o600); os.chmod(p + "/sticky", 0o1777); os.chmod(p + "/roots/f", 0o600)
    words = ["users", "ro-bind", "/usr", "/usr", *[w for n in ("bin", "lib", "lib64", "sbin") for w in ("symlink", "usr/" + n, "/" + n)], "ro-bind", "/etc", "/etc", "ro-bind", ME, "/people.py", "tmpfs", "/tmp", "bind", p, "/tmp/p", "proc", "/proc", "dev", "/dev", "network", "red", "10.99.0.7"]; run = ["python3", "/people.py", "befriended"]
    s = socket.socket(); s.setsockopt(1, 2, 1); s.bind(("127.0.0.1", 3129)); s.setsockopt(20307, 2, struct.pack("<I", LEADER)); s.listen()
    def serve():
        while True: c, a = s.accept(); c.sendall(f"{a[0]} {':'.join(map(str, c.getsockname()))}".encode()); c.close()
    threading.Thread(target=serve, daemon=True).start()
    def go(friend, uid, words, run):
        def f(): friend and call(157, 167, 20307, 1000, 1000, 0, 0); become(uid); no(lambda: call(157, 167, 20307, 0, 0, 0, 0), E.EPERM); enter(words, run)
        return subprocess.Popen(["/bin/false"], preexec_fn=f, stdout=subprocess.PIPE, text=True)
    assert child(lambda: no(lambda: open(p + "/own"), E.EACCES), LEADER) == 0; well(go(True, LEADER, words, run))
    assert open(p + "/own").read() == "own++" and (s_ := os.stat(p + "/own")).st_mtime == 5 and {(x.st_uid, x.st_gid) for r, ds, fs in os.walk(p) if "roots" not in r for n in (".", *ds, *fs) if n != "roots" for x in [os.lstat(f"{r}/{n}")]} == {(1000, 1000)} and sorted(os.listdir(p + "/new7")) == ["f", "g", "l"]
    # Without that, nobody gets there: not to the folder, and not to the server.
    def wrong():
        become(LEADER)
        try: enter(words, run)
        except OSError as e: assert e.errno == E.EACCES, e; return
        assert False
    assert child(wrong) == 0; no(lambda: ask("10.99.0.1", 3129), E.EHOSTUNREACH, E.ENETUNREACH); i = words.index(p); rest = words[:i - 1] + words[i + 2:]
    q = go(False, OTHER, rest, ["python3", "-c", "import socket\ntry: socket.create_connection(('10.99.0.1', 3129), 2); print('it answers')\nexcept OSError: print('fine')"]); well(q)
def joining():
    p = inside("stay"); line(p, "on"); n = number(p); words = ["join", n, "uid", 5, "chdir", "/tmp"]; run = ["python3", ME, "joined"]; well(start(words, run, stdout=subprocess.PIPE, text=True))
    for who, w in ((OTHER, words), (0, words), (LEADER, ["join", 1000]), (LEADER, [*words, "tmpfs", "/x"]), (LEADER, ["join", n, "uid", 65536])):
        def wrong():
            try: enter(w, ["true"])
            except OSError as e: assert e.errno in (E.ESRCH, E.EINVAL), e; return
            assert False, (who, w)
        assert child(wrong, who) == 0
    q = start(words, [*run, "on"], stdout=subprocess.PIPE, text=True); line(q, "fine"); p.kill(); assert p.wait() == -9 and q.wait(5) == -9 and len(open("/proc/cells").readlines()) == 1
    # Nobody gets in while it ends.
    for i in range(60):
        p = start(USUAL, ["sh", "-c", "echo; sleep 0.0%d" % (i % 5)], stdout=subprocess.PIPE, text=True); line(p, ""); n = number(p, "1"); qs = [subprocess.Popen(["python3", ME, "try", str(n)], stderr=subprocess.DEVNULL) for _ in range(3)]; p.wait(); [q.wait(9) for q in qs]
    assert len(open("/proc/cells").readlines()) == 1, open("/proc/cells").read()
def terminals():
    a, b = pty.openpty()
    def go(): os.setsid(); fcntl.ioctl(b, termios.TIOCSCTTY, 0); os.fchown(b, FIRST, FIRST); become(LEADER); enter(USUAL, ["python3", ME, "terminal"])
    p = subprocess.Popen(["/bin/false"], preexec_fn=go, stdin=b, stdout=b, stderr=b); out = b""
    while b"fine" not in out: out += os.read(a, 999)
    assert p.wait() == 0 and out.split() == [b"name", b"tty", b"fine"], out; os.close(a); os.close(b)
def volumes():
    def do(c):
        with open("/dev/store", "w") as f: f.write(c)
    do("format vda"); do("open vda"); do("create vda:roots"); os.makedirs(D + "/v/a"); os.makedirs(D + "/v/b"); [os.chown(f"{D}/v/{n}", LEADER, LEADER) for n in ("", "a", "b")]
    def leader():
        v = f"vda:{LEADER}."; P = E.EPERM
        for c in ("create vda:x", f"create vda:{OTHER}.x", "create vda:10004", "delete vda:roots", f"snapshot vda:roots {v}x@1", f"mount vda:roots {D}/v/a", "close vda", "close vda drop", "check vda", "format vda erase", "lock vda", "unmount /proc", f"create vda:x:{LEADER}.y"): no(lambda: do(c), P, E.EINVAL)
        do(f"create {v}one"); no(lambda: do(f"mount {v}one /usr"), P); no(lambda: do(f"mount {v}one {D}/closed"), P); do(f"mount {v}one {D}/v/a"); a = D + "/v/a"; assert os.stat(a).st_uid == LEADER
        os.chown(a, FIRST, FIRST); os.mkdir(a + "/bin"); os.system(f"cp -r /usr/bin/id {a}/bin/"); os.chown(a + "/bin", FIRST, FIRST); do(f"unmount {a}"); do(f"snapshot {v}one {v}one@0"); do(f"copy {v}one@0 {v}two"); do(f"mount {v}two {a}")
        # Its files are a whole system for a cell: places for what is mounted in it are made as needed.
        p = subprocess.Popen(["/bin/false"], preexec_fn=lambda: enter(["users", "bind", a, "/", "ro-bind", "/usr", "/usr", "symlink", "usr/lib", "/lib", "symlink", "usr/lib64", "/lib64", "proc", "/proc", "dev", "/dev", "tmpfs", "/run/x", "dir", "/work/here", "chdir", "/work/here"], ["/usr/bin/python3", "-c", "import os; open('new', 'w'); os.chown('new', 7, 7); print(os.getcwd(), sorted(os.listdir('/')), os.stat('/work').st_uid, os.stat('/').st_uid)"]), stdout=subprocess.PIPE, text=True)
        out = p.communicate()[0]; assert p.returncode == 0 and out == "/work/here ['bin', 'dev', 'lib', 'lib64', 'proc', 'run', 'usr', 'work'] 0 0\n", out; assert os.stat(a + "/work/here/new").st_uid == FIRST + 7
        do(f"unmount {a}"); do(f"mount {v}one {a}"); assert not os.path.exists(a + "/work"); do(f"unmount {a}"); do(f"delete {v}two"); do(f"delete {v}one@0"); do(f"delete {v}one")
        do(f"create {v}left"); do(f"mount {v}left {D}/v/b")
    assert child(leader, LEADER) == 0; assert child(lambda: no(lambda: do(f"unmount {D}/v/b"), E.EPERM), OTHER) == 0; do(f"unmount {D}/v/b"); do(f"delete vda:{LEADER}.left"); do("check vda data"); do("close vda")
if __name__ == "__main__":
    if sys.argv[1:2] == ["try"]:
        become(LEADER)
        try: enter(["join", sys.argv[2]], ["sleep", "1000"])
        except OSError: sys.exit(1)
    if sys.argv[1:]: globals()[sys.argv[1]](*([] if sys.argv[1] in ("caller", "joined", "befriended") else sys.argv[2:])); sys.exit()
    for f in (users, signals, networks, friends, joining, terminals, volumes): t = time.time(); f(); print(f"{f.__name__}: ok ({time.time() - t:.1f} s)", flush=True)
    print("PEOPLE PASS")
