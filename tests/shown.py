# A folder at a second place: fridolin's published package is put over the version that
# came with the system that way (docs/NODE.md).
import os, subprocess, time
def store(c):
    with open("/dev/store", "w") as f: f.write(c)
def fails(what, code):
    try: what()
    except OSError as e: assert e.errno == code, (e, code); return
    raise AssertionError("that should not work")
def sh(c): return subprocess.run(["/bin/sh", "-c", c], capture_output=True, text=True).stdout.strip()
def write(p, t, mode=0o644):
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w") as f: f.write(t)
    os.chmod(p, mode)
EROFS, EBUSY, ENOTDIR, EINVAL, EPERM = 30, 16, 20, 22, 1
store("format vda"); store("open vda")
for v in ("one", "two"):
    store(f"create vda:{v}"); os.makedirs(f"/{v}", exist_ok=True); store(f"mount vda:{v} /{v}")
    write(f"/{v}/opt/tool/run", f"#!/bin/sh\necho {v} $(dirname $0)\n", 0o755); write(f"/{v}/opt/tool/deep/er/file", v)
T = "/usr/local/tool"; write(T + "/run", "#!/bin/sh\necho built-in\n", 0o755); write(T + "/only-here", "x")
cell = ["bwrap", "--ro-bind", "/usr", "/usr", "--ro-bind", "/bin", "/bin", "--ro-bind", "/lib", "/lib", "--ro-bind-try", "/lib64", "/lib64", "--proc", "/proc", "--dev", "/dev", "--"]
inside = lambda *w: subprocess.run(cell + list(w), capture_output=True, text=True).stdout.strip()
assert sh(T + "/run") == "built-in"
store(f"show /one/opt/tool {T}")
assert sh(T + "/run") == "one " + T, sh(T + "/run")
assert inside(T + "/run") == "one " + T, inside(T + "/run")     # in a cell as well
assert not os.path.exists(T + "/only-here") and open(T + "/deep/er/file").read() == "one"
fails(lambda: open(T + "/new", "w"), EROFS); fails(lambda: os.remove(T + "/run"), EROFS); fails(lambda: open(T + "/run", "a"), EROFS)
write("/one/opt/tool/later", "new"); assert open(T + "/later").read() == "new"      # where it really is it can change
fails(lambda: store("unmount /one"), EBUSY)
# A program that runs goes on with what it has while another version takes the place.
old = subprocess.Popen(["/bin/sh", "-c", f"cd {T} && read x && cat deep/er/file && {T}/run"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
held = subprocess.Popen(cell + ["/bin/sh", "-c", f"read x; {T}/run"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
f = open(T + "/deep/er/file")
while os.readlink(f"/proc/{old.pid}/cwd") != T: time.sleep(.01)
store(f"hide {T}"); assert sh(T + "/run") == "built-in" and os.path.exists(T + "/only-here")
store(f"show /two/opt/tool {T}"); assert sh(T + "/run") == "two " + T
assert f.read() == "one"; said = old.communicate("go\n")[0].strip()
assert said == "onetwo " + T, ("the old folder, and the new by name", said)
print("a cell that began before says:", held.communicate("go\n")[0].strip())
# Over each other, and one after the other away.
store(f"show /one/opt/tool {T}"); assert sh(T + "/run").startswith("one")
store(f"hide {T}"); assert sh(T + "/run").startswith("two")
store(f"hide {T}"); assert sh(T + "/run") == "built-in"
fails(lambda: store(f"hide {T}"), EINVAL); fails(lambda: store("hide /one"), EINVAL); fails(lambda: store(f"show /one {T}"), EINVAL)
fails(lambda: store(f"show /one/opt/tool/run {T}"), ENOTDIR); fails(lambda: store(f"show /nothing {T}"), 2)
store(f"show /one/opt/tool/run {T}/run"); assert sh(T + "/run").startswith("one") and os.path.exists(T + "/only-here"); store(f"hide {T}/run")   # one file
# Only for root, outside of cells.
def other(c):
    return subprocess.run(["setpriv", "--reuid=10001", "--regid=10001", "--clear-groups", "/bin/sh", "-c", f"echo '{c}' > /dev/store"], capture_output=True, text=True)
for c in (f"show /one/opt/tool {T}", f"hide {T}"): assert other(c).returncode != 0, c
f.close(); del f
for v in ("one", "two"): store(f"unmount /{v}"); store(f"delete vda:{v}")
store("check vda data"); print("SHOWN PASS")
