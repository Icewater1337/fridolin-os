package main

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"math/rand/v2"
	"net"
	"os"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"
)

// Addresses for the network cards from the network itself: DHCP (RFC 2131) for
// IPv4. IPv6 the kernel does alone, but for the name servers.

var online = make(chan struct{}) // closed when a card has its first address
var firstOnline sync.Once

var servers = struct { // for names, by card
	sync.Mutex
	from map[string][]string
	old  string
}{from: map[string][]string{}}

func tell(f string, a ...any) error {
	return os.WriteFile("/dev/net", []byte(fmt.Sprintf(f, a...)), 0)
}
func network() {
	b, err := os.ReadFile("/dev/net")
	if err != nil {
		say("no network: %v", err)
		return
	}
	for _, l := range strings.Split(string(b), "\n") {
		if f := strings.Fields(l); len(f) > 2 && f[0] == "card" {
			if mac, err := net.ParseMAC(f[2]); err == nil {
				go lease(f[1], mac)
			}
		}
	}
	// What routers say about name servers for IPv6 may come at any time.
	for ; ; time.Sleep(3 * time.Second) {
		b, _ := os.ReadFile("/dev/net")
		found := map[string][]string{}
		for _, l := range strings.Split(string(b), "\n") {
			if f := strings.Fields(l); len(f) > 2 && f[0] == "names" {
				found[f[1]] = append(found[f[1]], f[2])
			}
		}
		for card, l := range found {
			names(card+" ipv6", l)
		}
	}
}

// names writes /etc/resolv.conf when something changed.
func names(from string, list []string) {
	servers.Lock()
	defer servers.Unlock()
	servers.from[from] = list
	// IPv4 ones first: more networks have those right.
	var all, six []string
	for k, l := range servers.from {
		if strings.HasSuffix(k, "ipv6") {
			six = append(six, l...)
		} else {
			all = append(all, l...)
		}
	}
	slices.Sort(six)
	all = append(all, six...)
	text := ""
	for _, a := range all[:min(3, len(all))] {
		text += "nameserver " + a + "\n"
	}
	if text != servers.old {
		if os.WriteFile("/etc/resolv.conf.new", []byte(text), 0o644) == nil && os.Rename("/etc/resolv.conf.new", "/etc/resolv.conf") == nil {
			servers.old = text
		}
	}
}

type offer struct {
	address, server, router net.IP
	bits                    int
	names                   []string
	kind                    byte
	seconds, renew, rebind  uint32
}

const discover, offered, request, ack, nak = 1, 2, 3, 5, 6

// lease keeps an address for a card, for as long as the machine runs.
func lease(card string, mac net.HardwareAddr) {
	wait := time.Second
	for {
		o, err := newLease(card, mac)
		if err != nil {
			time.Sleep(wait + time.Duration(rand.Int64N(int64(time.Second))))
			wait = min(2*wait, 30*time.Second)
			continue
		}
		wait = time.Second
		use(card, o)
		say("%s has the address %s", card, o.address)
		firstOnline.Do(func() { close(online) })
		keep(card, mac, o)
		tell("remove %s %s/%d", card, o.address, o.bits)
		say("%s has lost its address", card)
	}
}
func use(card string, o *offer) {
	if err := tell("address %s %s/%d for %d", card, o.address, o.bits, o.seconds); err != nil {
		say("%s: the address %s/%d is refused: %v", card, o.address, o.bits, err)
	}
	if o.router != nil {
		tell("router %s %s", card, o.router)
	}
	names(card, o.names)
}

// keep renews in time, and returns when the address must not be used any more.
func keep(card string, mac net.HardwareAddr, o *offer) {
	got := time.Now()
	for {
		at := func(s uint32) time.Time { return got.Add(time.Duration(s) * time.Second) }
		time.Sleep(time.Until(at(o.renew)))
		var n *offer
		err := errors.New("")
		for err != nil && time.Now().Before(at(o.seconds)) {
			// Later any server will do.
			to := o.server
			if time.Now().After(at(o.rebind)) {
				to = net.IPv4bcast
			}
			asked := time.Now()
			n, err = renewLease(card, mac, o, to)
			if err == nil && n.kind == nak {
				return
			}
			if err == nil {
				got = asked
				break
			}
			time.Sleep(min(time.Minute, max(time.Second, time.Until(at(o.seconds))/8)))
		}
		if err != nil {
			return
		}
		same := n.address.Equal(o.address)
		if !same {
			tell("remove %s %s/%d", card, o.address, o.bits)
		}
		use(card, n)
		o = n
	}
}

type talk struct {
	net.PacketConn
	mac net.HardwareAddr
	id  uint32
}

func open(card string, mac net.HardwareAddr) (*talk, error) {
	lc := net.ListenConfig{Control: func(_, _ string, c syscall.RawConn) error {
		var err error
		c.Control(func(fd uintptr) {
			err = errors.Join(syscall.SetsockoptInt(int(fd), syscall.SOL_SOCKET, syscall.SO_BROADCAST, 1),
				syscall.SetsockoptInt(int(fd), syscall.SOL_SOCKET, syscall.SO_REUSEADDR, 1),
				syscall.SetsockoptString(int(fd), syscall.SOL_SOCKET, syscall.SO_BINDTODEVICE, card))
		})
		return err
	}}
	c, err := lc.ListenPacket(context.Background(), "udp4", "0.0.0.0:68")
	if err != nil {
		return nil, err
	}
	return &talk{c, mac, rand.Uint32()}, nil
}

