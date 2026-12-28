apt-get update -qq >/dev/null 2>&1; apt-get install -y -qq strace lsof >/dev/null 2>&1
mkdir -p /h /work/base /d; export HOME=/h; cd /work
printf '{"data_dir":"/d","http_listen":"127.0.0.1:18765"}' > /d/config.json; chmod 700 /d
( strace -f -qq -o /t/fridolin.txt timeout 12 fridolin --no-whatsapp --config /d/config.json > /t/fridolin.log 2>&1 ) & sleep 7; curl -s http://127.0.0.1:18765/health; echo; curl -s http://127.0.0.1:18765/ready | head -c 300; echo; P=$(pgrep -f 'fridolin --no-whatsapp' | tail -1); grep -E 'VmRSS|Threads' /proc/$P/status; wait
git init -q /work/base/demo; cd /work/base/demo; echo x > x; git add x; git -c user.name=t -c user.email=t@example.com commit -qm x; cd /work
export FRIDE_HOME=/h/.fride; mkdir -p $FRIDE_HOME
( strace -f -qq -o /t/fride.txt timeout 15 /s/fride-linux serve > /t/fride.log 2>&1 ) & sleep 6; curl -s -o /dev/null -w 'fride %{http_code}\n' http://127.0.0.1:7777/; P=$(pgrep -f 'fride-linux serve' | tail -1); grep -E 'VmRSS|Threads' /proc/$P/status; wait
tail -5 /t/fridolin.log /t/fride.log
