#!/usr/bin/python3
# A program that goes step by step through itself, as debuggers do and Windows does to look
# at its processor: after each instruction an exception. In a virtual machine that has to go
# on for those instructions that the machine's keeper carries out (cpuid), and for the one
# that asks for the exception itself (icebp): once each, never twice, never without end.
import ctypes, mmap, os, struct, sys
C = ctypes.CDLL(None, use_errno=True)
code = mmap.mmap(-1, 8192, prot=mmap.PROT_READ | mmap.PROT_WRITE | mmap.PROT_EXEC); at = ctypes.addressof(ctypes.c_char.from_buffer(code))
seen = mmap.mmap(-1, 4096); there = ctypes.addressof(ctypes.c_char.from_buffer(seen))
def put(where, b): code[where:where + len(b)] = b; return at + where
# rax = there; rcx = [rax]; if rcx >= 64: exit_group(99); [rax + 8 * rcx + 8] = the next instruction; [rax] += 1; ret
handler = put(4096, b"\x48\xb8" + struct.pack("<Q", there) + bytes.fromhex("48 8b 08  48 83 f9 40  73 10  48 8b b2 a8 00 00 00  48 89 74 c8 08  48 ff 00  c3  bf 63 00 00 00  b8 e7 00 00 00  0f 05"))
program = [("53", 0), ("9c", 0), ("81 0c 24 00 01 00 00", 0), ("9d", 0),   # push rbx; the flag for steps goes on
           ("31 c0", 1), ("31 c9", 1), ("0f a2", 1), ("90", 1), ("f1", 1), ("90", 1),  # xor eax, eax; xor ecx, ecx; cpuid; nop; icebp; nop
           ("8c d0", 1), ("8e d0", None), ("f1", 1), ("90", 1),            # mov eax, ss; mov ss, eax: after this one there is no exception, says the manual
           ("9c", 1), ("81 24 24 ff fe ff ff", 1), ("9d", 1), ("5b", 0), ("c3", 0)]  # and off again
# Is KVM the layer below, on a processor of AMD? It has this very mistake with icebp.
below = ctypes.CFUNCTYPE(ctypes.c_uint32)(put(2048, bytes.fromhex("53  b8 00 00 00 40  0f a2  89 d8  5b c3")))() # cpuid's word for who that is
if struct.pack("<I", below) == b"KVMK": print("on KVM: without icebp"); program = [("90" if h == "f1" else h, n) for h, n in program]
text, want, may = b"", [], set()
for h, n in program:
    text += bytes.fromhex(h)
    if n: want.append(len(text))
    if n is None: may.add(len(text))
f = put(0, text); C.signal(5, ctypes.c_void_p(handler))
for _ in range(3):
    seen[:8] = bytes(8)
    pid = os.fork()
    if pid == 0: ctypes.CFUNCTYPE(None)(f)(); os._exit(0)
    end = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    n = min(struct.unpack("<Q", seen[:8])[0], 64); got = [x - at for x in struct.unpack(f"<{n}Q", seen[8:8 + 8 * n])]
    print(f"stopped after {got}, exit status {end}", flush=True)
    if end or [x for x in got if x not in may] != want: sys.exit(f"SINGLE FAIL: not after {want}")
print("SINGLE PASS")
