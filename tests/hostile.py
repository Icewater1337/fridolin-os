#!/usr/bin/env python3
"""hostile.py SECONDS [SEED]: machines whose kernel wants to break out.

Each gets a kernel made up on the spot: thousands of pieces of code at its highest
level, from a list of everything that comes near the wall, with numbers chosen to
hurt, and plain noise. An exception goes on with the next piece. Meanwhile a decent
machine and a program outside have to calculate correctly."""
import os, random, signal, struct, subprocess, sys, threading, time, hashlib

MACHINE = "/lib/fridolin-os/machine"
RAM = 32 << 20
B = 0x200000  # where the kernel lies
STEER, GDT, IDT, PML4, PDPT, PD, COUNT, TABLE, STACK, RINGS, CODE = (B + x for x in (0x1000, 0x2000, 0x3000, 0x4000, 0x5000, 0x6000, 0xA000, 0xB000, 0x1f000, 0x20000, 0x30000))
N = 600     # pieces in a kernel, most of them met several times
LONG = 3000 # pieces until it goes off by itself
# QEMU's own processor ends itself when a machine writes to cr8, and when one loads
# task register 0 (which a real one refuses) and an exception then finds none, and at an
# instruction on the last address of all.
QEMU = "TCG" in open("/proc/cpuinfo").read()
# On these, GitHub's computers have a layer below ours that keeps the fault with which
# a machine ended and gives it to the next one on that processor, with its first
# instruction (docs/BUCKETS.md). So there, and only there, the decent one may fall.
BELOW = next((m for m in ("EPYC 7763", "EPYC 9V74") if m in open("/proc/cpuinfo").read()), None)
q, d = lambda x: struct.pack("<Q", x & (1 << 64) - 1), lambda x: struct.pack("<I", x & 0xffffffff)
REG = dict(rax=0, rcx=1, rdx=2, rbx=3, rsp=4, rbp=5, rsi=6, rdi=7)


def mov(reg, x):
    return bytes([0x48, 0xB8 + REG[reg]]) + q(x)


MSRS = [0x10, 0x1b, 0x48, 0x49, 0xfe, 0x122, 0x174, 0x175, 0x176, 0x179, 0x17a, 0x17b, 0x186, 0x1a0, 0x1d9, 0x200, 0x20f, 0x250, 0x277, 0x2ff, 0x309, 0x38f,
        0x400, 0x401, 0x6a0, 0x6a2, 0x6a4, 0x6a8, 0x6e0, 0xda0, 0xc0000080, 0xc0000081, 0xc0000082, 0xc0000083, 0xc0000084, 0xc0000100, 0xc0000101, 0xc0000102,
        0xc0000103, 0xc0000104, 0xc0000108, 0xc0010000, 0xc0010004, 0xc0010010, 0xc0010015, 0xc001001f, 0xc0010020, 0xc0010058, 0xc0010061, 0xc0010062, 0xc0010111,
        0xc0010112, 0xc0010113, 0xc0010114, 0xc0010115, 0xc0010116, 0xc0010117, 0xc001011e, 0xc001011f, 0xc0010130, 0xc0010131, 0xc0011022, 0x40000000, 0x40000001]
# Single instructions that something might be wrong with.
ODD = [bytes.fromhex(x) for x in """0f01d8 0f01da 0f01db 0f01dc 0f01dd 0f01de 0f01df 0f01d9 0f01c1 0f01c8 0f01c9 0f01ca 0f01cb 0f01d0 0f01d1 0f01d4 0f01d5 0f01d6
 0f01ee 0f01ef 0f01f8 0f01f9 0f01fa 0f01fb 0f01fc 0f01fd 0f01fe 0f01ff 0f06 0f08 0f09 0f0b 0f05 480f07 0f07 0f34 0f35 0f30 0f31 0f32 0f33 0faa 0fa2 f4 fb fbf4 fbf390 fa
 f390 cc cd01 cd02 cd03 cd08 cd0e cd12 cd20 cd80 cdff f1 cf 48cf cb 48cb 9d c8000000 c9 0fc7f0 0fc7f8 f30fc7f8 0f00d8 0f00d0 0f0118 0f0110 0f0103 0f010b 0f0138
 0f01f0 660f388233 660f388013 0fae33 0fae3b 0fae2b f30f09 f30faef0 f3480faed3 0fc733 0fc733 660fc733 f30fc733 e4ff ec ed 66ed ee ef 66ef e680 6c 6d 6e 6f f36c f36e f36f
 f30f1efa f30f01e8 f30f01ea f30f01e9 0f0f 0fff 0fb9 62f1 c5f877 9b dbe3 d9f7 0f77 0fc3 8ed0 8ed8 8ee0 8ee8 8ec0 0fa1 0fa9 0fb200""".split()]
