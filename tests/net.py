#!/usr/bin/python3
# Two machines at the two ends of a cable that treats packets badly (tools/vm,
# cable.go). "net.py far" runs on one, "net.py PART..." on the other: many
# conversations at once, with everything compared, under one bad habit of the
# cable after the other. Parts: habits, corners, noise, speed (default: all).
import errno, hashlib, os, random, select, socket, struct, sys, threading, time
FAR = sys.argv[1:2] == ["far"]
ME, YOU = ("10.9.0.2", "10.9.0.1") if FAR else ("10.9.0.1", "10.9.0.2")
ME6, YOU6 = ("fd09::2", "fd09::1") if FAR else ("fd09::1", "fd09::2")
# WORLD=1 is for QEMU's own network, with the host behind it (world.sh). The far
# machine can also be a Linux (linux.sh).
WORLD = "WORLD" in os.environ
if WORLD: ME, YOU, ME6, YOU6 = "10.0.2.15", "10.0.2.2", "fec0::15", "fec0::2"
PORT = int(os.environ.get("PORT", 7000)); OURS = os.path.exists("/dev/net") and not os.path.isdir("/dev/net")
def setup():
    if not OURS: return
    for c in (f"address eth0 {ME}/24", f"address eth0 {ME6}/64"):
        with open("/dev/net", "w") as f: f.write(c)
    time.sleep(1.2) # until the IPv6 address may be used
def status(): return open("/dev/net").read() if OURS else ""
def need(ok, *what):
    if not ok: print(status()); raise SystemExit("NET FAIL " + " ".join(map(str, what)))
def cable(words):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    s.sendto(("perfect " + words).encode(), ("10.0.2.255" if WORLD else "10.9.0.255", 9999)); s.close()
def stream(seed, n):
    """The same n bytes on both machines, in pieces."""
    r = random.Random(seed); block = r.randbytes(65536 + 4096)
    while n > 0:
        a = r.randrange(4096); k = min(n, 65536); yield block[a:a + k]; n -= k
def digest(seed, n):
    h = hashlib.blake2b()
    for b in stream(seed, n): h.update(b)
    return h.digest()
def exactly(c, n):
    b = bytearray()
    while len(b) < n:
        d = c.recv(min(n - len(b), 1 << 20))
        if not d: raise EOFError(f"ended after {len(b)} of {n} bytes")
        b += d
    return bytes(b)
# ---- the far machine: does what each connection asks for ----
def serve(c):
    try:
        while True:
            head = c.recv(1)
            if not head: break
            what, seed, n, pause = struct.unpack("!cQQI", head + exactly(c, 20))
            if what == b"S": # send
                for b in stream(seed, n): c.sendall(b)
            elif what == b"T": # take, and say what it was
                h, left = hashlib.blake2b(), n
                while left:
                    if pause: time.sleep(pause / 1000)
                    d = c.recv(min(left, 1 << 20 if not pause else 100000))
                    if not d: raise EOFError
                    h.update(d); left -= len(d)
                c.sendall(h.digest())
            elif what == b"E": # echo
                c.sendall(exactly(c, n))
            elif what == b"H": # take until the end, then answer
                h = hashlib.blake2b()
                while d := c.recv(1 << 20): h.update(d)
                c.sendall(h.digest()); break
            elif what == b"R": # end it rudely
                c.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0)); break
            elif what == b"W": time.sleep(pause / 1000)
            elif what == b"C": # call back at that port, and say what the answer was
                try:
                    with socket.create_connection((c.getpeername()[0].removeprefix("::ffff:"), n), 5) as b: b.sendall(b"hi"); d = b.recv(99)
                except OSError as e: d = os.strerror(e.errno or 0).encode()
                c.sendall(d.ljust(99))
    except (OSError, EOFError): pass
    finally: c.close()
def far():
    def echo(u):
        while True:
            try: d, a = u.recvfrom(65535); u.sendto(d, a)
            except OSError: pass
    for f, a in ((socket.AF_INET, "127.0.0.1" if WORLD else "0.0.0.0"), (socket.AF_INET6, "::1" if WORLD else "::")):
        u = socket.socket(f, socket.SOCK_DGRAM)
        if f == socket.AF_INET6: u.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 1)
        u.bind((a, PORT)); threading.Thread(target=echo, args=(u,), daemon=True).start()
    if sys.platform == "darwin": l = socket.create_server(("127.0.0.1", PORT), backlog=200)
    else: l = socket.create_server(("::", PORT), family=socket.AF_INET6, dualstack_ipv6=True, backlog=200)
    print("far machine ready", flush=True)
    while True:
        try: c, _ = l.accept()
        except OSError as e: print("accept:", e, flush=True); continue
        c.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        threading.Thread(target=serve, args=(c,), daemon=True).start()
