#!/usr/bin/python3
# The commands build, cp, commit and compose (docs/CONTAINERS.md), as the agent of a bucket
# has them (docs/BUCKETS.md): in a system like the inside of one, with the registry and the
# images of containers.py. Runs as root, needs an empty disk.
# usage: docker.py PART...
import io, json, os, re, signal, subprocess, sys, tarfile, threading, time
sys.path.insert(0, "/tests"); from containers import *
HOME = "/home/agent"; B = R + "tools:1"
if sys.argv[1] != "inside": os.execv("/usr/lib/fridolin-os/as-bucket", ["as-bucket", "-disk", "vda", "python3", "/tests/docker.py", "inside", *sys.argv[1:]])

def put(name, text="", mode=0o644):
    os.makedirs(os.path.dirname(name) or ".", exist_ok=True)
    with open(name, "wb") as f: f.write(text.encode() if isinstance(text, str) else text)
    os.chmod(name, mode)
def d(*w, code=0, given=None, err=False, cwd=None, env=None, both=False):
    p = subprocess.run(["docker", *w], input=given, capture_output=True, text=not isinstance(given, bytes), timeout=90, cwd=cwd, env={**os.environ, **(env or {})}); assert p.returncode == code, (w, p.returncode, p.stdout[-2500:], p.stderr[-2500:])
    return p.stdout + p.stderr if both else p.stderr if err else p.stdout.rstrip("\n" if isinstance(p.stdout, str) else b"")
def compose(*w, **k): return d("compose", *w, **k)

