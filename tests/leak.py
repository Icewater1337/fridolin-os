#!/usr/bin/env python3
# Does anything stay behind? Each activity runs for a while, and then memory has to
# add up: what is free, files, the kernel's heap and programs. At the end a program
# wants nearly all of it: names and pages of files have to go for that. /tmp has to
# be on a disk, see on-disk.sh. usage: leak.py [SECONDS] [-v] [ACTIVITY...]
import os, sys, time, subprocess, socket, threading, random
def info():
    m = {l.split(":")[0]: int(l.split()[1]) for l in open("/proc/meminfo")}
    rss = 0
    for p in os.listdir("/proc"):
        if p.isdigit():
            try: rss += int(open(f"/proc/{p}/statm").read().split()[1]) * 4
            except (OSError, IndexError): pass
    ram = int(subprocess.run("du -skxc /run /var /root /home /etc /dev/shm 2>/dev/null | tail -1 | cut -f1", shell=True, capture_output=True, text=True).stdout)
    return m["MemFree"], m["Cached"], m["Slab"], rss, ram
D = "/tmp/leak"; os.makedirs(D, exist_ok=True)
def files():
    n = random.randrange(20); d = os.urandom(random.randrange(1, 700 << 10)); p = f"{D}/file{n}"
    with open(p + ".new", "wb") as f: f.write(d)
    os.rename(p + ".new", p); assert open(p, "rb").read() == d
def small():
    for i in range(20):
        p = f"{D}/s{i}"; open(p, "w").write("x" * random.randrange(5000)); os.fsync(os.open(p, 0)) if i == 0 else None; os.unlink(p)
def small2():
    for i in range(20):
        p = f"{D}/s{i}"
        with open(p, "w") as f: f.write("x" * random.randrange(5000))
        os.unlink(p)
def runs(): subprocess.run(["uptime"], stdout=subprocess.DEVNULL)
def cell(): subprocess.run(f"bwrap --ro-bind / / --bind {D} {D} --proc /proc --dev /dev --tmpfs /run -- sh -c 'echo a >{D}/again; echo b >/run/x; id >/dev/null'", shell=True, stdout=subprocess.DEVNULL)
srv = socket.create_server(("127.0.0.1", 0)); threading.Thread(target=lambda: [(lambda c: (c.sendall(c.recv(9999) * 50), c.close()))(srv.accept()[0]) for _ in iter(int, 1)], daemon=True).start()
count = 0
def cell_files():
    "files that stay on the disk"
    global count; count += 1
    subprocess.run(f"bwrap --ro-bind / / --bind {D} {D} --proc /proc --dev /dev --tmpfs /run -- sh -c 'mkdir -p {D}/{count}; cd {D}/{count}; for i in 1 2 3 4 5; do echo $i >file-$i; done'", shell=True, stdout=subprocess.DEVNULL)
def tcp():
    c = socket.create_connection(srv.getsockname()); c.sendall(b"x" * 999)
    while c.recv(99999): pass
    c.close()
def node(): subprocess.run(["node", "-e", f"require('fs').writeFileSync('{D}/n','x')"])
def append():
    with open(f"{D}/log", "a") as f: f.write("line\n" * 20)
ALL = dict(files=files, small2=small2, runs=runs, cell=cell, cell_files=cell_files, tcp=tcp, node=node, append=append)
SECONDS = int(sys.argv.pop(1)) if sys.argv[1:2] and sys.argv[1].isdigit() else 20; bad = 0
for name in ([a for a in sys.argv[1:] if a != "-v"] or ALL):
    f = ALL[name]
    for _ in range(5): f()
    os.sync(); time.sleep(.5); a = info(); n = 0; t = time.time()
    while time.time() < t + SECONDS: f(); n += 1
    os.sync(); time.sleep(1); b = info(); d = [y - x for x, y in zip(a, b)]
    print(f"{name:8} {n:6} times: free {d[0]:7} cached {d[1]:7} slab {d[2]:6} programs {d[3]:6} ramfiles {d[4]:5} | lost {-sum(d)} KB, {-sum(d) * 1024 / n:.0f} bytes each", flush=True); bad += -sum(d) > 3000
# Not all: the kernel's reserve, the page tables and Python itself need 24 MB.
a = info(); want = a[0] + a[1] + a[2] // 2 - (30 << 10); r = subprocess.run([sys.executable, "-c", f"import mmap; m = mmap.mmap(-1, {want} << 10, mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS); [m.__setitem__(i, 1) for i in range(0, {want} << 10, 4096)]"]); b = info()
print(f"squeeze  a program got {want >> 10} MB (status {r.returncode}); before it free {a[0] >> 10}, files {a[1] >> 10}, heap {a[2] >> 10} MB, after it free {b[0] >> 10}, files {b[1] >> 10}, heap {b[2] >> 10} MB")
if "-v" in sys.argv: print(open("/proc/slabinfo").read())
bad += r.returncode != 0 or b[2] > a[2] // 2 + (5 << 10); print("LEAK PASS" if not bad else "LEAK FAIL"); sys.exit(bad != 0)