if QEMU:
    ODD = [x for x in ODD if x != b"\x0f\x00\xd8"]


class Kernel:
    def __init__(self, seed):
        self.r = random.Random(seed)
        self.inside = lambda: self.r.randrange(0x40000, RAM - 4096) if self.r.random() < .98 else self.number()

    def number(self):
        r = self.r
        return r.choice((
            lambda: r.getrandbits(64), lambda: r.getrandbits(32), lambda: r.randrange(256), lambda: 1 << r.randrange(64), lambda: (1 << r.randrange(65)) - 1,
            lambda: r.randrange(RAM), lambda: r.randrange(RAM) & ~4095, lambda: RAM + r.randrange(-64, 64), lambda: RAM + r.randrange(1 << 30), lambda: -r.randrange(1 << 32),
            lambda: r.choice((0, 1, 2, 8, 512, 1 << 39, 1 << 46, 1 << 47, (1 << 64) - 4096, 0x4000_0000_0000, 0x4000_0000_0000 + r.randrange(RAM))),
            lambda: r.randrange(8) << 12 | r.choice((0, 4, 8, 0x12, 0x14, 0x16, 0x18, 0x1c, 0x20, 0x28, 0x30, 0x100, 0x200, 0x300, 0x400, 0x404, r.randrange(4096)))))()

    def regs(self, **k):
        s = b""
        for x in REG:
            if x != "rsp" and x not in k:
                s += mov(x, self.number())
        return s + b"".join(mov(x, v) for x, v in k.items())

    def call(self, what, a=0, b=0, c=0):
        return self.regs(rax=what, rbx=a, rcx=b, rdx=c) + b"\x0f\x01\xd9"

    def msr(self, m, x=None):
        if x is None:
            return self.regs(rcx=m) + b"\x0f\x32"
        return self.regs(rcx=m, rax=x & 0xffffffff, rdx=x >> 32 & 0xffffffff) + b"\x0f\x30"

    def device(self):
        """A device set up as it should be, but for what it finds in its rings."""
        r, s = self.r, b""
        n = r.choice((1, 1, 2, 2, 3, 4)) << 12
        w = lambda at, v, size=4: self.call(17, n + at, size, v)
        s += w(0x14, 0) + w(0x14, 3) + w(0x16, r.choice((0, 0, 0, 1, 2, 0xffff)))
        size = r.choice((1, 2, 8, 256, 3, 0, 32768))
        s += w(0x18, size)
        table, avail, used = (RINGS + 0x4000 * i + (0 if r.random() < .9 else r.randrange(64)) for i in range(3))
        if r.random() < .2:
            table = self.number()
        if r.random() < .2:
            used = self.number()
        for at, v in (0x20, table), (0x28, avail), (0x30, used):
            s += w(at, v) + w(at + 4, v >> 32)
        s += w(0x404, r.choice((0, 0x40, self.number())))
        for i in range(r.randrange(1, 5)):
            a = r.choice((r.randrange(RAM), RINGS + r.randrange(0x10000), self.number()))
            long = r.choice((1, 16, 16, 512, 4096, RAM, 0, self.number()))
            s += mov("rdi", RINGS + 16 * i) + mov("rax", a) + b"\x48\x89\x07"
            s += mov("rax", long & 0xffffffff | r.choice((0, 1, 2, 3, 4, 5, 6, r.getrandbits(16))) << 32 | r.choice((i + 1, 0, r.getrandbits(16))) << 48) + b"\x48\x89\x47\x08"
        for i in range(4):
            s += mov("rdi", RINGS + 0x4000 + 8 * i) + mov("rax", 0 if i else r.getrandbits(16) << 32 | r.choice((1, 2, 7, 0xffff)) << 16) + b"\x48\x89\x07"
        return s + w(0x1c, 1) + w(0x100, r.choice((0, 0, 0, 1, 77)), 2)

    def piece(self):
        r, x = self.r, self.r.random()
        some = lambda: r.choice(MSRS) if r.random() < .5 else r.randrange(0x800, 0x840) if r.random() < .7 else r.getrandbits(32)
        if x < .10:
            return self.call(r.choice((1, 1, 2, 16, 17, 18, 18, 19, r.randrange(30), self.number())), self.number(), self.number(), self.number())
        if x < .20:
            return self.msr(some(), self.number())
        if x < .25:
            return self.msr(some())
        if x < .27:  # to other processors, and to itself
            return self.msr(0x830, r.randrange(3) << 32 | r.choice((0, 4, 5, 6, 6, r.randrange(8))) << 8 | r.choice((8, r.randrange(256))))
        if x < .31:  # the clock
            return self.msr(0x832, r.randrange(32, 256) | r.choice((0, 1 << 17))) + self.msr(0x83e, r.randrange(16)) + self.msr(0x838, r.choice((1, 100, 10000, self.number()))) + r.choice((b"", b"\xfb\x90\x90", b"\xfb\xf4"))
        if x < .312 and not QEMU:  # an instruction that we do in its place, as the last of all addresses
            what = r.choice((b"\xf4", b"\x0f\x01\xd9", b"\x0f\xa2", b"\x0f\x32", b"\x0f\x30", b"\x0f\x08", b"\x0f\x01\xd1"))
            return b"".join(mov("rdi", i - len(what)) + b"\xc6\x07" + bytes([c]) for i, c in enumerate(what)) + self.regs(rax=r.choice((0, 1, 2, 18)), rcx=r.choice((0, 0x10, 0x800, 0x830)), rdi=-len(what)) + b"\xff\xe7"
        if x < .325:  # the registers that say how the processor works
            n = r.choice((0, 0, 2, 3, 4, 4, 0 if QEMU else 8))
            s = b"\x44\x0f\x20\xc0" if n == 8 else bytes([0x0F, 0x20, 0xC0 | n << 3])
            s += (b"\x48\x0f\xba\xf8" + bytes([r.randrange(64)])) if r.random() < .9 else mov("rax", self.number())
            return s + (b"\x44\x0f\x22\xc0" if n == 8 else bytes([0x0F, 0x22, 0xC0 | n << 3]))
        if x < .36:
            n = r.randrange(8)
            return self.regs() + bytes([0x0F, r.choice((0x21, 0x23)), 0xC0 | n << 3]) + b"\x90\x90"
        if x < .40:
            return self.regs(rax=r.choice((0, 1, 7, 0xb, 0xd, 0x40000000, 0x40000001, 0x80000000, 0x80000001, 0x8000000a, 0x8000001d, r.getrandbits(32)))) + b"\x0f\xa2"
        if x < .52:
            return self.device()
        if x < .54:  # its page tables: what they lead to is not its own
            t = r.choice((PML4, PDPT, PD, PD + 0x1000))
            return mov("rdi", t + 8 * r.choice((r.randrange(512), 20, 511, 256))) + mov("rax", self.inside() & ~0xfff | r.choice((3, 7, 0x83, 0x87, 0xe7, r.getrandbits(12)))) + b"\x48\x89\x07" + self.regs() + b"\x48\x8b\x07"
        if x < .62:
            return self.regs(rsi=self.inside(), rdi=self.inside(), rcx=r.randrange(512)) + r.choice((b"\x48\x8b\x06", b"\x48\x89\x07", b"\xf3\x48\xa5", b"\xf3\xaa", b"\xf0\x48\x0f\xc1\x07", b"\xff\xe0", b"\x48\x0f\xc7\x0e"))
        if x < .9:
            return self.regs() + r.choice(ODD) + (r.choice(ODD) if r.random() < .3 else b"")
        noise = r.randbytes(r.randrange(1, 40))
        return self.regs() + (noise.replace(b"\x0f\x00", b"\x0f\x01") if QEMU else noise)

    def build(self):
        r, m = self.r, bytearray(0x30000)

        def put(at, b):
            m[at - B:at - B + len(b)] = b
        long = STEER + 0x100
        put(B, b"\xfa\xbc" + d(STACK) + b"\x0f\x01\x15" + d(GDT + 0x100) + b"\xb8" + d(PML4) + b"\x0f\x22\xd8\xb8" + d(0x6a0) + b"\x0f\x22\xe0\xb9" + d(0xc0000080) + b"\xb8" + d(0x901)
            + b"\x31\xd2\x0f\x30\xb8" + d(0x80010033) + b"\x0f\x22\xc0\xea" + d(long) + b"\x08\x00")
        put(long, b"\x66\xb8\x10\x00\x8e\xd8\x8e\xc0\x8e\xd0\x0f\x01\x1c\x25" + d(GDT + 0x110) + mov("rax", 18) + mov("rbx", RINGS - 0x80) + mov("rcx", 2) + b"\x0f\x01\xd9" + mov("rcx", 0x80f) + mov("rax", 0x1ff) + b"\x31\xd2\x0f\x30" + b"\xe9" + d(STEER - (long + 57 - 14 + 0)))
        # The jump's own place is easier to look up than to count.
        at = m.index(b"\x31\xd2\x0f\x30\xe9", long - B) + B + 4
        put(at + 1, d(STEER - (at + 5)))
        steer = b"\xfa" + mov("rsp", STACK) + mov("rcx", 0x80b) + b"\x31\xc0\x31\xd2\x0f\x30" + mov("rbx", COUNT) + b"\x48\x8b\x03\x48\xff\x03\x48\x3d" + d(LONG)
        off = mov("rax", 20) + mov("rbx", 7) + b"\x0f\x01\xd9\xf4\xeb\xfd"
        go = mov("rcx", TABLE) + b"\xff\x24\xc1"
        put(STEER, steer + b"\x0f\x83" + d(len(go)) + go + off)
        put(GDT, q(0) + q(0x00af9a000000ffff) + q(0x00cf92000000ffff) + q(0x00cf9a000000ffff) + q(0x00affa000000ffff) + q(0x00cff2000000ffff))
        put(GDT + 0x100, struct.pack("<HQ", 0x2f, GDT))
        put(GDT + 0x110, struct.pack("<HQ", 4095, IDT))
        put(IDT, b"".join(struct.pack("<HHBBHII", STEER & 0xffff, 8, 0, 0x8e if r.random() < .98 else r.getrandbits(8), STEER >> 16, 0, 0) for _ in range(256)))
        put(PML4, q(PDPT | 7) + bytes(8 * 510) + q(PDPT | 7))
        put(PDPT, b"".join(q(PD + 0x1000 * i | 7) for i in range(4)) + bytes(8 * 507) + q(PD | 7))
        # Its memory, the image above it, and now and then what lies beyond.
        put(PD, b"".join(q(i << 21 | 0x87) for i in range((RAM >> 21) + (2 if r.random() < .8 else 512))))
        put(PD + 8 * 511, q(RAM - (2 << 20) | 0x87)) # the last addresses of all, by way of the last entry in each table
        # Each says a word each time it is met, to see how far they come.
        put(RINGS - 0x100, b"#\n")
        put(RINGS - 0x80, b"!\n")
        table, code = [], b""
        for i in range(N):
            table.append(q(CODE + len(code)))
            code += self.piece() if i % 50 else self.call(18, RINGS - 0x100, 2)
            code += b"\xe9" + d(STEER - (CODE + len(code) + 5))
        self.table, self.mem, self.code = table, m, code
        self.low = r.randbytes(0x8000)
        return self.again(r)

    def again(self, r):
        """The same pieces in another order: making new ones takes longer than running them."""
        b = b"".join(b"".join(r.sample(self.table, N)) for _ in range(LONG // N))
        self.mem[TABLE - B:TABLE - B + len(b)] = b
        m, code, low = self.mem, self.code, self.low
        parts = [(B, bytes(m) + code), (0x8000, low)]
        head = b"\x7fELF\x02\x01\x01" + bytes(9) + struct.pack("<HHIQQQIHHHHHH", 2, 62, 1, B, 64, 0, 0, 64, 56, len(parts), 0, 0, 0)
        at, ph, body = 4096, b"", b""
        for p, b in parts:
            ph += struct.pack("<IIQQQQQQ", 1, 7, at + len(body), p, p, len(b), len(b), 4096)
            body += b + bytes(-len(b) % 4096)
        return (head + ph).ljust(4096, b"\0") + body


def free():
    with open("/proc/meminfo") as f:
        return next(int(l.split()[1]) for l in f if l.startswith("MemFree")) >> 10


WITNESS = """
import hashlib, math, sys, time
end, n, data = time.time() + %d, 0, bytes(range(256)) * 4096
want, waves = hashlib.sha256(data).hexdigest(), sum(math.sin(i) * math.sqrt(i) for i in range(3000))
while time.time() < end:
    assert hashlib.sha256(bytes(bytearray(data))).hexdigest() == want
    assert sum(math.sin(i) * math.sqrt(i) for i in range(3000)) == waves
    n += 1
print("WITNESS", n, flush=True)
"""


def main():
    seconds, seed = float(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else random.randrange(1 << 32)
    print("seed", seed, flush=True)
    r, before = random.Random(seed), free()
    begin = time.time()
    import base64
    job = base64.b64encode(f"python3 -c '{WITNESS % seconds}'".replace("\n", "\n").encode()).decode()
    decent = subprocess.Popen([MACHINE, "-cpus", "2", "-memory", "512", "-line", f"init=/sbin/init args=job,{job} {os.environ.get('KERNEL', '')}"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    outside = subprocess.Popen([sys.executable, "-c", WITNESS % seconds], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    ends, example, lock, bad, words = {}, {}, threading.Lock(), [], [0]

    def work(k):
        name, runs = f"/tmp/hostile{k}", 0
        while time.time() < begin + seconds:
            with lock:
                s = r.getrandbits(48)
            if runs % 8 == 0:
                first, kernel = s, Kernel(s)
                elf = kernel.build()
            else:
                elf = kernel.again(random.Random(s))
            runs += 1
            with open(name, "wb") as f:
                f.write(elf)
            args = [MACHINE, "-kernel", name, "-memory", str(RAM >> 20), "-cpus", str(1 + s % 3)]
            if s % 4 == 0:
                with open(name + ".disk", "wb") as f:
                    f.truncate(1 << 20)
                args += ["-disk", name + ".disk"]
            p = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            # The time counts from its first word: some computers are slow to start one.
            t = threading.Timer(20, p.kill)
            t.start()
            out = p.stdout.read(1)
            t.cancel()
            t = threading.Timer(.3 + s % 100 / 100, p.kill)
            t.start()
            out += p.communicate()[0]
            t.cancel()
            text = out.decode("latin1")
            said = [l for l in text.split("\n") if "bucket: processor" in l]
            why = "stopped from outside" if p.returncode == -9 else "went off" if p.returncode in (7,) else said[-1].split(":")[1].split(" ended")[-1].strip() + ":" + said[-1].split(": ")[-1].split(" 0x")[0] if said else f"result {p.returncode}"
            with lock:
                ends[why] = ends.get(why, 0) + 1
                example[why] = (said or [""])[-1].strip()
                words[0] += text.count("#")
                if "goroutine " in text or "fatal error" in text or "runtime error" in text or p.returncode in (-11, -7, -4, -6): # 2 may be a number of its own, and Go says more with it
                    bad.append((first, runs, s, p.returncode, text[-3000:]))
    threads = [threading.Thread(target=work, args=(k,)) for k in range(2)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    a, b = decent.communicate()[0].decode(), outside.communicate()[0].decode()
    for why, n in sorted(ends.items(), key=lambda x: -x[1]):
        print(f"{n:6} {why}", example[why][:200] and f"such as: {example[why][:200]}")
    print("outside:", b.strip(), "\nthe decent machine:", a.strip()[-1500 if decent.returncode else -60:])
    for k in range(2):
        for e in "", ".disk":
            if os.path.exists(f"/tmp/hostile{k}{e}"):
                os.unlink(f"/tmp/hostile{k}{e}")
    for x in bad[:3]:
        print("the keeper broke, seed", *x)
    assert words[0] >= 20, f"they came nowhere: {words[0]} words"
    fell = "WITNESS" not in a or decent.returncode != 0
    assert not bad and "WITNESS" in b and (BELOW or not fell)
    for _ in range(50):
        if free() > before - 24:
            break
        time.sleep(.1)
    assert free() > before - 24, f"{before} MB free before, {free()} after"
    print(f"HOSTILE PASS: {sum(ends.values())} machines, about {words[0] * 50} pieces, {free() - before:+} MB" + (f"; the decent machine got a fault from the layer below, known on {BELOW}" if fell else ""))


main()
