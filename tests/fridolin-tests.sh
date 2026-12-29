#!/bin/bash
# fridolin's own tests, on our system: see inside.py. Each package's tests run
# in its folder, as an ordinary user, as "go test" would do it.
# usage: fridolin-tests.sh PACKAGE..., for example internal/sandbox
# With AGAIN=1, for an emulated processor, what fails gets a second try, without
# others next to it: some tests allow 0.3 s for what takes 6 there.
cd /src; chown -R 1000:1000 /src; export HOME=/tmp/home TMPDIR=/tmp GOTRACEBACK=all; install -d -o 1000 -g 1000 $HOME; bad=0; n=0; bin=/src/tests-bin
for d; do
	name=$(basename $d); log=/tmp/$name.log; t=$SECONDS; n=$((n + 1))
	(cd $d && setpriv --reuid=1000 --regid=1000 --clear-groups timeout -k 5 -s QUIT ${EACH:-240} $bin/$name.test -test.v -test.parallel=4 ${RUN:+-test.run=$RUN} ${LEAVE:+-test.skip=$LEAVE}) < /dev/null > $log 2>&1; s=$?
	if [ $s = 0 ]; then
		echo "ok   $d: $(grep -c -- "^--- PASS" $log) passed, $(grep -c -- "^--- SKIP" $log) skipped, $((SECONDS - t)) s"
	elif names=$(sed -n 's/^--- FAIL: \([^ ]*\) .*/\1/p' $log | paste -sd'|' -); [ -n "$AGAIN" -a -n "$names" ] && (cd $d && setpriv --reuid=1000 --regid=1000 --clear-groups timeout -k 5 -s QUIT ${EACH:-240} $bin/$name.test -test.v -test.parallel=1 "-test.run=^($names)\$") < /dev/null > $log.2 2>&1; then
		echo "ok   $d: $(cat $log $log.2 | grep -c -- "^--- PASS") passed, $((SECONDS - t)) s; only when alone: $names"
	else
		bad=$((bad + 1)); echo "FAIL $d (status $s): $(grep -c -- "^--- PASS" $log) passed, $((SECONDS - t)) s"
		grep -aE "^ *--- FAIL|^panic|^fatal error|^ +[a-z_0-9]+\.go:[0-9]+: " $log | grep -a -B9 -- "--- FAIL" | cut -c1-400 | tail -80
	fi
done
echo "$n packages, $bad with failures"; [ $bad = 0 ] && echo "FRIDOLIN TESTS PASS"
