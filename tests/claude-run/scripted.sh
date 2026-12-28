#!/bin/bash
# The scripted run of Claude Code against the fake AI server: a shell tool
# call that uses git, Python and Node. Prints SCRIPTED PASS or SCRIPTED FAIL.
# usage: scripted.sh [how often]
here=$(cd "$(dirname "$0")" && pwd)
export HOME=/tmp/h; mkdir -p $HOME /work; cd /work || exit 1
python3 "$here/mock.py" >/tmp/mock.log 2>&1 & mock=$!
for i in $(seq 100); do (exec 3<>/dev/tcp/127.0.0.1/9999) 2>/dev/null && break; sleep 0.1; done
export ANTHROPIC_BASE_URL=http://127.0.0.1:9999 ANTHROPIC_API_KEY=dummy-not-a-key
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 IS_SANDBOX=1
n=${1:-1}; good=0
for i in $(seq "$n"); do
  rm -rf /work/.git /work/*
  from=$EPOCHREALTIME
  out=$(claude -p 'try the tools' --dangerously-skip-permissions </dev/null 2>&1); code=$?
  took=$(( (${EPOCHREALTIME/./} - ${from/./}) / 1000 ))
  if [ $code = 0 ] && [[ $out == *done* ]] && [ -d /work/.git ]; then
    good=$((good + 1)); echo "run $i of $n: ok, $took ms"
  else
    echo "run $i of $n: FAILED, code $code, $took ms: $out"
  fi
done
kill $mock
[ $good = "$n" ] && echo "SCRIPTED PASS $good of $n" || { echo "SCRIPTED FAIL $good of $n"; exit 1; }
