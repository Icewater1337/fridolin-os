package pc

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"maps"
	"net/netip"
	"sync"
	"sync/atomic"
	"time"
)

// Net is the small network that a machine is in: it, and a router at the other end of
// the cable, which is this program. It gives the machine its address, and it is itself
// the other end of all that the machine connects to. What was said goes on to the
// outside as plain streams of bytes: nothing the machine has put into a packet ever
// gets any further.
type Net struct {
	Give    func(frame []byte) bool // to the machine's card
	Outside Outside
	Log     func(string, ...any)

	mu    sync.Mutex
	card  [6]byte
	conns map[flow]*conn
	dgram map[flow]*datagrams
	next  uint16 // our own ports, towards the machine
	id    uint16
	queue chan []byte

	came, went, asked atomic.Int64 // frames, and questions for its address
	here              atomic.Bool  // it uses the address
}

// State is for a look at a machine that seems to have no network.
func (n *Net) State() string {
	n.mu.Lock()
	defer n.mu.Unlock()
	return fmt.Sprintf("network: %d frames from it, %d to it, %d wait; it asked %d times for its address, uses it: %v; %d connections, %d other ways",
		n.came.Load(), n.went.Load(), len(n.queue), n.asked.Load(), n.here.Load(), len(n.conns), len(n.dgram))
}

// Outside is where the connections go.
type Outside interface {
	// Dial returns the connection, or an error if it is not there, or not allowed. Of
	// UDP each Read and Write is one packet.
	Dial(network string, to netip.AddrPort) (Stream, error)
	// Names answers a question about names.
	Names(question []byte) ([]byte, error)
}
type Stream interface {
	io.ReadWriteCloser
	CloseWrite() error
}

var (
	machineAt = [4]byte{10, 77, 0, 15}
	routerAt  = [4]byte{10, 77, 0, 1}
	routerMAC = [6]byte{0x52, 0x54, 0, 0x77, 0, 1}
)

const (
	netSegment = 1460
	netRoom    = 1 << 20 // bytes on their way in each direction of a connection
	netScale   = 5
	netMost    = 1024            // connections
	netLinger  = 3 * time.Second // after its end a connection is still known
	netFlows   = 256
	netQuiet   = 60 * time.Second // then a way for UDP is closed
)

type flow struct {
	mine, port uint16 // the machine's port, the other one's
	at         [4]byte
}

func NewNet(give func([]byte) bool, out Outside, log func(string, ...any)) *Net {
	n := &Net{Give: give, Outside: out, Log: log, conns: map[flow]*conn{}, dgram: map[flow]*datagrams{}, next: 40000, queue: make(chan []byte, 512)}
	go func() {
		for f := range n.queue {
			n.went.Add(1)
			n.Give(f)
		}
	}()
	return n
}

var be = binary.BigEndian

// Take is a frame that the machine has sent. checked: its sums are filled in; if not,
// it leaves that to the card, and nobody needs them here.
func (n *Net) Take(f []byte, checked bool) {
	if len(f) < 14 {
		return
	}
	n.came.Add(1)
	n.mu.Lock()
	copy(n.card[:], f[6:12])
	n.mu.Unlock()
	switch p := f[14:]; be.Uint16(f[12:]) {
	case 0x0806:
		if len(p) >= 28 && be.Uint16(p[6:]) == 1 && [4]byte(p[24:28]) == routerAt {
			a := append([]byte(nil), p[:28]...)
			a[7] = 2
			copy(a[18:], p[8:18])
			copy(a[8:], routerMAC[:])
			copy(a[14:], routerAt[:])
			n.send(0x0806, a, false)
		}
	case 0x0800:
		if len(p) < 20 || p[0]>>4 != 4 {
			return
		}
		head, size := int(p[0]&15)*4, int(be.Uint16(p[2:]))
		if size == 0 {
			size = len(p) // one piece larger than its field for that can say
		}
		if head < 20 || size < head || size > len(p) || be.Uint16(p[6:])&0x3fff != 0 {
			return // broken, or in pieces, which nobody sends any more
		}
		to := [4]byte(p[16:20])
		body := p[head:size]
		if [4]byte(p[12:16]) == machineAt && !n.here.Swap(true) {
			n.Log("it is in its network")
		}
		switch p[9] {
		case 1:
			if to == routerAt && len(body) >= 8 && body[0] == 8 {
				a := append([]byte(nil), body...)
				a[0], a[2], a[3] = 0, 0, 0
				be.PutUint16(a[2:], ^sum(0, a))
				n.sendIP(1, routerAt, a, false)
			}
		case 6:
			n.tcp(to, body)
		case 17:
			if len(body) >= 8 {
				n.udp(to, be.Uint16(body), be.Uint16(body[2:]), body[8:])
			}
		}
	}
}