def building():
    os.makedirs("one"); os.chdir("one")
    assert d("info", "--format", "{{.ServerVersion}}") == d("version", "--format", "{{.Server.Version}}") != "" and int(d("info", "-f", "{{.MemTotal}}")) > 1 << 29
    put("app/run.sh", "#!/bin/sh\necho run $1 as $(id -u) in $(pwd) with $MODE\n", 0o755); put("app/deep/er/x.txt", "x"); put("app/skip.log", "no"); put("app/keep.log", "yes"); os.symlink("run.sh", "app/link"); put("secret.txt", "psst\n"); os.link("app/deep/er/x.txt", "app/deep/er/y.txt")
    put(".dockerignore", "# what stays out\n**/*.log\n!app/keep.log\nnothing\n.git\n"); put("nothing/a", "a"); put("a.txt", "A"); put("b.txt", "B")
    b = io.BytesIO(); t = tarfile.open(fileobj=b, mode="w:gz"); t.addfile(*[(i, io.BytesIO(w)) for i, w in [entry("in/tar", b"packed", uid=7, mode=0o600)]][0]); t.close(); put("some.tgz", b.getvalue())
    put("Dockerfile", f"""# syntax=docker/dockerfile:1
ARG BASE={B}
ARG UNUSED
FROM ${{BASE}} AS first
ARG WHO=nobody
ENV MODE=test PATH="/app:$PATH" \\
    # a comment in between
    LONG='a  b'
WORKDIR /work/there
RUN echo "$WHO" >who && mkdir -p out && echo made >out/file && ln out/file out/hard
RUN ["sh", "-c", "echo $0 $1", "list", "form"]
FROM first AS not-needed
RUN false
FROM {B} AS last
LABEL a=b "c d"="e f"
COPY --from=first /work/there/out /out
COPY --from=first /work/there/who /work/there/out/file /two/
COPY app /app/
COPY --chown=web:more a.txt b.txt /srv/
COPY --chown=12:13 --chmod=640 a.txt /srv/renamed
COPY *.txt ./all/
ADD some.tgz /unpacked
ENV MODE=last
USER web
WORKDIR /srv
RUN id -u >/tmp/id; pwd >>/tmp/id
RUN <<END
set -e
echo one >/tmp/here
echo "two $MODE" >>/tmp/here
END
COPY <<END /tmp/text
it is $MODE
END
EXPOSE 80 53/udp
VOLUME /vol
STOPSIGNAL INT
HEALTHCHECK --interval=5s --retries=2 CMD ["true"]
ENTRYPOINT ["/app/run.sh"]
CMD ["please"]
""")
    t = time.time(); out = d("build", "-t", "mine", "-t", "mine:two", "--build-arg", "WHO=me", "--label", "x=y", ".", err=True); print(f"  built in {time.time() - t:.1f} s"); assert "Successfully tagged mine:two" in out and "list form" in out and "cache" not in out and "false" not in out, out
    same(d("run", "--rm", "mine"), "run please as 33 in /srv with last"); same(d("run", "--rm", "mine:two", "there"), "run there as 33 in /srv with last")
    same(d("run", "--rm", "--entrypoint", "sh", "mine", "-c", "cat /two/who /two/file /out/hard /tmp/id /tmp/here /tmp/text /unpacked/in/tar 2>&1; ls /app /all; stat -c '%u:%g %a' /srv/a.txt /srv/renamed /unpacked/in/tar /app/run.sh; cat /app/link | head -1; stat -c %h /app/deep/er/x.txt /out/hard; echo $PATH"),
        "me\nmade\nmade\n33\n/srv\none\ntwo last\nit is last\ncat: /unpacked/in/tar: Permission denied\n/all:\na.txt\nb.txt\nsecret.txt\n\n/app:\ndeep\nkeep.log\nlink\nrun.sh\n33:50 644\n12:13 640\n7:0 600\n0:0 755\n#!/bin/sh\n2\n2\n/usr/bin:/bin")
    i = json.loads(d("image", "inspect", "mine"))[0]; C = i["Config"]; assert C["Labels"] == {"a": "b", "c d": "e f", "x": "y"} and C["Entrypoint"] == ["/app/run.sh"] and C["Cmd"] == ["please"] and C["User"] == "web" and C["StopSignal"] == "INT" and "/vol" in C["Volumes"] and sorted(C["ExposedPorts"]) == ["53/udp", "80/tcp"] and C["Env"] == ["PATH=/usr/bin:/bin", "FROM=image", "MODE=last"] and i["RepoTags"] == ["mine:latest", "mine:two"], i
    # The second time nothing is done again; after a change only what comes after it.
    t = time.time(); out = d("build", "-q", "-t", "mine", "--build-arg", "WHO=me", "--label", "x=y", "."); print(f"  again: {time.time() - t:.2f} s"); same(out, i["Id"]); put("b.txt", "B2"); out = d("build", "-t", "mine", "--build-arg", "WHO=me", ".", err=True); same((out.count("Using cache"), "list form" in out), (6, False)); same(d("run", "--rm", "--entrypoint", "cat", "mine", "/srv/b.txt"), "B2")
    os.utime("a.txt", (1, 1)); out = d("build", "-t", "mine", "--build-arg", "WHO=me", ".", err=True); assert "Successfully built" in out and not re.search(r"^ok|list form", out, re.M) and out.count("Using cache") == 14, (out.count("Using cache"), out)
    assert d("build", "-t", "x", "--no-cache", "--target", "first", "--iidfile", "id", ".", err=True).count("Using cache") == 0 and re.fullmatch("sha256:[0-9a-f]{64}", open("id").read()); same(d("run", "--rm", "x", "cat", "/work/there/who"), "nobody")
    # Mounts: a cache that stays, a secret that does not, another stage, the folder itself.
    put("M", f"""FROM {B} AS other
RUN mkdir /o && echo from-other >/o/f
FROM {B}
RUN --mount=type=cache,target=/c echo x >>/c/n; wc -l </c/n
RUN --mount=type=secret,id=s cat /run/secrets/s | wc -c; id
RUN --mount=type=bind,from=other,source=/o,target=/m --mount=type=bind,target=/ctx --mount=type=tmpfs,target=/t cat /m/f /ctx/a.txt; echo 1 >/t/x
RUN ls /run/secrets /m /c /t 2>&1 | grep -c f || true
""")
    out = d("build", "-f", "M", "-t", "m", "--secret", "id=s,src=secret.txt", ".", err=True); assert re.search(r"^1$", out, re.M) and re.search("^5$", out, re.M) and "from-other\nA" in out, out; out = d("build", "-f", "M", "--no-cache", "--secret", "id=s,src=secret.txt", ".", err=True); assert re.search(r"^2$", out, re.M), out
    # From nothing, from the standard input, and what goes wrong.
    put("S", "FROM scratch\nCOPY a.txt /\nCOPY a.txt /x/y\n"); d("build", "-f", "S", "-t", "s", "."); e = d("create", "--name", "s", "s", "none"); same(d("cp", "s:/x/y", "-", given=b"")[:1], b"y"); d("rm", "s")
    d("build", "-t", "in", "-", given=f"FROM {B}\nRUN echo in >/in\n"); same(d("run", "--rm", "in", "cat", "/in"), "in")
    for text, says in [(f"FROM {B}\nRUN exit 7", "non-zero code: 7"), (f"FROM {B}\nCOPY none /x", "not there"), (f"FROM {B}\nCOPY app/skip.log /x", "hides it"), (f"FROM {B}\nCOPY ../../etc/passwd /x", "not there"), ("FROM x y", "FROM needs"), ("RUN x", "before the first FROM"), (f"FROM {B}\nWHAT x", "unknown instruction"), ("FROM none/none:1", "could not be fetched"), (f"FROM {B}\nRUN <<E\nx", "no end"), (f"FROM {B}\nCOPY --from=nobody:1 /x /y", "could not be fetched"), (f"FROM {B}\nCOPY --chown=who a.txt /", "no user"), (f"FROM {B}\nRUN echo ${{X:?missing}}", "") ]:
        if says: put("bad", text); e = d("build", "-f", "bad", ".", code=1, err=True); assert says in e, (text, e)
    os.symlink("/etc", "out"); put("bad", f"FROM {B}\nCOPY out/passwd /x"); assert "leads out" in d("build", "-f", "bad", ".", code=1, err=True)
    # Nothing is left of all this but images, steps and the cache.
    same(d("ps", "-aq"), ""); d("system", "prune", "-af", "--volumes"); same(d("images", "-q"), ""); same([x for x in there() if x.startswith("10004")], [])

