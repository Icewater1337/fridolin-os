#!/bin/bash
# An interactive session of Claude Code in a terminal, driven by a script.
here=$(cd "$(dirname "$0")" && pwd)
export HOME=/tmp/hi; mkdir -p $HOME
python3 "$here/mock.py" >/tmp/mock.log 2>&1 & mock=$!
for i in $(seq 100); do (exec 3<>/dev/tcp/127.0.0.1/9999) 2>/dev/null && break; sleep 0.1; done
python3 "$here/interactive.py" "$@"; code=$?
kill $mock
exit $code
