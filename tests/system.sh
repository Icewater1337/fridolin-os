#!/bin/bash
# The whole system comes up twice with the same disk, on a network that loses
# packets (router.py in a second machine). usage: system.sh arch
# "inside 1" and "inside 2" are the parts that run in it.
fail() { echo "SYSTEM FAIL $*"; sys; exit 1; }
# Counts, because the clock is set in the meantime.
until_ok() { local n=$(($1 * 5)); shift; until "$@" >/dev/null 2>&1; do ((n-- > 0)) || return 1; sleep .2; done; }
if [ "$1" != inside ]; then
	cd "$(dirname "$0")/.." || exit 1
	d=out/check-$1/system.disk
	: >"$d" && dd if=/dev/zero of="$d" bs=1 count=0 seek=1073741824 2>/dev/null
	for n in 1 2; do
		out/vm -arch "$1" -mem 1G -time 100 -disk "$d" -cable loss=5 -peer "python3 /tests/router.py" -up -job "/tests/system.sh inside $n $(date +%s)" || exit 1
	done
	echo "SYSTEM PASS"
	exit
fi
here=$3 S=/data/system/services
has() { sys | grep -q "$1"; }
page() { [ "$(python3 -c 'import urllib.request as u; print(u.urlopen("http://127.0.0.1:8080/index.html", timeout=3).read().decode().strip())')" = "$1" ]; }
pid() { sys | sed -n "s/^web .*process \([0-9]*\).*/\1/p"; }
right_time() { local d=$(($(date +%s) - here - 7200)); ((d >= -5 && d < 200)); }
until_ok 40 has "eth0 10.8.0.5" || fail "no address"
grep -qx "nameserver 10.8.0.1" /etc/resolv.conf || fail "no name server"
until_ok 40 right_time || fail "the clock says $(date)"
[ "$(umask)" = 0022 ] || fail "umask $(umask)"
setpriv --reuid=1000 --regid=1000 --clear-groups sys >/dev/null 2>&1 && fail "anybody may use sys"
[ "$HOME" = /data/root ] || fail "home is $HOME"
if [ "$2" = 1 ]; then
	mkdir -p $S; id agent >/dev/null || fail "no user"
	printf 'run /usr/bin/python3 -u -m http.server 8080\nfolder /data/web\nuser agent\nset A=b c\nneeds data network time\n' >$S/web
	printf '# ends at once, each time\nrun /bin/sh -c "echo I am here; exit 3"\n' >$S/short
	printf 'run /bin/sh -c "trap : TERM; while :; do sleep 1; done"\ngrace 2\n' >$S/stubborn
	printf 'run /usr/lib/fridolin-os/pcs\nfolder /data/pc\nneeds data\ncall /data/pc/socket\n' >$S/pc
	cp /tests/containers.service $S/containers
	printf 'what is this\n' >$S/wrong
	sys load 2>&1 | grep -q 'wrong: line 1: what is "what"' || fail "a wrong file is not told"
	rm $S/wrong
	until_ok 20 has "^web .*runs" || fail "web does not run"
	echo first >/data/web/index.html
	until_ok 10 page first || fail "no page"
	p=$(pid); [ "$(stat -c %U /proc/$p)" = agent ] || fail "not as its user"
	tr '\0' '\n' </proc/$p/environ | grep -qx "A=b c" || fail "not what was set"
	kill -9 "$p"; until_ok 10 page first || fail "it did not come back"
	[ "$(pid)" != "$p" ] || fail "the same process"
	sys log web | grep -q "GET /index.html" || fail "nothing in the log"
	until_ok 10 has "^short .*status 3, started [2-9]" || fail "short does not start again"
	sys stop web; has "^web .*off" || fail "web runs on"; page first 2>/dev/null && fail "web answers"
	sys start web; until_ok 10 page first || fail "web does not start"
	# A changed file counts from the next start.
	sed -i 's/^set A=.*/set A=new/' $S/web; p=$(pid); sys load; [ "$(pid)" = "$p" ] || fail "loading ended web"
	sys restart web; until_ok 10 page first || fail "web does not start after a change"
	tr '\0' '\n' </proc/$(pid)/environ | grep -qx "A=new" || fail "the change does not count"
	t=$SECONDS; sys stop stubborn; ((SECONDS - t >= 1 && SECONDS - t <= 5)) || fail "stubborn took $((SECONDS - t)) s"
	# Nobody needs the service for PCs: it is only there after a call.
	until_ok 40 has "^pc .*sleeps" || fail "the service for PCs does not sleep"
	pgrep -f fridolin-os/pcs && fail "it is still there"
	pc ls >/dev/null || fail "it does not wake up"
	has "^pc .*runs" || fail "it is not there after a call"
	python3 /tests/containers.py whole 1 || fail "containers"
	# The address is renewed, then refused, then there is another.
	until_ok 60 has "eth0 10.8.0.51" || fail "no new address"
	has "eth0 10.8.0.50" && fail "the old address is still there"
	echo second >/data/web/index.html # not saved by anybody but the end
else
	until_ok 20 page second || fail "what was written before the restart is gone"
	has "^short .*status 3" || fail "a service is gone"
	python3 /tests/containers.py whole 2 || fail "containers after a restart"
fi
sys
