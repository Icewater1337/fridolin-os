#!/bin/bash
# What shell scripts ask of the system.
set -eu; cd "$(mktemp -d)"
same() { [ "$1" = "$2" ] || { echo "FAIL: got '$1', wanted '$2'"; exit 1; }; }
same "$(echo static | busybox sed s/static/works/)" works
same "$(seq 100000 | sort -rn | head -3 | tr '\n' ' ')" "100000 99999 99998 "
same "$(cat <(echo one) <(echo two) | paste -sd+)" one+two
mkfifo pipe; (echo through > pipe &) ; same "$(cat pipe)" through
(trap 'echo caught; exit 7' TERM; while :; do sleep 0.05; done) > out & p=$!; sleep 0.3; kill -TERM $p; code=0; wait $p || code=$?; same "$code $(cat out)" "7 caught"
same "$(timeout 0.2 sleep 5; echo $?)" 124
set -m; sleep 5 & kill -STOP %1; sleep 0.1; same "$(jobs -s | grep -c Stopped)" 1; kill -KILL %1; wait %1 2>/dev/null || true; set +m
mkdir -p a/b/c && touch a/b/c/{1..200} && same "$(find a -type f | wc -l)" 200 && ln -s b a/link && same "$(ls a/link/c | wc -l)" 200
cp -a a z && diff -r a z && rm -rf a && same "$(ls)" "$(printf 'out\npipe\nz')"
head -c 5000000 /dev/urandom > r && gzip -k r && gunzip -c r.gz | cmp - r && tar cf t.tar r z && tar tf t.tar | grep -c z/b/c/ | grep -qx 201
chmod 640 r; same "$(stat -c '%a %s' r)" "640 5000000"; touch -d '2020-02-02 02:02:02 UTC' r; same "$(stat -c %Y r)" 1580608922
exec 9> lock; flock 9; (flock -n lock true && echo FAIL) || same "$?" 1
same "$(printf 'x%.0s' {1..70000} | wc -c)" 70000
ps aux | grep -q '[p]s aux'; same "$(ls /proc/self/fd | wc -l)" 5
rg -c static "$0" | grep -q .
echo "SHELL PASS"