# ---- this one ----
def call(six=False, limit=60):
    c = socket.create_connection((YOU6 if six else YOU, PORT), limit); c.settimeout(limit); return c
def ask(what, seed=0, n=0, pause=0): return struct.pack("!cQQI", what, seed, n, pause)
def talk(r, most):
    """One conversation: a few questions of all kinds. Returns how many bytes went over."""
    c = call(r.random() < .4 and not WORLD); total = 0
    if r.random() < .5: c.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    for _ in range(r.randrange(1, 6)):
        seed, n = r.randrange(1 << 60), int(most ** r.random()); k = r.choice("STEB"); total += n
        if k == "S":
            c.sendall(ask(b"S", seed, n)); h = hashlib.blake2b(); left = n
            while left:
                d = c.recv(min(left, r.choice([100, 5000, 1 << 20])) if n < 100000 else min(left, 1 << 20))
                if not d: raise EOFError(f"{left} of {n} bytes missing")
                h.update(d); left -= len(d)
            need(h.digest() == digest(seed, n), "received something else than was sent")
        elif k == "T":
            c.sendall(ask(b"T", seed, n))
            for b in stream(seed, n):
                if r.random() < .3: # in small pieces
                    for i in range(0, len(b), 7000): c.sendall(b[i:i + 7000])
                else: c.sendall(b)
            need(exactly(c, 64) == digest(seed, n), "something else arrived than was sent")
        elif k == "E":
            for _ in range(r.randrange(1, 10)):
                d = r.randbytes(r.randrange(1, 3000)); c.sendall(ask(b"E", 0, len(d)) + d); need(exactly(c, len(d)) == d, "the echo is different")
        else: # both ways at once
            n = min(n, 300000); d = b"".join(stream(seed, n)); c.sendall(ask(b"E", 0, n)); t = threading.Thread(target=c.sendall, args=(d,)); t.start(); need(exactly(c, n) == d, "the echo is different"); t.join()
    if r.random() < .5:
        seed, n = r.randrange(1 << 60), int(most ** r.random()); c.sendall(ask(b"H"))
        for b in stream(seed, n): c.sendall(b)
        c.shutdown(socket.SHUT_WR); need(exactly(c, 64) == digest(seed, n), "something else arrived before the end"); need(c.recv(1) == b"", "there is more after the end"); total += n
    c.close(); return total
def many(name, words, count, most, together=8, seed=1):
    if WORLD: # QEMU's TCP is an old one: it takes seconds to repeat something
        if name == "10% lost": name, words = "4% lost", "loss=4"
        if words: count //= 3
        # Its data stops for good when the first packet comes once more, late.
        if "dup=" in words: words += " once=1"
    cable(words); start = time.monotonic(); todo = list(range(count)); lock = threading.Lock(); total = [0]; wrong = []
    def one():
        while not wrong:
            with lock:
                if not todo: return
                i = todo.pop()
            try: n = talk(random.Random(seed * 1000 + i), most)
            except (OSError, EOFError, SystemExit) as e: wrong.append(f"{name}: conversation {i}: {e!r}"); return
            with lock: total[0] += n
    ts = [threading.Thread(target=one) for _ in range(together)]; [t.start() for t in ts]; [t.join() for t in ts]
    need(not wrong, *wrong); print(f"{name:32} {count} conversations, {total[0] / 1e6:6.1f} MB, {time.monotonic() - start:5.1f} s", flush=True)
def habits(seed):
    for name, words, count, most in (
        ("a good cable", "", 60, 3e6), ("2% lost", "loss=2 delay=1", 60, 1e6), ("10% lost", "loss=10", 30, 1e5),
        ("lost in bursts", "loss=0.5 burst=8 delay=1", 40, 1e6), ("30% late", "reorder=30 late=3", 40, 1e6), ("20% twice", "dup=20 late=2", 40, 1e6),
        ("3% damaged", "damage=3", 40, 1e6), ("all of it, and slow", "loss=1 reorder=5 dup=2 damage=1 delay=5 late=10 rate=50", 40, 1e6)): many(name, words, count, most, seed=seed)