def moving():
    "cp, commit, folders of the project, lists and numbers"
    os.makedirs("two"); os.chdir("two"); d("run", "-d", "--name", "c", "-v", "./shared:/shared", "-v", "data:/data", B, "sh", "-c", "echo up; mkdir /dir; echo in >/dir/f; echo written >/shared/new; mkdir /shared/sub; chown 5:5 /shared/sub; echo v >/data/v; sleep 1000")
    until(lambda: d("exec", "c", "ls", "/data") == "v"); same(open("shared/new").read(), "written\n"); s = os.stat("shared/new"); same((s.st_uid, s.st_gid, os.stat("shared/sub").st_uid), (1000, 1000, 1000)); put("shared/mine", "from outside", 0o600); same(d("exec", "c", "sh", "-c", "cat /shared/mine; stat -c '%u:%g %a' /shared/mine; echo more >>/shared/mine; rm -r /shared/sub; echo $(id -u)"), "from outside0:0 600\n0"); same(open("shared/mine").read(), "from outsidemore\n"); assert sorted(os.listdir("shared")) == ["mine", "new"]
    same(d("exec", "-u", "web", "c", "sh", "-c", "echo w >/shared/web; cat /shared/web"), "w"); same(os.stat("shared/web").st_uid, 1000)
    put("src/a", "1"); put("src/sub/b", "2", 0o600); d("cp", "src", "c:/tmp"); d("cp", "src", "c:/tmp/renamed"); d("cp", "src/.", "c:/tmp/renamed2"); d("cp", "src/a", "c:/dir/"); d("cp", "src/a", "c:/dir/other"); d("cp", "src/a", "c:/data/a"); same(d("exec", "c", "sh", "-c", "cd /tmp; find . -type f | sort; cat /dir/a /dir/other /data/a; stat -c %u:%g:%a src/sub/b"), "./renamed/a\n./renamed/sub/b\n./renamed2/a\n./renamed2/sub/b\n./src/a\n./src/sub/b\n1110:0:600")
    d("cp", "c:/tmp/src", "."); d("cp", "c:/tmp/src", "back"); d("cp", "c:/tmp/src/a", "file"); d("cp", "c:/tmp/src/.", "inner"); d("cp", "c:/data/v", "v"); same((open("back/sub/b").read(), open("file").read(), sorted(os.listdir("inner")), open("v").read(), os.stat("back/a").st_uid), ("2", "1", ["a", "sub"], "v\n", 1000)); assert "not there" in d("cp", "c:/none", ".", code=1, err=True); assert not [x for x in os.listdir(".") if x.startswith(".cp")]
    d("stop", "-t", "0", "c"); d("cp", "src/a", "c:/late"); d("cp", "c:/late", "late"); same(open("late").read(), "1"); d("start", "c"); same(d("exec", "c", "cat", "/late"), "1")
    i = d("commit", "-c", 'CMD ["cat", "/late"]', "-c", "ENV K=v", "c", "kept"); same(d("run", "--rm", "kept"), "1"); same(json.loads(d("inspect", "kept"))[0]["Id"], i); d("rm", "-f", "c"); same(d("run", "--rm", "kept", "sh", "-c", "cat /dir/f; echo $K"), "in\nv"); d("rmi", "kept")
    # Lists.
    d("volume", "create", "--label", "a=1", "one"); d("volume", "create", "--label", "a=2", "two"); d("network", "create", "--label", "a=1", "n1"); same(d("volume", "ls", "-q", "--filter", "label=a=1"), "one"); same(sorted(d("volume", "ls", "--format", "{{.Name}}", "-f", "label=a").split()), ["one", "two"]); same(d("network", "ls", "-q", "-f", "label=a=1"), "n1"); same(d("network", "inspect", "-f", "{{(index .IPAM.Config 0).Gateway}}{{range $k, $v := .Labels}} {{$k}}={{$v}}{{end}}", "n1"), "172.18.0.1 a=1"); same(d("volume", "inspect", "-f", "{{.Name}}", "one"), "one"); same(d("volume", "ls", "-q", "-f", "dangling=false"), ""); assert "invalid filter" in d("volume", "prune", "-af", "--filter", "what=1", code=125, err=True)
    d("volume", "prune", "-af", "--filter", "label=a=2"); same(sorted(d("volume", "ls", "-q").split()), ["data", "one"]); d("run", "-d", "--name", "web-1", "--label", "p=x", "-m", "64m", B, "sleep", "1000"); d("run", "--name", "web-10", "--label", "p=x", B, "true"); same(d("ps", "-aq", "--filter", "label=p=x").count("\n"), 1); same(d("ps", "-a", "--format", "{{.Names}}", "--filter", "name=^/web-1$"), "web-1"); same(sorted(d("ps", "-a", "--format", "{{.Names}}", "--filter", "status=running", "--filter", "status=exited").split()), ["web-1", "web-10"])
    m = re.fullmatch(r"([\d.]+)([KM])iB / 64MiB", d("stats", "--no-stream", "--format", "{{.MemUsage}}")); assert m and (.1 if m[2] == "M" else 50) < float(m[1]) < (20 if m[2] == "M" else 1024), d("stats", "--no-stream"); assert re.search(r"web-1 +\d+\.\d\d% ", d("stats", "--no-stream")); d("container", "prune", "-f"); same(d("ps", "-a", "--format", "{{.Names}}"), "web-1"); d("rm", "-f", "web-1")
    d("system", "prune", "-af", "--volumes"); same(d("network", "ls", "-q"), "bridge"); same(sorted(x for x in there() if x.startswith("10004")), [])

