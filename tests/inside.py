#!/usr/bin/env python3
# fridolin's own tests and its brains in cells, inside our system. Runs on the
# computer: tests/inside.py ARCH [brains] [PACKAGE...] (make fridolin-inside).
# Two machines at a time (JOBS); without names, everything.
import os, re, subprocess, sys, threading, time
os.chdir(os.path.dirname(os.path.abspath(__file__)) + "/.."); arch, only = sys.argv[1], sys.argv[2:]
folder = f"out/inside-{arch}"; os.makedirs(folder, exist_ok=True); slow = 1 if arch == "arm64" else 6 # emulated on the Mac
ai = subprocess.Popen([sys.executable, "tests/claude-run/mock.py", "0"], stdout=subprocess.PIPE, text=True); port = ai.stdout.readline().strip()
packages = open(f"out/fridolin-tests-{arch}/list").read().split()
jobs = [("brains", f"MOST={60 if slow == 1 else 1500} python3 /tests/brains.py http://10.0.2.2:{port}")]
# The largest package in three parts. Left out: TestSmoke builds fridolin and
# needs Go (brains.py does what it does); TestMoveCoreFromChat takes a slow disk
# for granted and fails on a real Linux too, if /tmp is in memory (10 of 12).
for n, part in enumerate(("[A-F]", "[G-R]", "([S-Z]|[^A-Z])")):
    jobs.append((f"app-{n + 1}", f"LEAVE='^(TestSmoke|TestMoveCoreFromChat)$' RUN='^Test{part}' /tests/fridolin-tests.sh internal/app"))
rest = [p for p in packages if p != "internal/app"]
jobs += [(f"rest-{n + 1}", "/tests/fridolin-tests.sh " + " ".join(rest[n::3])) for n in range(3)]
if only: jobs = [j for j in jobs if j[0] in only] + [(p.replace("/", "-"), "/tests/fridolin-tests.sh " + p) for p in only if p in packages]
bad = []; lock = threading.Lock(); todo = iter(jobs)

def work():
    while True:
        with lock: j = next(todo, None)
        if not j: return
        t = time.time(); log = f"{folder}/{j[0]}.log"
        with open(log, "w") as f:
            subprocess.run(["out/vm", "-arch", arch, "-mem", "5G", "-image", f"out/{'brains' if j[0] == 'brains' else 'inside'}-{arch}.img", "-net", "user", "-up", "-time", str(500 * slow),
                            "-job", f"export EACH={240 * slow} AGAIN={'1' * (slow > 1)}; {j[1]}"], stdin=subprocess.DEVNULL, stdout=f, stderr=f)
        said = open(log, errors="replace").read(); ok = re.search(r"^(BRAINS|FRIDOLIN TESTS) PASS", said, re.M) is not None
        n = sum(map(int, re.findall(r": (\d+) passed", said)))
        with lock:
            print(f"{'ok  ' if ok else 'FAIL'}  {j[0]:<10} {time.time() - t:4.0f} s" + (f"  {n} tests passed" if n else ""), flush=True)
            for l in re.findall("only when alone: .*", said): print("        " + l)
            if not ok: bad.append(j[0]); print("\n".join(l[:300] for l in said.split("\n") if not l.startswith("ok"))[-3000:])

threads = [threading.Thread(target=work) for _ in range(int(os.environ.get("JOBS", 2)))]
for t in threads: t.start()
for t in threads: t.join()
ai.kill(); print("INSIDE PASS" if not bad else f"INSIDE FAIL {bad}"); sys.exit(bool(bad))