// send asks a server. options are kind, length, contents.
func (t *talk) send(to, own net.IP, kind byte, options ...byte) error {
	b := make([]byte, 240, 300)
	b[0], b[1], b[2] = 1, 1, 6
	binary.BigEndian.PutUint32(b[4:], t.id)
	if own != nil {
		copy(b[12:], own.To4())
	} else {
		b[10] = 0x80 // we have no address yet: answer to everybody
	}
	copy(b[28:], t.mac)
	copy(b[236:], []byte{99, 130, 83, 99})
	b = append(b, 53, 1, kind, 61, 7, 1)
	b = append(b, t.mac...)
	b = append(b, 55, 6, 1, 3, 6, 51, 58, 59, 12, 8)
	b = append(b, "fridolin"...)
	b = append(b, options...)
	b = append(b, 255)
	for len(b) < 300 {
		b = append(b, 0)
	}
	_, err := t.WriteTo(b, &net.UDPAddr{IP: to, Port: 67})
	return err
}

// answer waits for one of these kinds.
func (t *talk) answer(wait time.Duration, kinds ...byte) (*offer, error) {
	t.SetReadDeadline(time.Now().Add(wait))
	b := make([]byte, 2048)
	for {
		n, _, err := t.ReadFrom(b)
		if err != nil {
			return nil, err
		}
		if o := parse(b[:n], t.id, t.mac); o != nil && slices.Contains(kinds, o.kind) {
			return o, nil
		}
	}
}
func parse(b []byte, id uint32, mac net.HardwareAddr) *offer {
	if len(b) < 240 || b[0] != 2 || binary.BigEndian.Uint32(b[4:]) != id || !slices.Equal(b[28:34], mac) || !slices.Equal(b[236:240], []byte{99, 130, 83, 99}) {
		return nil
	}
	ip := func(b []byte) net.IP { return net.IPv4(b[0], b[1], b[2], b[3]) }
	o := &offer{address: ip(b[16:]), bits: 24}
	for b = b[240:]; len(b) >= 2 && b[0] != 255; {
		if b[0] == 0 {
			b = b[1:]
			continue
		}
		n := int(b[1])
		if len(b) < 2+n {
			return nil
		}
		v := b[2 : 2+n]
		switch k := b[0]; {
		case k == 53 && n == 1:
			o.kind = v[0]
		case k == 1 && n == 4:
			if ones, size := net.IPMask(v).Size(); size == 32 {
				o.bits = ones
			}
		case k == 3 && n >= 4:
			o.router = ip(v)
		case k == 6:
			for ; len(v) >= 4; v = v[4:] {
				o.names = append(o.names, ip(v).String())
			}
		case k == 54 && n == 4:
			o.server = ip(v)
		case k == 51 && n == 4:
			o.seconds = binary.BigEndian.Uint32(v)
		case k == 58 && n == 4:
			o.renew = binary.BigEndian.Uint32(v)
		case k == 59 && n == 4:
			o.rebind = binary.BigEndian.Uint32(v)
		}
		b = b[2+n:]
	}
	if o.kind != nak && (o.server == nil || o.address.IsUnspecified() || !o.address.IsGlobalUnicast()) {
		return nil
	}
	// Too short ones would keep us busy; "for ever" is a big number, too.
	o.seconds = min(max(o.seconds, 20), 400*86400)
	if o.renew < 10 || o.renew >= o.seconds {
		o.renew = o.seconds / 2
	}
	if o.rebind <= o.renew || o.rebind >= o.seconds {
		o.rebind = o.renew + (o.seconds-o.renew)*3/4
	}
	return o
}
func newLease(card string, mac net.HardwareAddr) (*offer, error) {
	t, err := open(card, mac)
	if err != nil {
		return nil, err
	}
	defer t.Close()
	if err := t.send(net.IPv4bcast, nil, discover); err != nil {
		return nil, err
	}
	o, err := t.answer(2*time.Second, offered)
	if err != nil {
		return nil, err
	}
	for range 3 {
		if err := t.send(net.IPv4bcast, nil, request, append(append([]byte{50, 4}, o.address.To4()...), append([]byte{54, 4}, o.server.To4()...)...)...); err != nil {
			return nil, err
		}
		a, e := t.answer(2*time.Second, ack, nak)
		if e == nil && a.kind == nak {
			return nil, errors.New("refused")
		}
		if err = e; err == nil {
			return a, nil
		}
	}
	return nil, err
}
func renewLease(card string, mac net.HardwareAddr, o *offer, to net.IP) (*offer, error) {
	t, err := open(card, mac)
	if err != nil {
		return nil, err
	}
	defer t.Close()
	if err := t.send(to, o.address, request); err != nil {
		return nil, err
	}
	return t.answer(3*time.Second, ack, nak)
}