def composing():
    os.makedirs("three/web"); os.chdir("three"); put("web/Dockerfile", f"FROM {B}\nARG V\nCOPY server.py /\nENV V=$V\nCMD [\"python3.11\", \"/server.py\"]\n")
    put("web/server.py", """import os, socket
s = socket.create_server(("", 80)); print("serving", flush=True)
while True:
    c, _ = s.accept(); r = b""
    while b"\\r\\n\\r\\n" not in r and (b := c.recv(4096)): r += b
    if not r: c.close(); continue
    p = r.split()[1].decode(); print("asked", p, flush=True)
    t = {"/v": os.environ["V"], "/h": socket.gethostname(), "/env": os.environ.get("LEVEL", "")}.get(p) or open("/data" + p).read()
    c.sendall(f"HTTP/1.0 200 OK\\r\\nContent-Length: {len(t)}\\r\\n\\r\\n{t}".encode()); c.close()
""")
    put(".env", "PORT=8081\nLEVEL=info\n"); put("db.env", "D=1\nE=two words\n"); put("conf/x", "the config")
    put("compose.yaml", f"""
services:
  web:
    build: {{context: web, args: {{V: one}}}}
    ports: ["${{PORT}}:80"]
    environment: {{LEVEL: }}
    volumes: ["files:/data", "./conf:/conf:ro"]
    depends_on: {{db: {{condition: service_healthy}}, job: {{condition: service_completed_successfully}}}}
    restart: unless-stopped
  db:
    image: {B}
    env_file: db.env
    command: sh -c "sleep 1; echo ok >/tmp/ready; echo \\"$$D $$E\\"; exec sleep 1000"
    healthcheck: {{test: [CMD, grep, -c, "", /tmp/ready], interval: 1s, retries: 20}}
    networks: {{default: {{aliases: [database]}}}}
    stop_grace_period: 1s
  job: {{image: "{B}", command: [sh, -c, "echo filled >/data/x"], volumes: ["files:/data"]}}
  extra: {{image: "{B}", profiles: [more], command: [sh, -c, "echo more"]}}
volumes: {{files: }}
secrets: {{tok: {{environment: TOK}}}}
""")
    import urllib.request
    def get(p, port=8081):
        "what it answers, as soon as it does"
        for left in range(200, -1, -1):
            try: return urllib.request.build_opener(urllib.request.ProxyHandler({})).open(f"http://127.0.0.1:{port}{p}", timeout=5).read().decode()
            except OSError:
                if not left: print(compose("ps", "-a"), compose("logs", both=True)); raise
                time.sleep(.05)
    compose("config", "-q"); t = time.time(); out = compose("up", "-d", "--wait", err=True); print(f"  up, with building, in {time.time() - t:.1f} s"); same([get("/v"), get("/env"), get("/x")], ["one", "info", "filled\n"]); assert "Container three-web-1  Started" in out, out
    l = [json.loads(x) for x in compose("ps", "-a", "--format", "json").split("\n")]; same([(x["Service"], x["State"], x["Health"], x["ExitCode"]) for x in l], [("db", "running", "healthy", 0), ("job", "exited", "", 0), ("web", "running", "", 0)]); same(l[2]["Publishers"][0]["PublishedPort"], 8081); same(compose("ps", "--services"), "db\nweb"); assert "three-db-1" in compose("ps")
    same(compose("exec", "-T", "web", "python3.11", "-c", "import socket; print(socket.gethostbyname('database') == socket.gethostbyname('db') == socket.gethostbyname('three-db-1'))"), "True"); same(compose("logs", "db"), "db-1  | 1 two words"); same(compose("logs", "--no-log-prefix", "web").split("\n")[0], "serving"); same(compose("port", "web", "80"), "0.0.0.0:8081"); same(d("ps", "--format", "{{.Ports}}\t{{.Label \"com.docker.compose.project\"}}", "--filter", "name=web"), "0.0.0.0:8081->80/tcp\tthree")
    # What did not change stays as it is, and only that.
    def ids(): return {x["Service"]: x["ID"] for x in map(json.loads, compose("ps", "-a", "--format", "json").split("\n"))}
    a = ids(); t = time.time(); compose("up", "-d"); print(f"  up again: {time.time() - t:.2f} s"); same(ids(), a); compose("up", "-d", env={"LEVEL": "debug"}); b = ids(); same((a["db"] == b["db"], a["web"] == b["web"], get("/env")), (True, False, "debug"))
    put("web/Dockerfile", open("web/Dockerfile").read() + "ENV V=two\n"); compose("up", "-d", "--build", "--no-deps", "web"); same(get("/v"), "two")
    # As FrIDE does it: an override for one service, under another name, without its dependencies.
    put("own/over.yaml", 'services:\n  "web":\n    ports: !override ["18081:80"]\n    environment:\n      "LEVEL": "a$$b"\n'); O = ("-p", "fride-x", "-f", "compose.yaml", "-f", "own/over.yaml", "--project-directory", "."); compose(*O, "up", "-d", "--no-deps", "web"); same((get("/env", 18081), get("/env")), ("a$b", "info")); same(d("ps", "-aq", "--filter", "label=com.docker.compose.project=fride-x").count("\n"), 0); os.makedirs("/tmp/empty", exist_ok=True); compose("-p", "fride-x", "down", "--remove-orphans", cwd="/tmp/empty"); d("volume", "rm", "fride-x_files"); same(d("ps", "-aq", "--filter", "label=com.docker.compose.project=fride-x"), ""); assert "fride-x" not in d("network", "ls", "-q") and get("/v") == "two"
    c = json.loads(compose("-f", "compose.yaml", "config", "--format", "json", "--no-interpolate"))["services"]; same((sorted(c), c["extra"]["profiles"], "build" in c["web"], sorted(c["web"]["depends_on"])), (["db", "extra", "job", "web"], ["more"], True, ["db", "job"]))
    # run, scale, stop, start, profiles.
    same(compose("run", "--rm", "-T", "-e", "Q=5", "job", "sh", "-c", "echo $Q; cat /data/x"), "5\nfilled"); d("compose", "run", "--rm", "-T", "--no-deps", "job", "sh", "-c", "exit 4", code=4); same(compose("--profile", "more", "run", "--rm", "extra"), "more")
    compose("up", "-d", "--scale", "db=3", "--no-recreate"); same(compose("ps", "-q", "db").count("\n"), 2); compose("up", "-d"); same(compose("ps", "-q", "db").count("\n"), 0); compose("stop"); same(compose("ps", "-q"), ""); compose("start"); until(lambda: get("/v") == "two" if compose("ps", "-q", "web") else False); compose("restart", "-t", "0", "web"); until(lambda: compose("logs", "web").count("serving") == 3)
    assert json.loads(compose("ls", "--format", "json"))[0]["Name"] == "three"; same(tarfile.open(fileobj=io.BytesIO(compose("cp", "web:/server.py", "-", given=b""))).getnames(), ["server.py"])
    # In front: everybody's words, and Ctrl-C.
    compose("down"); same(d("ps", "-aq"), ""); same(d("volume", "ls", "-q"), "three_files"); p = subprocess.Popen(["docker", "compose", "up"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True); seen = []; threading.Thread(target=lambda: [seen.append(l) for l in p.stdout], daemon=True).start(); until(lambda: any("serving" in l for l in seen), 20); assert any(re.match(r"db-1 +\| 1 two words", l) for l in seen), seen; p.send_signal(signal.SIGINT); same(p.wait(30), 130); same(compose("ps", "-q"), "")
    put("end.yaml", f"services: {{a: {{image: '{B}', command: [sleep, '1000'], stop_signal: KILL}}, b: {{image: '{B}', command: [sh, -c, 'echo bye; exit 3']}}}}\n"); out = compose("-p", "e", "-f", "end.yaml", "up", "--exit-code-from", "b", code=3); assert "bye" in out; compose("-p", "e", "-f", "end.yaml", "down")
    # Secrets that stand nowhere, and what goes wrong.
    put("s.yaml", f"services: {{a: {{image: '{B}', command: [cat, /run/secrets/tok, /c], secrets: [tok], configs: [{{source: c, target: /c}}], network_mode: none}}}}\nsecrets: {{tok: {{environment: TOK}}}}\nconfigs: {{c: {{content: 'said'}}}}\n"); same(compose("-f", "s.yaml", "run", "--rm", "-T", "a", env={"TOK": "psst-"}), "psst-said")
    for text, says in [("services: {a: {image: x, privileged: true}}", "does not exist here"), ("services: {a: {}}", "neither an image nor"), ("services: {a: {image: x, depends_on: [b]}}", "undefined service"), ("services: {a: {image: x, what: 1}}", "not allowed"), ("services: {a: {image: x, depends_on: [b]}, b: {image: x, depends_on: [a]}}", "cycle"), ("services: [", "yaml"), ("services: {a: {image: x, volumes: ['v:/x']}}", "undefined volume"), ("services: {a: {image: '${A:?say A}'}}", "say A")]: put("bad.yaml", text); e = compose("-f", "bad.yaml", "up", "-d", code=1, err=True); assert says in e, (text, e)
    put("bad.yaml", f"services: {{a: {{image: '{B}', command: [sh, -c, 'exit 1']}}, b: {{image: '{B}', depends_on: {{a: {{condition: service_completed_successfully}}}}}}}}"); assert "didn't complete successfully: exit 1" in compose("-p", "bad", "-f", "bad.yaml", "up", "-d", code=1, err=True); compose("-p", "bad", "-f", "bad.yaml", "down")
    compose("down", "-v", "--rmi", "all"); same((d("volume", "ls", "-q"), d("network", "ls", "-q"), d("ps", "-aq")), ("", "bridge", "")); print("  as the agent:", os.getuid())

if __name__ == "__main__":
    os.chdir(HOME); serve(); publish("tools:1", [base(), layer(*programs(*[next(p for p in (f"/usr/bin/{n}", f"/bin/{n}") if os.path.exists(p)) for n in "mkdir ln touch wc grep find sort head chown sh python3.11".split()]))], {"Cmd": ["sh"], "Env": ["PATH=/usr/bin:/bin", "FROM=image"]}); r, w = os.pipe()
    if p := os.fork(): os.close(w); p = os.waitpid(p, 0)[1]; print("DOCKER FAIL" if p else "DOCKER PASS", flush=True); sys.exit(bool(p))
    become(1000); os.environ.update(HOME=HOME, USER="agent"); os.environ.pop("HTTP_PROXY", 0)
    for f in [globals()[n] for n in sys.argv[2:]]: t = time.time(); os.makedirs(f"{HOME}/{f.__name__}"); os.chdir(f"{HOME}/{f.__name__}"); f(); print(f"{f.__name__}: ok ({time.time() - t:.1f} s)", flush=True)
