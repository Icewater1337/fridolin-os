#!/bin/sh
# FrIDE's own tests with real sandboxes, unchanged, in our buckets.
# usage, in the system: fride-tests.sh NAME...
# They build FrIDE themselves; here "go" hands out the one that is built already.
set -u
mkdir -p /tmp/tools
cat > /tmp/tools/go <<'EOF'
#!/bin/sh
[ "$1 $2" = "build -o" ] || { echo "only build -o" >&2; exit 1; }
exec cp /opt/fride/fride "$3"
EOF
chmod 755 /tmp/tools/go
until [ -S /data/buckets/socket ] && [ -d /data/fride/home ]; do sleep .1; done
bad=0
for t in "$@"; do
	case $t in *RealSandbox*) f=bucket ;; *) f=whole ;; esac
	runuser -u fride -- env HOME=/data/fride/home PATH=/tmp/tools:/usr/local/bin:/usr/bin:/bin TMPDIR=/data/fride/home SHELL=/bin/bash FRIDE_TEST_SBX=1 \
		FRIDE_ENGINE_BINARY=/opt/fride/fride sh -c "cd /data/fride/home && /usr/src/fride-tests/$f -test.run '^$t\$' -test.v -test.timeout ${EACH:-600}s" > /tmp/said 2>&1 || bad=1
	grep -q "^--- PASS: $t " /tmp/said && { grep '^--- PASS' /tmp/said; continue; } # one that skips itself has not passed
	bad=1; cat /tmp/said
done
[ $bad = 0 ] && echo "FRIDE TESTS PASS" || { echo "FRIDE TESTS FAIL"; sys log buckets | tail -20; exit 1; }
