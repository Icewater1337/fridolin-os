# Changes a new config: another port than usual, because on the
# development computer a core in use may have that one.
import json, os, sys
name = sys.argv[1]
with open(name) as f: c = json.load(f)
c["http_listen"] = "127.0.0.1:18765"
with open(name + ".new", "w") as f: json.dump(c, f, indent=2)
os.chmod(name + ".new", 0o600)
os.rename(name + ".new", name)
