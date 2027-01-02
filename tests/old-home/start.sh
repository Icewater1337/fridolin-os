#!/bin/bash
# The computer starts: its Tailscale and its Docker. CONTROL is the test's own Tailscale
# server. Only inside the container that the Dockerfile beside this makes.
set -e
[ -e /old-home ] || { echo "not on a real computer"; exit 1; }
# What QEMU's machines call 10.0.2.2, the computer all this runs on, is called so here too.
real=$(getent ahostsv4 host.docker.internal | awk '{print $1; exit}')
iptables -t nat -A OUTPUT -d 10.0.2.2 -j DNAT --to-destination "$real"
iptables -t nat -A PREROUTING -d 10.0.2.2 -j DNAT --to-destination "$real"
echo "127.0.0.1 $NOBODY" >>/etc/hosts
mkdir -p /run/tailscale /var/lib/tailscale; touch /var/log/node /var/log/core
tailscaled --state=/var/lib/tailscale/state --socket=/run/tailscale/tailscaled.sock >/var/log/tailscaled 2>&1 &
rm -f /var/run/docker.pid; dockerd-entrypoint.sh dockerd --host=unix:///var/run/docker.sock >/var/log/dockerd 2>&1 &
until docker info >/dev/null 2>&1; do sleep .2; done
docker compose -p fridolin down >/dev/null 2>&1 || true # the core of an earlier test; its volumes have names of their own
until tailscale up --login-server "$CONTROL" --hostname old-home --accept-dns=false 2>&1; do sleep 1; done
echo "the computer is up: $(tailscale ip -4)"
exec tail -q -n +1 -F /var/log/node /var/log/core