// send gives a frame to the machine. Those that can be lost do not wait.
func (n *Net) send(kind uint16, p []byte, wait bool) {
	f := make([]byte, 14, 14+len(p))
	n.mu.Lock()
	copy(f, n.card[:])
	n.mu.Unlock()
	copy(f[6:], routerMAC[:])
	be.PutUint16(f[12:], kind)
	f = append(f, p...)
	if wait {
		n.queue <- f
		return
	}
	select {
	case n.queue <- f:
	default:
	}
}
func sum(s uint32, p []byte) uint16 {
	t := uint64(s)
	for ; len(p) >= 4; p = p[4:] {
		t += uint64(be.Uint32(p))
	}
	for i, b := range p {
		t += uint64(b) << (24 - 8*i)
	}
	for t>>16 != 0 {
		t = t>>16 + t&0xffff
	}
	return uint16(t)
}
func (n *Net) sendIP(kind byte, from [4]byte, body []byte, wait bool) {
	p := make([]byte, 20, 20+len(body))
	p[0] = 0x45
	be.PutUint16(p[2:], uint16(20+len(body)))
	n.mu.Lock()
	n.id++
	be.PutUint16(p[4:], n.id)
	n.mu.Unlock()
	p[6], p[8], p[9] = 0x40, 64, kind
	copy(p[12:], from[:])
	copy(p[16:], machineAt[:])
	be.PutUint16(p[10:], ^sum(0, p))
	n.send(0x0800, append(p, body...), wait)
}

// pseudo is the part of a sum that covers who talks to whom.
func pseudo(kind byte, from [4]byte, size int) uint32 {
	return uint32(sum(0, append(append(append([]byte{}, from[:]...), machineAt[:]...), 0, kind, byte(size>>8), byte(size))))
}

// ---- packets without a connection ----

type datagrams struct {
	s    Stream
	last time.Time
	wait [][]byte // until it is there
}

func (n *Net) sendUDP(from [4]byte, port, to uint16, data []byte) {
	if len(data) > 1472 {
		return
	}
	b := make([]byte, 8, 8+len(data))
	be.PutUint16(b, port)
	be.PutUint16(b[2:], to)
	be.PutUint16(b[4:], uint16(8+len(data)))
	b = append(b, data...)
	s := ^sum(pseudo(17, from, len(b)), b)
	if s == 0 {
		s = 0xffff
	}
	be.PutUint16(b[6:], s)
	n.sendIP(17, from, b, false)
}
func (n *Net) udp(to [4]byte, mine, port uint16, data []byte) {
	data = append([]byte(nil), data...)
	switch {
	case port == 67:
		n.address(data)
		return
	case to == routerAt:
		if port == 53 && len(data) >= 12 {
			go func() {
				if a, err := n.Outside.Names(data); err == nil {
					if len(a) > answerRoom(data) { // "ask again by TCP"
						a = append([]byte(nil), a[:12]...)
						a[2] |= 2
						copy(a[6:], make([]byte, 6))
						a = append(a, question(data)...)
					}
					n.sendUDP(routerAt, 53, mine, a)
				}
			}()
		}
		return
	case to[0] >= 224 || to == [4]byte{10, 77, 0, 255} || to[0] == 0:
		return // to everybody: there is nobody else
	}
	f := flow{mine, port, to}
	n.mu.Lock()
	defer n.mu.Unlock()
	d := n.dgram[f]
	if d == nil {
		if len(n.dgram) >= netFlows {
			return
		}
		d = &datagrams{}
		n.dgram[f] = d
		go n.flow(f, d)
	}
	d.last = time.Now()
	if d.s == nil {
		if len(d.wait) < 16 {
			d.wait = append(d.wait, data)
		}
		return
	}
	d.s.Write(data)
}

