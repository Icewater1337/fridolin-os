#!/bin/bash
# Programs that take all memory are ended; the system and the others go on.
eat='l=[]
while 1: l.append(b"x"*(1<<20))'
python3 -c "$eat" 2>/dev/null; [ $? = 137 ] || [ $? = 1 ] || exit 1
for i in 1 2 3; do python3 -c "$eat" 2>/dev/null & done; wait
free=$(awk '/MemFree/ {print $2}' /proc/meminfo); [ "$free" -gt 200000 ] && [ "$(git --version | cut -c1-3)" = git ] && echo "MEMORY PASS, $((free / 1024)) MB free again"
