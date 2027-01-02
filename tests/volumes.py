#!/usr/bin/python3
# Volumes, snapshots and copies against a model in memory, then a disk that is
# full again and again. Needs "vm -cutdisk" (any small disk will do).
# usage: volumes.py [seconds] [first random number]
import errno, os, random, sys, time
def do(c):
    with open("/dev/store", "w") as f: f.write(c)
def need(ok, *what):
    if not ok: raise SystemExit("VOLUMES FAIL " + " ".join(map(str, what)))
def state():
    w = open("/dev/store").read().split(); need(w[w.index("state") + 2] == "good", "the disk", open("/dev/store").read()); return int(w[w.index("free") + 1]) + int(w[w.index("held") + 1])
def told(): global forgot; w = open("/dev/store").read().split(); forgot += int(w[w.index("forgot") + 1])
def fails(c, *codes):
    try: do(c)
    except OSError as e: need(e.errno in codes, c, e); return
    need(False, c, "should not work")
def wrong(d, want): # files that are not as they should be; one after the other, for memory is small
    out = set(want)
    for p, ds, fs in os.walk(d):
        for f in fs:
            n = f"{p}/{f}"[len(d):]; out.add(n)
            with open(f"{p}/{f}", "rb") as x:
                if x.read() == want.get(n): out.remove(n)
    return sorted(out)[:5]
seconds = float(sys.argv[1]) if len(sys.argv) > 1 else 30
seed = int(sys.argv[2]) if len(sys.argv) > 2 else random.randrange(1 << 30)
print("numbers from", seed, flush=True); r = random.Random(seed); start = time.monotonic()
do("format vda erase"); do("open vda"); do("create vda:one"); base = state(); numbers = forgot = 0
def path(v): return "/v/" + v
def mount(v): os.makedirs(path(v), exist_ok=True); do(f"mount vda:{v} {path(v)}")
vols = {"one": {}}; snaps = {}; origin = {}; mount("one"); steps = 0
def change(v):
    m = vols[v]; d = path(v)
    for _ in range(r.randrange(1, 25)):
        p = f"/{r.randrange(12)}/{r.randrange(9)}"; k = r.random()
        if k < .6:
            b = r.randbytes(r.choice([1, 500, 5000, 60000])); os.makedirs(os.path.dirname(d + p), exist_ok=True)
            if k < .3 and p in m:
                at = r.randrange(len(m[p]) + 1)
                with open(d + p, "r+b") as f: f.seek(at); f.write(b)
                m[p] = m[p][:at] + b + m[p][at + len(b):]
            else:
                with open(d + p, "wb") as f: f.write(b)
                m[p] = b
        elif p in m: os.unlink(d + p); del m[p]
def same(v, want, what):
    l = wrong(path(v), want); need(not l, what, v, "differs:", l)
def drop(v):
    do("unmount " + path(v)); do("delete vda:" + v); del vols[v]; origin.pop(v, 0)