// answerRoom: so long may an answer in one packet be.
func answerRoom(q []byte) int {
	i := 12 + len(question(q))
	if be.Uint16(q[10:]) == 1 && len(q) >= i+11 && q[i] == 0 && be.Uint16(q[i+1:]) == 41 {
		return min(max(int(be.Uint16(q[i+3:])), 512), 1472)
	}
	return 512
}

// longNames answers questions about names that come by TCP, each with its length before it.
type longNames struct {
	ask func([]byte) ([]byte, error)
	got []byte
	in  *io.PipeWriter
	*io.PipeReader
}

func (n *Net) longNames() Stream {
	r, w := io.Pipe()
	return &longNames{ask: n.Outside.Names, in: w, PipeReader: r}
}
func (l *longNames) Write(b []byte) (int, error) {
	l.got = append(l.got, b...)
	for len(l.got) >= 2 {
		n := int(be.Uint16(l.got))
		if n < 12 || n > 512 {
			return 0, errors.New("this is no question")
		}
		if len(l.got) < 2+n {
			break
		}
		a, err := l.ask(l.got[2 : 2+n])
		if err != nil || len(a) > 0xffff {
			return 0, errors.New("no answer")
		}
		if _, err := l.in.Write(append(be.AppendUint16(nil, uint16(len(a))), a...)); err != nil {
			return 0, err
		}
		l.got = l.got[2+n:]
	}
	return len(b), nil
}
func (l *longNames) CloseWrite() error { return l.in.Close() }
func (l *longNames) Close() error      { l.in.Close(); return l.PipeReader.Close() }
func question(b []byte) []byte {
	i := 12
	for i < len(b) && b[i] != 0 {
		i += int(b[i]) + 1
	}
	return b[12:min(i+5, len(b))]
}

// flow passes on what comes back, until there is quiet for a while.
func (n *Net) flow(f flow, d *datagrams) {
	defer func() {
		n.mu.Lock()
		delete(n.dgram, f)
		n.mu.Unlock()
	}()
	s, err := n.Outside.Dial("udp", netip.AddrPortFrom(netip.AddrFrom4(f.at), f.port))
	if err != nil {
		time.Sleep(time.Second) // not again for each packet
		return
	}
	n.mu.Lock()
	d.s = s
	for _, p := range d.wait {
		s.Write(p)
	}
	d.wait = nil
	n.mu.Unlock()
	over := make(chan struct{})
	go func() {
		defer close(over)
		b := make([]byte, 1<<16)
		for {
			c, err := s.Read(b)
			if err != nil {
				return
			}
			n.mu.Lock()
			d.last = time.Now()
			n.mu.Unlock()
			n.sendUDP(f.at, f.port, f.mine, b[:c])
		}
	}()
	for t := time.NewTicker(10 * time.Second); ; {
		select {
		case <-over:
			t.Stop()
			s.Close()
			return
		case <-t.C:
			n.mu.Lock()
			quiet := time.Since(d.last)
			n.mu.Unlock()
			if quiet > netQuiet {
				s.Close()
			}
		}
	}
}

