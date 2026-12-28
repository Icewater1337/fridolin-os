#!/bin/bash
# Three sessions of Claude Code at the same time.
. "$(dirname "$0")/env.sh"
one() {
  export HOME=/tmp/home$1
  mkdir -p "$HOME" "/work/$1"
  cd "/work/$1" || exit 1
  out=$(claude -p "work in /work/$1" --dangerously-skip-permissions </dev/null 2>&1)
  [ "$out" = done ] || { echo "FAIL session $1: $out"; exit 1; }
}
for i in 1 2 3; do one $i & done
bad=0
for i in 1 2 3; do wait -n || bad=1; done
[ $bad = 0 ] && echo "THREE AT ONCE PASS"
