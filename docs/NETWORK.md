# Our network

For whoever changes `kernel/src/net`. Written from the public standards (RFCs),
which are named at the top of each file. Nothing is taken from another system's
source.

## The parts

| File | What it does |
| --- | --- |
| `dev/net.rs` | The virtual network card (virtio) |
| `net/wire.rs` | Hardware addresses (ARP, IPv6 neighbours), IPv4 and IPv6, routes, error messages of the network (ICMP), addresses that a router announces, `/dev/net` |
| `net/tcp.rs` | TCP |
| `net/bytes.rs` | The data of a connection, kept in pages |
| `net/inet.rs` | Sockets. Decides between the network and a short way inside the machine |
| `init/network.go`, `init/clock.go` | Outside the kernel: addresses by DHCP, name servers, the time |

- **Everything that arrives is handled at once**, in the interrupt of the card. It
  never waits for anything. What does not fit or makes no sense is dropped.
- **What goes to one of our own addresses never reaches the network.** It takes
  the short way that local connections always took.
- **Places in a connection are counted in 64 bits.** Only packets have the 32-bit
  numbers that start again at zero. That removes a whole kind of mistakes.
- **TCP** knows large windows, time stamps, exact lists of what arrived (SACK),
  finds losses by time (RACK) and sets its speed by CUBIC. First numbers cannot
  be guessed from outside.
- **Limits.** All connections together keep at most about a quarter of the
  memory, one at most 4 MB each way. A listener has at most 256 half-open calls.
  Not more than 1,000 answers a second go to what nobody asked for.

## How it is tested

`vm -cable` puts a cable between the machine and the world, or between two
machines (`-peer`), that loses, reorders, repeats, damages, delays and makes up
packets ([cable.go](../tools/vm/cable.go)). Over it run many conversations at once
and everything is compared ([net.py](../tests/net.py)). The other end is:

- our own system,
- QEMU's built-in TCP, an old design without any of the newer extras,
- a real Linux, on GitHub.

`vm -record FILE` keeps all packets, for `tcpdump -r FILE`.

**Test against foreign ones.** Two of our own machines got along perfectly while
these mistakes were in both:

- The other end said six times "something is missing" and we did not repeat it,
  because we counted the line as full. Up to 23 s instead of under one. Only an
  end without SACK showed it.
- A finished connection did not answer when the other end repeated its goodbye.
- One made-up packet could make both ends correct each other for ever: 7.9 million
  packets in a minute. Now at most two such answers a second.
- Two full packets waited 20 ms for their answer when the other end filled them
  less than allowed. Now what counts is how full they really come.

And one mistake is QEMU's: when the first packet of a connection comes a second
time, after data has already gone out, its TCP may never send the rest. With such
copies conversations stalled in every run, without them none of 3,200 did. The
check against QEMU therefore does not repeat first packets (`once=1`); the ones
against ourselves and against Linux do.

## Not there yet

| Gap | Matters when |
| --- | --- |
| Datagrams longer than a packet are refused, and pieces of such are dropped. TCP is not affected | A program that needs it. DNS and QUIC do not |
| No filter for packets | M2: network rules of a cell |
| The card does not help with checksums or large pieces | When 1 to 1.4 Gbit/s in a virtual machine are too slow; M4 at the latest |
| Under a flood of false calls the oldest half-open one is dropped; no "SYN cookies" | A service open to the internet. fridolin has none |
| Groups (multicast) are received without being asked for, not announced to switches | Finding devices at home (mDNS) |
| The network of the time servers is trusted, by majority of three | Later: signed time (NTS) |