// address answers a machine that asks for its address (DHCP).
func (n *Net) address(b []byte) {
	if len(b) < 244 || b[0] != 1 || be.Uint32(b[236:]) != 0x63825363 {
		return
	}
	var kind byte
	for o := b[240:]; len(o) >= 2 && o[0] != 255; {
		if o[0] == 0 {
			o = o[1:]
			continue
		}
		if int(o[1])+2 > len(o) {
			return
		}
		if o[0] == 53 && o[1] == 1 {
			kind = o[2]
		}
		o = o[2+int(o[1]):]
	}
	n.asked.Add(1)
	if kind == 1 || kind == 3 && be.Uint32(b[12:]) == 0 {
		n.here.Store(false) // it has none so far
	}
	answer := map[byte]byte{1: 2, 3: 5, 8: 5}[kind]
	if answer == 0 {
		return
	}
	a := make([]byte, 240, 300)
	copy(a, b[:44])
	a[0] = 2
	copy(a[12:28], make([]byte, 16))
	copy(a[16:], machineAt[:])
	copy(a[20:], routerAt[:])
	be.PutUint32(a[236:], 0x63825363)
	a = append(a, 53, 1, answer, 54, 4)
	a = append(a, routerAt[:]...)
	a = append(a, 51, 4, 0, 1, 0x51, 0x80, 1, 4, 255, 255, 255, 0, 3, 4)
	a = append(append(a, routerAt[:]...), 6, 4)
	a = append(append(a, routerAt[:]...), 255)
	f := make([]byte, 28, 28+len(a))
	be.PutUint16(f[20:], 67)
	be.PutUint16(f[22:], 68)
	be.PutUint16(f[24:], uint16(8+len(a)))
	copy(f, []byte{0x45, 0, 0, 0, 0, 1, 0, 0, 64, 17, 0, 0, routerAt[0], routerAt[1], routerAt[2], routerAt[3], 255, 255, 255, 255})
	be.PutUint16(f[2:], uint16(28+len(a)))
	be.PutUint16(f[10:], ^sum(0, f[:20]))
	n.send(0x0800, append(f, a...), false)
}

// ---- connections (TCP) ----

const (
	tcpFin = 1
	tcpSyn = 2
	tcpRst = 4
	tcpPsh = 8
	tcpAck = 16
)

// conn is one of them. The way between the machine and us loses next to nothing; so
// what does not come in order has to come again, and there are no finer methods.
type conn struct {
	n *Net
	f flow

	mu     sync.Mutex
	change *sync.Cond
	s      Stream
	ours   bool // we have called the machine, not it us
	up     bool // both sides know each other
	dead   bool
	done   bool        // dead, as both have said and heard all
	ended  atomic.Bool // dead, for those who hold n.mu: c.mu comes before that

	// From the machine to the outside.
	want   uint32 // the next byte
	in     [][]byte
	inside int // bytes in there
	told   int // the room that it knows of
	inOver bool

	// From the outside to the machine.
	first   uint32 // the first byte that it has not confirmed
	out     []byte // from there on
	sent    int    // so many of these are on their way
	room    int    // that it has
	scale   uint
	segment int
	outOver bool // there will be no more
	finSent bool
	finGot  bool
	timer   *time.Timer
	tries   int
}

func (n *Net) tcp(to [4]byte, b []byte) {
	if len(b) < 20 {
		return
	}
	head := int(b[12]>>4) * 4
	if head < 20 || head > len(b) {
		return
	}
	f := flow{be.Uint16(b), be.Uint16(b[2:]), to}
	seq, ack, flags := be.Uint32(b[4:]), be.Uint32(b[8:]), b[13]
	data := b[head:]
	n.mu.Lock()
	c := n.conns[f]
	fresh := false
	if flags&(tcpSyn|tcpAck|tcpRst) == tcpSyn && (c == nil || c.ended.Load()) && n.more() {
		c = n.newConn(f)
		fresh = true
	}
	n.mu.Unlock()
	if c == nil {
		if flags&tcpRst == 0 {
			end := seq + uint32(len(data)) + uint32(flags&1) + uint32(flags>>1&1)
			n.segment(f, ack, end, tcpRst|tcpAck, 0, nil, nil, false)
		}
		return
	}
	if fresh {
		c.mu.Lock()
		c.want = seq + 1
		c.options(b[20:head], int(be.Uint16(b[14:])))
		c.mu.Unlock()
		go c.begin()
		return
	}
	c.take(seq, ack, flags, int(be.Uint16(b[14:])), data, b[20:head])
}
func (n *Net) newConn(f flow) *conn {
	c := &conn{n: n, f: f, told: netRoom, segment: 536}
	c.change = sync.NewCond(&c.mu)
	c.first = uint32(time.Now().UnixNano() >> 8)
	n.conns[f] = c
	return c
}