def corners():
    cable("")
    for six in (False, True): # a connection that nobody wants
        a = (YOU6 if six else YOU, 1); t = time.monotonic()
        try: socket.create_connection(a, 10); need(False, "connected to a closed port")
        except ConnectionRefusedError: need(time.monotonic() - t < 1, "being refused took long")
        u = socket.socket(socket.AF_INET6 if six else socket.AF_INET, socket.SOCK_DGRAM); u.connect(a); u.settimeout(5); u.send(b"x")
        try: u.recv(10); need(False, "an answer from a closed port")
        except ConnectionRefusedError: pass
    t = time.monotonic() # a machine that does not exist
    try: socket.create_connection(("10.9.0.77", 80), 20); need(False, "connected to nobody")
    except OSError as e: need(e.errno == errno.EHOSTUNREACH and time.monotonic() - t < 8, "nobody there:", repr(e), time.monotonic() - t)
    try: socket.create_connection(("8.8.8.8", 80), 5); need(False, "connected without a way out")
    except OSError as e: need(e.errno == errno.ENETUNREACH, "no way out:", repr(e))
    c = call(); c.sendall(ask(b"R")) # hung up on
    try: need(c.recv(1) == b"never", "a rude end looks like a polite one")
    except ConnectionResetError: pass
    c = socket.socket(); c.setblocking(False); e = c.connect_ex((YOU, PORT)); need(e == errno.EINPROGRESS, "a call that does not wait:", e) # without waiting
    need(select.select([], [c], [], 5)[1] == [c] and c.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR) == 0 and c.getpeername()[0] == YOU, "it did not get through"); c.close()
    c = socket.socket(); c.setblocking(False); c.connect_ex((YOU, 1)); need(select.select([], [c], [], 5)[1] == [c], "no word"); need(c.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR) == errno.ECONNREFUSED, "not refused"); c.close()
    for six in (False, True): # datagrams
        u = socket.socket(socket.AF_INET6 if six else socket.AF_INET, socket.SOCK_DGRAM); u.connect((YOU6 if six else YOU, PORT)); u.settimeout(2)
        for n in (0, 1, 500, 1452 if six else 1472): d = os.urandom(n); u.send(d); need(u.recv(65535) == d, "datagram of", n)
        try: u.send(bytes(1500)); need(False, "a datagram that does not fit went out")
        except OSError as e: need(e.errno == errno.EMSGSIZE, "too long:", repr(e))
    print("corners: refused, nobody there, hung up, without waiting, datagrams: right", flush=True)
    # Somebody who reads slowly, and words about room that get lost.
    for words in ("", "loss=5"):
        cable(words); c = call(limit=90); n = 3_000_000; c.sendall(ask(b"T", 5, n, 40))
        for b in stream(5, n): c.sendall(b)
        need(exactly(c, 64) == digest(5, n), "a slow reader got something else"); c.close()
    for lost in (False, True): # is the word that there is room again lost?
        cable(""); c = call(limit=90); n = 12_000_000; c.sendall(ask(b"S", 6, n)); time.sleep(3); h = hashlib.blake2b(); left = n; t = time.monotonic()
        if lost: cable("cut=1")
        while left:
            if lost and not select.select([c], [], [], 0)[0]: lost = False; time.sleep(.5); cable("")
            d = c.recv(min(left, 1 << 20)); need(d, "ended early"); h.update(d); left -= len(d)
        need(time.monotonic() - t < 12, "it took long to go on:", time.monotonic() - t)
        need(h.digest() == digest(6, n), "after a pause something else came"); c.close()
    print("corners: slow readers, no room for a while: right", flush=True)
    # The cable is pulled out for a while; long packets vanish without a word.
    cable(""); c = call(limit=90); c.sendall(ask(b"S", 7, 60_000_000)); h = hashlib.blake2b(); left = 60_000_000; cut = False
    while left:
        d = c.recv(min(left, 1 << 20)); need(d, "ended early"); h.update(d); left -= len(d)
        if left < 50_000_000 and not cut: cut = True; cable("cut=1"); time.sleep(4); cable("")
    need(h.digest() == digest(7, 60_000_000), "after the cable was out something else came"); c.close()
    cable("mtu=1300"); c = call(limit=90); c.sendall(ask(b"S", 8, 2_000_000)); h = hashlib.blake2b(); left = 2_000_000
    while left: d = c.recv(min(left, 1 << 20)); need(d, "ended early"); h.update(d); left -= len(d)
    need(h.digest() == digest(8, 2_000_000), "wrong"); c.close(); print("corners: cable out for 4 s, long packets vanish: right", flush=True)
    # Many short calls, also at the same time.
    cable(""); t = time.monotonic()
    for i in range(500):
        c = call(i % 2 == 1); c.sendall(ask(b"E", 0, 3) + b"abc"); need(exactly(c, 3) == b"abc", "wrong"); c.close()
    l = [call() for _ in range(150)]
    for c in l: c.sendall(ask(b"E", 0, 3) + b"abc")
    for c in l: need(exactly(c, 3) == b"abc", "wrong"); c.close()
    print(f"corners: 650 short calls: right, {time.monotonic() - t:.1f} s", flush=True)