while time.monotonic() - start < seconds * .6:
    k = r.random(); steps += 1; v = r.choice(list(vols)) if vols else None
    if not v:
        numbers += 1; v = f"new{numbers}"; do("create vda:" + v); vols[v] = {}; mount(v)
    elif k < .45: change(v)
    elif k < .6 and len(snaps) < 8:
        numbers += 1; s = f"{v}@{numbers}"; do(f"snapshot vda:{v} vda:{s}"); snaps[s] = dict(vols[v]); fails(f"snapshot vda:{v} vda:{s}", errno.EEXIST)
    elif k < .7 and snaps and len(vols) < 5:
        s = r.choice(list(snaps)); numbers += 1; n = f"copy{numbers}"; do(f"copy vda:{s} vda:{n}"); vols[n] = dict(snaps[s]); origin[n] = s; mount(n); same(n, vols[n], "copy of " + s)
    elif k < .85 and snaps:
        s = r.choice(list(snaps))
        if s in origin.values(): fails("delete vda:" + s, errno.EBUSY)
        else: do("delete vda:" + s); del snaps[s]
    elif k < .9:
        if any(s.startswith(v + "@") for s in snaps): do("unmount " + path(v)); fails("delete vda:" + v, errno.EBUSY); mount(v)
        else: drop(v)
    elif k < .93:
        numbers += 1; n = f"other{numbers}"; fails(f"rename vda:{v} vda:{n}", errno.EBUSY); do("unmount " + path(v))
        if any(s.startswith(v + "@") for s in snaps): fails(f"rename vda:{v} vda:{n}", errno.EBUSY); n = v
        else:
            len(vols) > 1 and fails(f"rename vda:{v} vda:{next(x for x in vols if x != v)}", errno.EEXIST); do(f"rename vda:{v} vda:{n}"); vols[n] = vols.pop(v); v in origin and origin.update({n: origin.pop(v)})
        mount(n); same(n, vols[n], "renamed")
    elif k < .97: same(v, vols[v], "volume")
    else:
        do("check vda data"); do("close vda"); do("open vda"); [mount(x) for x in vols]; [same(x, m, "opened again") for x, m in vols.items()]
do("check vda data")
while vols or snaps: # in any order that is possible
    for s in list(snaps):
        if s not in origin.values(): do("delete vda:" + s); del snaps[s]
    for v in list(vols):
        same(v, vols[v], "at the end")
        if not any(s.startswith(v + "@") for s in snaps): drop(v)
    do("check vda data")
need(base - state() <= 4, "blocks got lost:", base, "were free, now", state())
print(f"{steps} steps with volumes, {numbers} made, all space free again", flush=True)
# A file in very many pieces is removed in several rounds. Between them all is in order.
do("create vda:long"); mount("long")
with open(path("long/f"), "wb", 0) as f:
    for i in range(9000): os.pwrite(f.fileno(), b"x", 8192 * i)
os.sync(); os.unlink(path("long/f")); do("check vda"); do("check vda"); do("close vda"); do("open vda"); mount("long"); do("check vda")
do("unmount " + path("long")); do("delete vda:long"); do("check vda data"); need(base - state() <= 4, "blocks got lost:", base, "were free, now", state())
# Full. Nothing that was accepted may get lost, and deleting must always work.
do("create vda:full"); mount("full"); d = path("full"); have = {}; full = 0; n = 0
while time.monotonic() - start < seconds:
    while True:
        n += 1; p = f"/{n}"; b = r.randbytes(r.choice([10, 4096, 100000, 1000000]))
        try:
            with open(d + p, "wb", 0) as f:
                k = 0
                while k < len(b): k += f.write(b[k:])
            have[p] = b
        except OSError as e:
            need(e.errno == errno.ENOSPC, "writing to a full disk:", e); full += 1
            if os.path.exists(d + p): os.unlink(d + p)
            break
    for p in r.sample(list(have), min(5, len(have))): # changes of what is there: done or refused
        b = r.randbytes(5000)
        try:
            with open(d + p, "r+b", 0) as f: k = f.write(b)
            have[p] = b[:k] + have[p][k:]
        except OSError as e: need(e.errno == errno.ENOSPC, "changing on a full disk:", e)
    if full % 3 == 0: do("check vda data"); told(); do("close vda"); do("open vda"); mount("full")
    l = wrong(d, have); need(not l, "full disk: differs", l)
    for p in r.sample(list(have), r.choice([1, len(have) // 2, len(have)])): os.unlink(d + p); del have[p]
    state()
for p in have: os.unlink(d + p)
do("unmount " + d); do("delete vda:full"); do("check vda data"); need(base - state() <= 4, "blocks got lost:", base, "were free, now", state())
told(); need(forgot > 0 or "trim=0" not in open("/proc/cmdline").read(), "the disk was never told what is free")
print(f"VOLUMES PASS, {steps} steps, {full} times full, {forgot} free blocks forgotten")