// segment sends one.
func (n *Net) segment(f flow, seq, ack uint32, flags byte, window int, options, data []byte, wait bool) {
	b := make([]byte, 20, 20+len(options)+len(data))
	be.PutUint16(b, f.port)
	be.PutUint16(b[2:], f.mine)
	be.PutUint32(b[4:], seq)
	be.PutUint32(b[8:], ack)
	b[12], b[13] = byte(20+len(options))/4<<4, flags
	be.PutUint16(b[14:], uint16(min(window, 0xffff)))
	b = append(append(b, options...), data...)
	be.PutUint16(b[16:], ^sum(pseudo(6, f.at, len(b)), b))
	n.sendIP(6, f.at, b, wait)
}
func (c *conn) options(o []byte, window int) {
	c.scale = 0
	scaled := false
	for len(o) > 0 && o[0] != 0 {
		if o[0] == 1 {
			o = o[1:]
			continue
		}
		if len(o) < 2 || int(o[1]) < 2 || int(o[1]) > len(o) {
			break
		}
		switch {
		case o[0] == 2 && o[1] == 4:
			c.segment = min(max(int(be.Uint16(o[2:])), 536), netSegment)
		case o[0] == 3 && o[1] == 3:
			c.scale, scaled = uint(min(o[2], 14)), true
		}
		o = o[o[1]:]
	}
	if !scaled {
		c.told = -1 // it does not know the word: 64 KB at most
	}
	c.room = window
}

// window is the room that we have for the machine.
func (c *conn) window() int {
	free := max(netRoom-c.inside, 0)
	if c.told < 0 {
		return min(free, 0xffff)
	}
	c.told = free
	return free >> netScale
}
func (c *conn) hello(flags byte) {
	o := []byte{2, 4, netSegment >> 8, netSegment & 0xff}
	if c.told >= 0 {
		o = append(o, 1, 3, 3, netScale)
	}
	c.n.segment(c.f, c.first, c.want, flags, 0xffff, o, nil, false)
}

// begin finds the other end of a connection that the machine wants.
func (c *conn) begin() {
	var s Stream
	var err error
	if c.f.at == routerAt && c.f.port == 53 {
		s = c.n.longNames()
	} else {
		s, err = c.n.Outside.Dial("tcp", netip.AddrPortFrom(netip.AddrFrom4(c.f.at), c.f.port))
	}
	c.mu.Lock()
	if err != nil || c.dead {
		if !c.dead {
			c.n.segment(c.f, 0, c.want, tcpRst|tcpAck, 0, nil, nil, false)
			c.gone()
		}
		c.mu.Unlock()
		if s != nil {
			s.Close()
		}
		return
	}
	c.s = s
	c.hello(tcpSyn | tcpAck)
	c.watch()
	c.mu.Unlock()
}

