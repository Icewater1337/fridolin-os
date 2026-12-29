#!/bin/sh
# Our TCP against another one: that of QEMU's own network, through the bad
# cable. The far side of the test runs on this host. usage: world.sh arch
cd "$(dirname "$0")/.." || exit 1
export WORLD=1 PORT=$((20000 + $$ % 20000))
python3 tests/net.py far & far=$!
trap 'kill $far' EXIT
out/vm -arch "$1" -mem 1G -time 150 -cable perfect -job "WORLD=1 PORT=$PORT python3 /tests/net.py habits"
