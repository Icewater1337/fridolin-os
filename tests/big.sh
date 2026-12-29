#!/bin/bash
# Our file system with files larger than memory, with programs that run from
# it, and with many processes at once. Needs a disk vda.
set -eu; tell() { echo "$1" > /dev/store; }
tell "format vda erase"; tell "open vda"; tell "create vda:big"; mkdir -p /big; tell "mount vda:big /big"; cd /big
cat > big.py <<'P'
import hashlib, mmap, os, random, sys, time
P = 4096; mb = int(sys.argv[1]); n = mb << 8; t = time.monotonic()
def page(i, k=0): return hashlib.blake2b(b"%d %d" % (i, k)).digest() * 64
with open("file", "wb") as f:
    for i in range(0, n, 256): f.write(b"".join(page(j) for j in range(i, i + 256)))
    f.flush(); os.fsync(f.fileno())
a = time.monotonic()
with open("file", "rb") as f:
    for i in range(n):
        if f.read(P) != page(i): sys.exit(f"page {i} is wrong")
b = time.monotonic(); r = random.Random(1); new = {}
with open("file", "r+b") as f, mmap.mmap(f.fileno(), 0) as m:
    for _ in range(3000): # through memory and through the file, both see the same
        i = r.randrange(n)
        if r.random() < .5: new[i] = 1; m[i * P:i * P + P] = page(i, 1)
        elif os.pread(f.fileno(), P, i * P) != page(i, new.get(i, 0)): sys.exit(f"page {i} is wrong after changes")
    m.flush()
    for i in range(n):
        if m[i * P:i * P + P] != page(i, new.get(i, 0)): sys.exit(f"mapped page {i} is wrong")
print(f"{mb} MB: written in {a - t:.1f} s, read {b - a:.1f} s, mapped {time.monotonic() - b:.1f} s", flush=True)
P
python3 big.py 500; tell "check vda data"; rm file
# Programs and their libraries from this disk, with too little memory for all.
mkdir root; for d in bin sbin lib lib64; do [ ! -L /$d ] || cp -P /$d root/; done; cp -a /usr root/ 2>/dev/null || true
diff -rq --no-dereference /usr/lib root/usr/lib; chroot root /usr/bin/env python3 -c 'print("python from the disk:", sum(range(10)))' || root/usr/bin/git --version
# Many at once: each with files of its own, all with one that grows.
cat > many.py <<'P'
import os, random, sys
me = int(sys.argv[1]); r = random.Random(me); d = f"p{me}"; os.mkdir(d); have = {}; log = os.open("log", os.O_CREAT | os.O_APPEND | os.O_WRONLY)
for k in range(400):
    n = f"{d}/{r.randrange(30)}"; c = r.random()
    if c < .5: have[n] = r.randbytes(r.choice([10, 5000, 200000])); open(n, "wb").write(have[n])
    elif c < .6 and n in have: os.rename(n, n + "x"); os.rename(n + "x", n)
    elif c < .75 and n in have: os.unlink(n); del have[n]
    elif n in have and open(n, "rb").read() != have[n]: sys.exit(f"{n} is wrong")
    if c < .1: f = os.open(d, os.O_RDONLY); os.fsync(f); os.close(f)
    os.write(log, b"%d %d\n" % (me, k))
for n, b in have.items():
    if open(n, "rb").read() != b: sys.exit(f"{n} is wrong at the end")
P
pids=(); for i in $(seq 8); do python3 many.py $i & pids+=($!); done
for i in 1 2 3; do sleep 0.3; tell "snapshot vda:big vda:big@$i"; done
for p in "${pids[@]}"; do wait $p; done
[ "$(sort -u log | wc -l)" = 3200 ] && [ "$(wc -l < log)" = 3200 ]
for i in $(seq 8); do [ "$(awk -v i=$i '$1==i {if ($2!=n+0) exit 1; n++}' log; echo $?)" = 0 ]; done
find . -type f -print0 | sort -z | xargs -0 sha256sum > /tmp/before; cd /; tell "check vda"; tell "close vda"; tell "open vda"; tell "mount vda:big /big"; cd /big
sha256sum --quiet -c /tmp/before; cd /; tell "check vda data"; cat /dev/store; echo "BIG PASS"