// Connect connects to a port of the machine from outside. hello is called when that is
// done, before the first byte.
func (n *Net) Connect(port uint16, s Stream, hello func()) error {
	n.mu.Lock()
	var c *conn
	for range 1000 {
		n.next = max(n.next+1, 40000)
		f := flow{port, n.next, routerAt}
		if n.conns[f] == nil && n.more() {
			c = n.newConn(f)
			break
		}
	}
	n.mu.Unlock()
	if c == nil {
		return errors.New("too many connections")
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	c.s, c.ours = s, true
	c.hello(tcpSyn)
	c.watch()
	for !c.up && !c.dead {
		c.change.Wait()
	}
	if c.dead {
		return errors.New("the machine does not answer there")
	}
	hello()
	c.start()
	return nil
}

// more says whether there may be another one. With n.mu held.
func (n *Net) more() bool {
	if len(n.conns) >= netMost {
		maps.DeleteFunc(n.conns, func(_ flow, c *conn) bool { return c.ended.Load() })
	}
	return len(n.conns) < netMost
}

// gone ends it. With c.mu held. One that ended as it should is known for a little while
// longer: the machine may still tell of its room, and would throw away what it has not
// read yet if it heard then that there is no such connection.
func (c *conn) gone() {
	if c.dead {
		return
	}
	c.dead = true
	c.ended.Store(true)
	c.change.Broadcast()
	if c.timer != nil {
		c.timer.Stop()
	}
	s, done := c.s, c.done
	c.out, c.sent = nil, 0
	forget := func() {
		c.n.mu.Lock()
		if c.n.conns[c.f] == c {
			delete(c.n.conns, c.f)
		}
		c.n.mu.Unlock()
	}
	if done {
		time.AfterFunc(netLinger, forget)
	}
	go func() {
		if s != nil {
			s.Close()
		}
		if !done {
			forget()
		}
	}()
}

// watch: if nothing is confirmed for a while, it is sent again. With c.mu held.
func (c *conn) watch() {
	if c.timer != nil {
		c.timer.Stop()
	}
	if c.dead || c.up && c.sent == 0 && (!c.finSent || c.finGot) && !(len(c.out) > 0 && c.room == 0) {
		return
	}
	c.timer = time.AfterFunc(300*time.Millisecond<<min(c.tries, 6), func() {
		c.mu.Lock()
		defer c.mu.Unlock()
		if c.dead {
			return
		}
		if c.tries++; c.tries > 10 {
			c.n.segment(c.f, c.first, c.want, tcpRst|tcpAck, 0, nil, nil, false)
			c.gone()
			return
		}
		switch {
		case !c.up && c.ours:
			c.hello(tcpSyn)
		case !c.up:
			c.hello(tcpSyn | tcpAck)
		case len(c.out) > 0 && c.room == 0: // is there room again?
			c.n.segment(c.f, c.first-1, c.want, tcpAck, c.window(), nil, nil, false)
		default:
			c.sent, c.finSent = 0, false
			c.change.Broadcast()
		}
		c.watch()
	})
}

func (c *conn) take(seq, ack uint32, flags byte, window int, data, options []byte) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.dead {
		if c.done && flags&tcpRst == 0 && (len(data) > 0 || flags&tcpFin != 0) {
			c.n.segment(c.f, c.first+1, c.want, tcpAck, c.window(), nil, nil, false) // it has not heard us
		}
		return
	}
	if flags&tcpRst != 0 {
		if c.inOver && c.finSent {
			// It said all, we have all, and it has forgotten us. What is still here goes out.
			c.first += uint32(len(c.out))
			c.out, c.sent, c.finGot = nil, 0, true
			c.change.Broadcast()
			c.watch()
			c.finished()
			return
		}
		if c.ours && !c.up || seq-c.want < netRoom {
			c.gone()
		}
		return
	}
	if !c.up {
		switch {
		case c.s == nil:
			return // its question comes again, as we have no answer yet
		case flags&tcpAck == 0:
			if flags&tcpSyn != 0 {
				c.hello(tcpSyn | tcpAck)
			}
			return
		case ack != c.first+1:
			return
		}
		if c.ours {
			if flags&tcpSyn == 0 {
				return
			}
			c.want = seq + 1
			c.options(options, window)
			c.n.segment(c.f, ack, c.want, tcpAck, c.window(), nil, nil, false)
			c.first++
			c.up = true
			c.change.Broadcast()
			c.watch()
			return
		}
		c.first++
		c.start()
	}
	if flags&tcpSyn != 0 {
		c.n.segment(c.f, c.first+uint32(c.sent), c.want, tcpAck, c.window(), nil, nil, false)
		return
	}
	if flags&tcpAck != 0 {
		c.confirmed(ack, window<<c.scale)
	}
	if len(data) == 0 && flags&tcpFin == 0 {
		if seq != c.want && seq+1 == c.want {
			c.n.segment(c.f, c.first+uint32(c.sent), c.want, tcpAck, c.window(), nil, nil, false) // "still there?"
		}
		return
	}
	// What is there already may come again in front of what is new.
	if old := c.want - seq; old > 0 && old <= uint32(len(data)) {
		data, seq = data[old:], c.want
	}
	if seq == c.want && !c.inOver && len(data) <= netRoom-c.inside {
		if len(data) > 0 {
			c.in = append(c.in, append([]byte(nil), data...))
			c.inside += len(data)
			c.want += uint32(len(data))
		}
		if flags&tcpFin != 0 {
			c.want++
			c.inOver = true
		}
		c.change.Broadcast()
	}
	c.n.segment(c.f, c.first+uint32(c.sent)+c.fin(), c.want, tcpAck, c.window(), nil, nil, false)
	c.finished()
}
func (c *conn) fin() uint32 {
	if c.finSent {
		return 1
	}
	return 0
}
func (c *conn) confirmed(ack uint32, room int) {
	most := uint32(c.sent) + c.fin()
	if n := ack - c.first; n <= most || n <= uint32(len(c.out))+1 && n < 1<<30 {
		if n > 0 {
			c.tries = 0
			if n > uint32(len(c.out)) {
				c.finGot, c.finSent = true, true
				n = uint32(len(c.out))
			}
			c.out = c.out[n:]
			c.first += n
			c.sent = max(c.sent-int(n), 0)
		}
		c.room = room
		c.change.Broadcast()
		c.watch()
		c.finished()
	}
}

