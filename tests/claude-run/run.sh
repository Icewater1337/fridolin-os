set -u
apt-get update -qq >/dev/null 2>&1; apt-get install -y -qq strace time procps >/dev/null 2>&1; strace --version | head -1
mkdir -p /work /t /h; export HOME=/h; cd /work
python3 /s/mock.py & sleep 1
export ANTHROPIC_BASE_URL=http://127.0.0.1:9999 ANTHROPIC_API_KEY=dummy-not-a-key CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 IS_SANDBOX=1
echo "--- plain run"; /usr/bin/time -v claude -p 'try the tools' --dangerously-skip-permissions </dev/null 2>/t/time.txt | tail -5; grep -E 'Maximum resident|Elapsed|Exit' /t/time.txt
rm -rf /work/.git /work/*
echo "--- traced claude alone (no children)"; strace -qq -o /t/claude.txt claude -p 'try the tools' --dangerously-skip-permissions </dev/null 2>&1 | tail -2
rm -rf /work/.git /work/*
echo "--- traced claude with children"; strace -f -qq -o /t/claude-f.txt claude -p 'try the tools' --dangerously-skip-permissions </dev/null 2>&1 | tail -2
rm -rf /work/.git /work/*
strace -f -qq -o /t/git.txt sh -c 'git init -q . && echo hi > a && git add a && git -c user.name=t -c user.email=t@example.com commit -qm x && git worktree add -q ../wt -b b && git clone -q /work /tmp/c && git gc -q'
strace -f -qq -o /t/node.txt node -e 'require("http").createServer((q,r)=>r.end("x")).listen(0,()=>process.exit())'
