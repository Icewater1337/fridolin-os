# Sourced by the runs: a home and a work folder of their own, the fake AI server.
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
export HOME=${HOME_DIR:-/tmp/h}
mkdir -p "$HOME" /work
answers() { (exec 3<>/dev/tcp/127.0.0.1/9999) 2>/dev/null; }
if ! answers; then
  python3 "$here/mock.py" >/tmp/mock.log 2>&1 &
  mock=$!
  trap 'kill $mock' EXIT
  for _ in $(seq 100); do answers && break; sleep 0.1; done
fi
# Every run starts with an empty /work; the one before is moved aside.
fresh() { cd / && mv /work "/tmp/work-$BASHPID-$((moved += 1))" && mkdir /work && cd /work; }
export ANTHROPIC_BASE_URL=http://127.0.0.1:9999 ANTHROPIC_API_KEY=dummy-not-a-key
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 IS_SANDBOX=1