// finished: both have said all, and heard it.
func (c *conn) finished() {
	if c.inOver && c.finGot && len(c.in) == 0 && !c.dead {
		c.done = true
		c.gone()
	}
}

// start: from now on bytes move. With c.mu held.
func (c *conn) start() {
	c.up, c.tries = true, 0
	c.change.Broadcast()
	go c.toOutside()
	go c.fromOutside()
	go c.toMachine()
}
func (c *conn) broken() {
	c.mu.Lock()
	if !c.dead {
		c.n.segment(c.f, c.first+uint32(c.sent), c.want, tcpRst|tcpAck, 0, nil, nil, false)
		c.gone()
	}
	c.mu.Unlock()
}
func (c *conn) toOutside() {
	for {
		c.mu.Lock()
		for len(c.in) == 0 && !c.inOver && !c.dead {
			c.change.Wait()
		}
		if c.dead {
			c.mu.Unlock()
			return
		}
		if len(c.in) == 0 {
			c.mu.Unlock()
			c.s.CloseWrite()
			c.mu.Lock()
			c.finished()
			c.mu.Unlock()
			return
		}
		b := c.in[0]
		c.mu.Unlock()
		if _, err := c.s.Write(b); err != nil {
			c.broken()
			return
		}
		c.mu.Lock()
		c.in = c.in[1:]
		c.inside -= len(b)
		if !c.inOver && (c.told >= 0 && c.told < netRoom/2 && netRoom-c.inside >= netRoom/2 || c.told < 0 && c.inside == 0) {
			c.n.segment(c.f, c.first+uint32(c.sent)+c.fin(), c.want, tcpAck, c.window(), nil, nil, false) // there is room again
		}
		c.mu.Unlock()
	}
}
func (c *conn) fromOutside() {
	b := make([]byte, 64<<10)
	for {
		k, err := c.s.Read(b)
		c.mu.Lock()
		for k > 0 && len(c.out) > netRoom && !c.dead {
			c.change.Wait()
		}
		c.out = append(c.out, b[:k]...)
		if err != nil {
			c.outOver = true
		}
		c.change.Broadcast()
		dead := c.dead
		c.mu.Unlock()
		if err != nil && !errors.Is(err, io.EOF) && !dead {
			c.broken()
		}
		if err != nil || dead {
			return
		}
	}
}
func (c *conn) toMachine() {
	c.mu.Lock()
	defer c.mu.Unlock()
	for !c.dead {
		k := min(len(c.out)-c.sent, c.room-c.sent, c.segment)
		over := c.outOver && c.sent == len(c.out) && !c.finSent
		if k <= 0 && !over {
			if c.finGot {
				return
			}
			c.change.Wait()
			continue
		}
		flags := byte(tcpAck)
		var data []byte
		seq := c.first + uint32(c.sent)
		if k > 0 {
			data = append(data, c.out[c.sent:c.sent+k]...)
			c.sent += k
			if c.sent == len(c.out) {
				flags |= tcpPsh
			}
		} else {
			flags |= tcpFin
			c.finSent = true
		}
		if c.sent <= k || over {
			c.watch()
		}
		ack, w := c.want, c.window()
		c.mu.Unlock()
		c.n.segment(c.f, seq, ack, flags, w, nil, data, true)
		c.mu.Lock()
	}
}
