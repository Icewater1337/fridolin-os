#!/bin/sh
# Our TCP against that of a real Linux: this host is the other end of the
# cable. First our machine calls, then the host does. Needs sudo for the
# network card. usage: linux.sh arch
cd "$(dirname "$0")/.." || exit 1
set -e
sudo ip tuntap add dev fos0 mode tap user "$(id -un)"
sudo ip link set fos0 up
# Without this Linux never finds out by itself that long packets vanish.
sudo sysctl -q -w net.ipv4.tcp_mtu_probing=1
card=tap,ifname=fos0,script=no,downscript=no
sudo ip addr add 10.9.0.2/24 dev fos0; sudo ip addr add fd09::2/64 dev fos0 nodad
python3 tests/net.py far & far=$!
trap 'kill $far $vm 2>/dev/null; sudo ip link del fos0' EXIT
out/vm -arch "$1" -mem 1G -time 200 -net $card -cable perfect -job "python3 /tests/net.py habits corners noise speed"
kill $far
echo "---- and the other way round"
sudo ip addr flush dev fos0
sudo ip addr add 10.9.0.1/24 dev fos0; sudo ip addr add fd09::1/64 dev fos0 nodad
out/vm -arch "$1" -mem 1G -time 200 -net $card -cable perfect -job "python3 /tests/net.py far" & vm=$!
python3 tests/net.py habits noise speed
