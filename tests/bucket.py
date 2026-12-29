#!/usr/bin/env python3
"""What a bucket's machine has to keep to, seen from the system it runs on."""
import base64, os, re, subprocess, sys, time

MACHINE = "/lib/fridolin-os/machine"
KERNEL = os.environ.get("KERNEL", "")


def start(job, *more, memory=1024, cpus=2, kernel=""):
    line = f"init=/sbin/init args=job,{base64.b64encode(job.encode()).decode()} {KERNEL} {kernel}"
    return subprocess.Popen([MACHINE, "-cpus", str(cpus), "-memory", str(memory), *more, "-line", line], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")


def said(p, word, seconds=60):
    """Reads until a line says the word."""
    end, seen = time.time() + seconds, ""
    while time.time() < end:
        l = p.stdout.readline()
        seen += l
        if word in l:
            return seen
        if not l:
            break
    raise AssertionError(f"no {word!r} in {seen!r}")


def resident(pid):
    with open(f"/proc/{pid}/statm") as f:
        return int(f.read().split()[1]) >> 8


def free():
    with open("/proc/meminfo") as f:
        return next(int(l.split()[1]) for l in f if l.startswith("MemFree")) >> 10


def memory_comes_back():
    p = start("""echo READY; read x </dev/null; sleep 1; python3 -c '
import time
b = bytearray(600 << 20)
for i in range(0, len(b), 4096): b[i] = 1
print("FULL", flush=True); time.sleep(2)
del b
print("EMPTY", flush=True); time.sleep(6)
b = bytearray(300 << 20)
assert not any(b)
print("AGAIN", flush=True)'""")
    said(p, "READY")
    small = free()
    said(p, "FULL")
    full = free()
    said(p, "EMPTY")
    for _ in range(50):
        if free() > small - 100:
            break
        time.sleep(.1)
    after = free()
    print(f"     {small} MB free at first, {full} when it had much, {after} afterwards")
    assert small - full > 550 and after > small - 100
    said(p, "AGAIN")
    assert p.wait() == 0


def its_kernel_breaks():
    """One panics, others and the system do not care."""
    good = start("for i in 1 2 3 4 5 6 7 8; do echo $((i * i)); sleep .3; done; echo FINE")
    bad = start("sleep 20; echo STILL", kernel="panic=1")
    out = bad.communicate(timeout=60)[0]
    assert "KERNEL PANIC" in out and "STILL" not in out and bad.returncode == 101, (out, bad.returncode)
    assert "FINE" in said(good, "FINE") and good.wait() == 0


def killed_at_any_moment():
    before = free()
    for i in range(12):
        p = start("while :; do head -c 30000000 /dev/zero | sha256sum; done", memory=256)
        time.sleep(.05 * i)
        p.kill()
        p.wait()
    for _ in range(30):
        if free() > before - 24:
            break
        time.sleep(.1)
    assert free() > before - 24, (before, free())


def stopped_and_continued():
    """A bucket that stands still for a while goes on as if nothing had been."""
    p = start("echo READY; for i in $(seq 1 20); do sleep .1; done; date +%s; echo DONE")
    said(p, "READY")
    os.kill(p.pid, 19)
    time.sleep(1.5)
    os.kill(p.pid, 18)
    out = said(p, "DONE")
    now = int(re.search(r"\d{9,}", out).group())
    assert abs(now - time.time()) < 3, (now, time.time())
    assert p.wait() == 0


def many_at_once():
    n = 12
    before, t = free(), time.time()
    l = [start(f"echo $(({i} * 1000 + 7)); sleep 2", memory=256, cpus=1) for i in range(n)]
    time.sleep(1)
    for i, p in enumerate(l):
        out = p.communicate(timeout=100)[0]
        assert str(i * 1000 + 7) in out and p.returncode == 0, out
    print(f"     {n} machines came and went in {time.time() - t:.1f} s")


if __name__ == "__main__":
    tests = [f for n, f in list(globals().items()) if callable(f) and getattr(f, "__module__", "") == "__main__" and n not in ("start", "said", "resident", "free")]
    for f in tests:
        if len(sys.argv) > 1 and f.__name__ not in sys.argv[1:]:
            continue
        t = time.time()
        f()
        print(f"ok   {f.__name__:28} {(time.time() - t) * 1000:8.0f} ms", flush=True)
    print("BUCKET PASS")
