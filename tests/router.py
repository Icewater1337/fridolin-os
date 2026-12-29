#!/usr/bin/python3
# A small network for the first program to come up in: hands out addresses for
# a few seconds each, answers every name, and tells the time: two hours ahead,
# but for one server that is a year behind. The third time it is asked to
# renew an address it refuses. system.sh runs it in the second machine.
import socket, struct, threading, time
ME = "10.8.0.1"; LIAR = "10.8.0.3"
for a in (ME, LIAR):
    with open("/dev/net", "w") as f: f.write(f"address eth0 {a}/24")
def dhcp():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1); s.bind(("0.0.0.0", 67)); last = 50; renewed = 0
    while True:
        b, who = s.recvfrom(2000)
        if len(b) < 240 or b[0] != 1: continue
        o, i = {}, 240
        while i + 1 < len(b) and b[i] != 255:
            if b[i] == 0: i += 1; continue
            o[b[i]] = b[i + 2:i + 2 + b[i + 1]]; i += 2 + b[i + 1]
        kind = o.get(53, b"\0")[0]; own = socket.inet_ntoa(b[12:16]); answer = {1: 2, 3: 5}.get(kind)
        if answer is None: continue
        if own != "0.0.0.0":
            renewed += 1
            if renewed == 3: answer = 6; last += 1; print("refused to renew", own, flush=True)
            elif own != f"10.8.0.{last}": answer = 6
            else: print("renewed", own, flush=True)
        elif kind == 3: print("gave", f"10.8.0.{last}", "to", o.get(12, b"?").decode(), flush=True)
        r = bytes([2, 1, 6, 0]) + b[4:8] + bytes(8) + (bytes(4) if answer == 6 else socket.inet_aton(f"10.8.0.{last}")) + bytes(8) + b[28:44] + bytes(192) + bytes([99, 130, 83, 99, 53, 1, answer, 54, 4]) + socket.inet_aton(ME)
        if answer != 6: r += bytes([51, 4]) + struct.pack("!I", 24) + bytes([58, 4]) + struct.pack("!I", 10) + bytes([59, 4]) + struct.pack("!I", 18) + bytes([1, 4, 255, 255, 255, 0, 3, 4]) + socket.inet_aton(ME) + bytes([6, 4]) + socket.inet_aton(ME)
        s.sendto(r + b"\xff", (own if own != "0.0.0.0" else "255.255.255.255", 68))
def names():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind((ME, 53))
    while True:
        b, who = s.recvfrom(2000); i = 12
        while b[i]: i += 1 + b[i]
        kind, = struct.unpack("!H", b[i + 1:i + 3]); q = b[12:i + 5]
        a = b"" if kind != 1 else b"\xc0\x0c\0\1\0\1\0\0\0\x3c\0\4" + socket.inet_aton(LIAR if b"ptb" in q else ME)
        s.sendto(b[:2] + b"\x81\x80\0\1" + (b"\0\1" if a else b"\0\0") + bytes(4) + q + a, who)
def clock(own, wrong):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind((own, 123))
    while True:
        b, who = s.recvfrom(2000); t = time.time() + wrong + 2208988800; now = struct.pack("!II", int(t), int(t % 1 * 2**32))
        s.sendto(bytes([0x24, 2, 6, 0xec]) + bytes(8) + b"TEST" + now + b[40:48] + now + now, who)
for f in (dhcp, names, lambda: clock(ME, 7200), lambda: clock(LIAR, -365 * 86400)): threading.Thread(target=f).start()
print("router ready", flush=True)
