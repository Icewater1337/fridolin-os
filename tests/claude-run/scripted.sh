#!/bin/bash
# The scripted run of Claude Code against the fake AI server: a shell tool
# call that uses git, Python and Node. usage: scripted.sh [how often]
. "$(dirname "$0")/env.sh"
n=${1:-1}
good=0
for i in $(seq "$n"); do
  fresh || exit 1
  from=$EPOCHREALTIME
  out=$(claude -p 'try the tools' --dangerously-skip-permissions </dev/null 2>&1)
  code=$?
  took=$(( (${EPOCHREALTIME/./} - ${from/./}) / 1000 ))
  # The server answers "done" only if all four programs printed the right thing.
  if [ $code = 0 ] && [ "$out" = done ] && [ -d /work/.git ]; then
    good=$((good + 1))
    echo "run $i of $n: ok, $took ms"
  else
    echo "run $i of $n: FAILED, code $code, $took ms: $out"
  fi
done
if [ "$good" = "$n" ]; then
  echo "SCRIPTED PASS $good of $n in a row"
else
  echo "SCRIPTED FAIL $good of $n"
  exit 1
fi
