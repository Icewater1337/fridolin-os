#!/usr/bin/python3
# The encrypted part of a disk: what is there is what the standard says (Node's own
# AES computes it), nothing readable gets out, a wrong key gives nothing, and the
# registers that programs compute with survive. Overwrites the disk.
# usage: sealed.py [seconds]
import json, os, random, subprocess, sys, threading, time
def do(c):
    with open("/dev/store", "w") as f: f.write(c)
def need(ok, *what):
    if not ok: print("SEALED FAIL", *what); sys.exit(1)
def fails(f, *a):
    try: f(*a)
    except OSError: return
    need(False, "should not work:", a)
seconds = float(sys.argv[1]) if len(sys.argv) > 1 else 10; r = random.Random(7); FIRST = 256
def node(way, key, first, data):
    js = """const c=require('crypto'),b=[];process.stdin.on('data',x=>b.push(x)).on('end',()=>{const d=Buffer.concat(b),[w,k,f]=process.argv.slice(1),o=[];
for(let i=0;i<d.length/4096;i++){const n=Buffer.alloc(16);n.writeUInt32LE(+f+i);const x=c[w]('aes-256-xts',Buffer.from(k,'hex'),n);o.push(x.update(d.subarray(4096*i,4096*i+4096)),x.final())}process.stdout.write(Buffer.concat(o))})"""
    return subprocess.run(["node", "-e", js, way, key.hex(), str(first)], input=data, capture_output=True, check=True).stdout
raw = os.open("/dev/vda", os.O_RDWR); os.pwrite(raw, bytes(1 << 21), 0); key = r.randbytes(64)
fails(do, f"unlock vda {FIRST} {key.hex()[:-2]}"); do(f"unlock vda {FIRST} {key.hex()}"); fails(do, f"unlock vda {FIRST} {key.hex()}")
clear = os.open("/dev/vda-clear", os.O_RDWR); need(os.lseek(clear, 0, 2) == os.lseek(raw, 0, 2) - FIRST * 4096, "size")
# Against the standard, in both directions.
for at, n in ((0, 1), (1, 40), (1000, 256), (70000, 3)):
    b = r.randbytes(n * 4096); need(os.pwrite(clear, b, at * 4096) == len(b)); there = os.pread(raw, len(b), (at + FIRST) * 4096)
    need(there == node("createCipheriv", key, at, b), "not what the standard says, block", at); need(os.pread(clear, len(b), at * 4096) == b, "comes back differently")
    need(node("createDecipheriv", key, at, there) == b, "the other way round")
# What is before it can be written, the rest only through it.
need(os.pwrite(raw, b"head" * 1024, 4096) == 4096); fails(os.pwrite, raw, b"x" * 4096, FIRST * 4096); fails(do, "format vda erase"); fails(do, "open vda")
do("lock vda"); need(not os.path.exists("/dev/vda-clear"), "still open"); need(os.pwrite(raw, there, (at + FIRST) * 4096) == len(there), "cannot be written"); os.close(clear)
do(f"unlock vda {FIRST} {key.hex()}"); clear = os.open("/dev/vda-clear", os.O_RDWR); need(os.pread(clear, len(b), at * 4096) == b, "not the same after unlocking again")
# A file system on it, busy, while programs compute with all their registers.
do("format vda-clear erase"); do("open vda-clear"); do("create vda-clear:data"); os.makedirs("/s", exist_ok=True); do("mount vda-clear:data /s"); fails(do, f"unlock vda {FIRST} {key.hex()}"); fails(do, "lock vda")
marks = [b"SECRET%08d" % i for i in range(1000)]; stop = time.monotonic() + seconds; wrong = []; sums = 0; written = 0
def compute(k):
    global sums
    want = node("createCipheriv", key, k, bytes(4096 * 64)); js = "const c=require('crypto');for(;;){const h=c.createHash('sha512').update(Buffer.alloc(1<<20,%d)).digest('hex');console.log(h)}" % k
    p = subprocess.Popen(["node", "-e", js], stdout=subprocess.PIPE, text=True); first = p.stdout.readline()
    import hashlib
    if first.strip() != hashlib.sha512(bytes([k]) * (1 << 20)).hexdigest(): wrong.append("first")
    while time.monotonic() < stop:
        if p.stdout.readline() != first: wrong.append(k)
        sums += 1
    p.kill()
ts = [threading.Thread(target=compute, args=(k,)) for k in (1, 2, 3)]; [t.start() for t in ts]; have = {}
while time.monotonic() < stop:
    n = r.randrange(200); b = r.choice(marks) * r.randrange(1, 9000)
    with open(f"/s/{n}", "wb") as f: f.write(b); os.fsync(f.fileno())
    have[n] = b; written += len(b)
[t.join() for t in ts]; need(not wrong, "numbers of other programs changed", wrong[:5])
do("check vda-clear data"); do("close vda-clear"); do("open vda-clear"); do("mount vda-clear:data /s")
for n, b in have.items(): need(open(f"/s/{n}", "rb").read() == b, "file", n)
do("close vda-clear"); size = min(os.lseek(raw, 0, 2), 1 << 30)
for at in range(FIRST * 4096, size, 1 << 20):
    b = os.pread(raw, 1 << 20, at); need(b"SECRET" not in b and b"FOSDISK" not in b and all(b[i:i + 4] != b"FNOD" for i in range(0, len(b), 4096)), "readable on the disk at", at)
t = time.monotonic(); b = r.randbytes(1 << 20); [os.pwrite(clear, b, i << 20) for i in range(200)]; os.fsync(clear); w = 200 / (time.monotonic() - t); t = time.monotonic(); [os.pread(clear, 1 << 20, i << 20) for i in range(200)]; rd = 200 / (time.monotonic() - t)
t = time.monotonic(); [os.pwrite(raw, bytes(4096), 4096) for i in range(1)]; [os.pread(raw, 1 << 20, i << 20) for i in range(200)]; plain = 200 / (time.monotonic() - t)
print(f"SEALED PASS, {written >> 20} MB written, {sums} sums right meanwhile, writes {w:.0f} MB/s, reads {rd:.0f} MB/s, {plain:.0f} without")
