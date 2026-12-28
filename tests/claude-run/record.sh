#!/bin/bash
# Records the kernel calls of Claude Code and the tools around it, on Linux.
# Runs inside the container made from image/Dockerfile, with this folder at /s
# and an output folder at /t. Needs --cap-add SYS_PTRACE.
set -u
mkdir -p /work /h; export HOME=/h; cd /work
python3 /s/mock.py & sleep 1
export ANTHROPIC_BASE_URL=http://127.0.0.1:9999 ANTHROPIC_API_KEY=dummy-not-a-key CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 IS_SANDBOX=1
T="strace -f -qq -s 64"
echo "--- scripted run"; $T -o /t/claude-f.txt claude -p 'try the tools' --dangerously-skip-permissions </dev/null 2>&1 | tail -2
rm -rf /work/.git /work/*
echo "--- with a real MCP server"
echo '{"mcpServers":{"fs":{"command":"mcp-server-filesystem","args":["/work"]}}}' > /h/mcp.json
$T -o /t/mcp.txt claude -p 'try the tools' --mcp-config /h/mcp.json --dangerously-skip-permissions </dev/null 2>&1 | tail -2
rm -rf /work/.git /work/*
echo "--- interactive"; CLAUDE="$T -o /t/interactive.txt claude" SLOW=4 python3 /s/interactive.py
rm -rf /work/.git /work/*
echo "--- git"; $T -o /t/git.txt sh -c 'git init -q . && echo hi > a && git add a && git -c user.name=t -c user.email=t@example.com commit -qm x && git worktree add -q ../wt -b b && git clone -q /work /tmp/c && git gc -q'
echo "--- node, python"; $T -o /t/node.txt node -e 'require("http").createServer((q,r)=>r.end("x")).listen(0,()=>process.exit())'
$T -o /t/python.txt python3 -c 'import subprocess,threading,socket,tempfile,json; print(subprocess.run(["ls","/"],capture_output=True).returncode)'
echo "--- shell tools"; $T -o /t/shell.txt bash -c 'ls -la /; ps aux; rg -l root /etc; find /etc -name "*.conf" | sort | head; sleep 0.1; date; free; df; id; uname -a' >/dev/null 2>&1
for f in /t/*.txt; do case $f in *machine*) ;; *) python3 -I /s/count_syscalls.py "$f";; esac; done | tee /t/counts.txt
cat /t/claude-f.txt /t/mcp.txt /t/interactive.txt /t/git.txt /t/node.txt /t/python.txt /t/shell.txt | grep -oE '^[0-9]+ +[a-z_0-9]+\(' | awk '{print $2}' | sort -u | tr -d '(' | tr '\n' ' ' > /t/all-names.txt
wc -w /t/all-names.txt
