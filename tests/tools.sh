# What fridolin calls besides Claude Code: voice notes, backups, databases,
# keys. fridolin.py hands this to a machine with the system image.
D=$(mktemp -d /data/root/tools.XXXX); cd "$D" || exit 1; bad=0
ok() { "$@" >said 2>&1 || { echo "FAIL $?: $*"; tail -5 said; bad=1; }; }
ok ffmpeg -loglevel error -f lavfi -i "sine=frequency=440:duration=5" -c:a libopus v.ogg
ok ffmpeg -loglevel error -i v.ogg -ar 16000 -ac 1 v.wav; [ "$(stat -c %s v.wav)" -gt 159000 ] || bad=1
export RESTIC_PASSWORD=only-a-test; mkdir src; for i in $(seq 300); do echo "$i $RANDOM" >"src/$i"; done; head -c 30000000 /dev/urandom >src/big
ok restic -r r init; ok restic -r r backup src; echo changed >src/1; ok restic -r r backup src; ok restic -r r check --read-data; ok restic -r r restore latest --target back; ok diff -r src back/src
ok rclone copy src copy; ok rclone check src copy
ok sqlite3 l.db "pragma journal_mode=wal; create table t(x)"; litestream replicate l.db "file://$D/lr" >lo 2>&1 & l=$!; sleep 1
for i in $(seq 50); do ok sqlite3 -cmd ".timeout 5000" l.db "insert into t values($i)"; done; sleep 2.5; kill $l; wait $l
ok litestream restore -o l2.db "file://$D/lr"; [ "$(sqlite3 l2.db 'select count(*), sum(x) from t')" = "50|1275" ] || { echo "FAIL the copy of the database"; bad=1; }
ok age-keygen -o key; ok age -e -i key -o e src/big; ok age -d -i key -o d e; ok cmp d src/big; ok ssh-keygen -q -t ed25519 -N "" -f id
[ $bad = 0 ] && echo "TOOLS PASS"
exit $bad