def noise(seconds, seed):
    """Packets that look genuine but are not. They may end a conversation or change what it says, but nothing else."""
    cable("noise=40 reorder=5 dup=5 loss=1"); end = time.monotonic() + seconds; done = [0, 0]; r = random.Random(seed)
    def one(r):
        while time.monotonic() < end:
            try:
                if r.random() < .2:
                    u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); u.connect((YOU, r.choice([PORT, 1]))); u.settimeout(.2)
                    for _ in range(20): u.send(r.randbytes(r.randrange(1400))); u.recv(65535)
                    continue
                c = call(r.random() < .5, 3)
                for _ in range(r.randrange(1, 20)):
                    n = int(100000 ** r.random()); c.sendall(ask(b"E", 0, n) + bytes(n)); exactly(c, n)
                done[0] += 1
                if r.random() < .8: c.close()
            except (OSError, EOFError): done[1] += 1
    ts = [threading.Thread(target=one, args=(random.Random(r.random()),)) for _ in range(12)]; [t.start() for t in ts]; [t.join() for t in ts]
    cable(""); time.sleep(1)
    # A made-up packet may have said that somebody else has the address now.
    for i in range(40):
        try: call(limit=3).close(); call(True, limit=3).close(); break
        except OSError as e: last = e; time.sleep(1)
    else: need(False, "after the made-up packets nothing works any more:", repr(last))
    print(f"noise: {done[0]} conversations worked, {done[1]} were disturbed", flush=True)
    many("after the noise", "", 30, 1e6, seed=seed)
def speed():
    def run(words, n, up):
        cable(words); c = call(limit=100); t = time.monotonic()
        if up:
            c.sendall(ask(b"T", 9, n))
            for b in stream(9, n): c.sendall(b)
            exactly(c, 64)
        else:
            c.sendall(ask(b"S", 9, n)); left = n
            while left: left -= len(c.recv(min(left, 1 << 20)))
        c.close(); return n * 8e-6 / (time.monotonic() - t)
    slow = os.uname().machine == "x86_64" and not os.path.exists("/dev/fast")
    for name, words, n, least in (("as fast as it goes", "", 300_000_000, 0), ("100 Mbit/s, 20 ms away", "rate=100 delay=10", 60_000_000, 60), ("the same, 0.1% lost", "rate=100 delay=10 loss=0.1", 40_000_000, 15), ("500 Mbit/s, 10 ms away", "rate=500 delay=5", 150_000_000, 0)):
        if slow: n //= 6
        a, b = run(words, n, True), run(words, n, False)
        need(slow or min(a, b) >= least, name, f"only {a:.0f} and {b:.0f} Mbit/s"); print(f"speed: {name:26} out {a:6.0f} Mbit/s, in {b:6.0f} Mbit/s", flush=True)
setup()
if FAR: far()
parts = sys.argv[1:] or ["habits", "corners", "noise", "speed"]; seed = int(os.environ.get("SEED", random.randrange(1 << 30))); print("numbers from", seed)
for i in range(60):
    try: call(limit=2).close(); WORLD or call(True, limit=2).close(); break
    except OSError: time.sleep(.5)
else: need(False, "the far machine does not answer")
start = time.monotonic()
for p in parts:
    if p == "habits": habits(seed)
    elif p == "corners": corners()
    elif p.startswith("noise"): noise(int(p[5:] or 20), seed)
    elif p == "speed": speed()
# Last, because the kernel remembers for a while that no longer ones fit.
# QEMU's TCP does not listen to such words.
if "habits" in parts and not WORLD: many("packets of 1400 at most", "mtu=1400 tell=1", 30, 1e6, seed=seed)
print(f"NET PASS, {time.monotonic() - start:.0f} s")
