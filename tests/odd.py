#!/usr/bin/python3
# Impossible addresses in every place from which the processor itself takes
# one. The program may fail or die, the system may not. fuzz.py found the first
# one by chance: clone with such an address for a thread's own memory.
import ctypes, mmap, os, platform, signal, struct, sys, tempfile, time
C = ctypes.CDLL(None, use_errno=True); X86 = platform.machine() == "x86_64"
BAD = [1, 4095, 2**31, 2**46 + 1, 2**47 - 1, 2**47, 2**48 - 1, 2**48, 2**52, 2**55, 2**56, 2**62, 2**63 - 1, 2**63, 2**63 + 8, 2**64 - 2**47, 2**64 - 2**47 - 1, 0xffffffff80100000, 0xffff000040080000, 2**64 - 4096, 2**64 - 1]
N = dict(clone=56, action=13, robust=273, tid=218, rseq=334, prctl=158, stack=131) if X86 else dict(clone=220, action=134, robust=99, tid=96, rseq=293, stack=132)
def call(n, *a):
    r = C.syscall(ctypes.c_long(N[n]), *[ctypes.c_ulong(x) for x in a], *[ctypes.c_ulong(0)] * (6 - len(a)))
    return r if r >= 0 else -ctypes.get_errno()
code = mmap.mmap(-1, 8192, prot=mmap.PROT_READ | mmap.PROT_WRITE | mmap.PROT_EXEC); at = ctypes.addressof(ctypes.c_char.from_buffer(code))
held = []
def kept(b, n):
    "memory that stays until the end"
    held.append(ctypes.create_string_buffer(b, n)); return ctypes.addressof(held[-1])
def put(where, b): code[where:where + len(b)] = b; return at + where
if X86: back = put(0, b"\xb8\x0f\0\0\0\x0f\x05")                            # mov eax, 15; syscall
else: back = put(0, struct.pack("<2I", 0xd2801168, 0xd4000001))               # mov x8, 139; svc 0
def changer(offset, v):
    "a signal handler that writes v into what is restored after it"
    if X86: return put(64, b"\x48\xb8" + struct.pack("<Q", v) + b"\x48\x89\x82" + struct.pack("<I", offset) + b"\xc3") # mov rax, v; mov [rdx + offset], rax; ret
    w = [0xd2800003 | (v >> 16 * k & 0xffff) << 5 | k << 21 | (0x20000000 if k else 0) for k in range(4)]              # mov/movk x3, v
    p = put(64, struct.pack("<6I", *w, 0xf9000043 | offset // 8 << 10, 0xd65f03c0)); C.__clear_cache(ctypes.c_void_p(p), ctypes.c_void_p(p + 24)) if hasattr(C, "__clear_cache") else None; return p
def on(sig, handler, flags=0): return call("action", sig, kept(struct.pack("<4Q", handler, 0x04000004 | flags, back, 0), 32), 0, 8)
def child(f):
    pid = os.fork()
    if pid == 0:
        try: f()
        except BaseException as e: print(e, flush=True); os._exit(99)
        os.sched_yield(); time.sleep(.001); os._exit(0)
    st = os.waitpid(pid, 0)[1]; return os.waitstatus_to_exitcode(st)
seen = {}
TOP = 2**56 if X86 and " la57 " in open("/proc/cpuinfo").read() else 2**47 # newer processors have larger addresses; only Linux uses them
def go(name, f, *right):
    r = child(f); seen.setdefault(name, []).append(r); assert not right or r in right, (name, r)
for v in BAD:
    def thread_memory():
        r = call("clone", 0x80000 | 17, 0, 0, 0, *((0, v) if not X86 else (v, 0))[::1 if X86 else -1])
        if r == 0: os._exit(0)
        if r > 0: os.waitpid(r, 0)
        if X86: os._exit(0 if (r == -1) == (v >= TOP - 4096) else 98)
    go("thread memory", thread_memory, 0, -11)
    if X86:
        for which in (0x1001, 0x1002): go("segment", lambda: call("prctl", which, v), 0, -11)
    go("handler", lambda: (on(10, v), os.kill(os.getpid(), 10)), *((0,) if v == 1 else (-11, -4, -7, -5))) # 1: ignore it
    go("restorer", lambda: (call("action", 10, kept(struct.pack("<4Q", put(128, b"\xc3" if X86 else struct.pack("<I", 0xd65f03c0)), 0x04000004, v, 0), 32), 0, 8), os.kill(os.getpid(), 10)))
    places = (("next instruction", 168), ("stack", 160), ("flags", 176), ("segments", 184), ("vector registers", 224)) if X86 else (("next instruction", 440), ("stack", 432), ("flags", 448))
    for name, o in places: go(name, lambda: (on(10, changer(o, v)), os.kill(os.getpid(), 10)))
    go("signal stack", lambda: (call("stack", kept(struct.pack("<QiiQ", v, 0, 0, 8192), 24), 0), on(10, back, 0x08000000), os.kill(os.getpid(), 10)))
    go("list of locks", lambda: call("robust", v, 24), 0); go("place for the end", lambda: call("tid", v)); go("place for the processor", lambda: call("rseq", v & ~31, 32, 0, 0x53053053))
    def program():
        b = bytearray(open("/bin/true", "rb").read()); b[24:32] = struct.pack("<Q", v); n = tempfile.mktemp(); open(n, "wb").write(b); os.chmod(n, 0o755); os.execv(n, ["x"])
    go("start of a program", program)
for k, l in seen.items(): print(f"{k:26}", *l)
print("ODD PASS")
