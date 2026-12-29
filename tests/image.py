# The program image never changes, whatever is done to its files: they are shared
# with buckets. Who writes gets a copy, and everybody else who has the file open
# or mapped sees what was written.
import ctypes, mmap, os

def ok(what, yes):
    print(("ok   " if yes else "FAIL ") + what); global bad; bad += not yes
bad = 0
files = sorted((os.path.getsize(os.path.join(d, f)), os.path.join(d, f)) for d, _, fs in os.walk("/usr/lib/python3.11/test") for f in fs if f.startswith("test_") and f.endswith(".py"))
files = [p for n, p in files if n > 3 * 4096][:8]
assert len(files) == 8, files

# Written in the middle: only there, and seen by all.
p = files[0]; was = open(p, "rb").read(); f = os.open(p, os.O_RDWR)
early = mmap.mmap(f, 0, mmap.MAP_SHARED, mmap.PROT_READ); own = mmap.mmap(f, 0, mmap.MAP_PRIVATE, mmap.PROT_READ | mmap.PROT_WRITE)
early[:]; own[4096] = 1
os.pwrite(f, b"HELLO", 5000)
want = was[:5000] + b"HELLO" + was[5005:]
ok("a write is seen by reading", open(p, "rb").read() == want)
ok("and in a shared map made before", early[:] == want)
ok("a private page keeps what it had", own[4097:8192] == was[4097:8192] and own[4096] == 1)
# Through a map.
p = files[1]; was = open(p, "rb").read(); f = os.open(p, os.O_RDWR)
early = mmap.mmap(f, 0, mmap.MAP_SHARED, mmap.PROT_READ); early[:]
m = mmap.mmap(f, 0); m[8192:8195] = b"abc"; want = was[:8192] + b"abc" + was[8195:]
ok("a write through a map is seen by reading", open(p, "rb").read() == want)
ok("and in a map made before", early[:] == want)
# Shorter, longer again, holes, more at the end.
p = files[2]; was = open(p, "rb").read()
os.truncate(p, 5000); os.truncate(p, 9000)
ok("cut and grown: zeros", open(p, "rb").read() == was[:5000] + bytes(4000))
p = files[3]; was = open(p, "rb").read()
with open(p, "ab") as g: g.write(b"x" * 9000)
ok("more at the end", open(p, "rb").read() == was + b"x" * 9000)
p = files[4]; was = open(p, "rb").read(); f = os.open(p, os.O_RDWR)
libc = ctypes.CDLL(None, use_errno=True)
libc.fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_long, ctypes.c_long]
r = libc.fallocate(f, 3, 1000, 8000)
ok("a hole", r == 0 and open(p, "rb").read() == was[:1000] + bytes(8000) + was[9000:])
# A copy is a file of its own, deleting frees nothing twice.
p = files[5]; was = open(p, "rb").read(); f = os.open(p, os.O_RDONLY); os.unlink(p)
ok("deleted, but still open", os.pread(f, len(was), 0) == was); os.close(f)
p = files[6]; st = os.stat(p); os.pwrite(os.open(p, os.O_RDWR), b"1", 0)
ok("its size in blocks stays", os.stat(p).st_blocks == st.st_blocks)
p = files[7]; was = open(p, "rb").read(); open(p, "wb").write(b"new")
ok("written anew", open(p, "rb").read() == b"new")
print("IMAGE PASS" if not bad else f"IMAGE FAIL: {bad}")
raise SystemExit(bool(bad))
