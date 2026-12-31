package main

import (
	"container/heap"
	"encoding/binary"
	"fmt"
	"io"
	"math/rand/v2"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

// A network cable with two ends that treats packets badly. How badly is said
// in words, at the start or by a machine that sends them as a UDP packet to
// port 9999 (which goes no further):
//
//	loss=2      so many of a hundred packets get lost
//	burst=5     and with each one so many of the following ones
//	reorder=5   so many of a hundred come late, by up to late=5 ms
//	dup=1       so many of a hundred come twice; with once=1 not those that
//	            open a connection
//	damage=1    so many of a hundred have a wrong bit
//	noise=10    after so many of a hundred comes a changed copy whose
//	            checksums are right: what somebody might send who means harm
//	delay=10    milliseconds each packet travels
//	rate=100    megabits per second; queue=20 is how many ms of it may wait
//	mtu=1400    longer packets vanish; with tell=1 the sender is told
//	cut=1       nothing passes
//	seed=1      for the dice
type habits struct {
	loss, reorder, dup, damage, noise float64
	burst, mtu                        int
	delay, late, queue                time.Duration
	rate                              float64
	tell, cut, once                   bool
}

var perfect = habits{late: 5 * time.Millisecond, queue: 20 * time.Millisecond}

type cable struct {
	mu   sync.Mutex
	h    habits
	dice *rand.Rand
	ends [2]*end
	// What happened, for whoever wonders.
	passed, lost, damaged, noisy int
}
type end struct {
	c      net.Conn
	write  sync.Mutex
	free   time.Time // when the line has room for the next packet
	burst  int
	last   time.Time // when the last one of a burst got lost
	late   queue
	wake   chan struct{}
	number int
	spare  bool
	spared int
	recent [32][]byte // what it got last, see `crashed`
}

// crashed: QEMU gave up at a check of its own. Then the packets that came last may tell why.
var crashed bool

type waiting struct {
	at     time.Time
	number int
	b      []byte
}
type queue []waiting

func (q queue) Len() int { return len(q) }
func (q queue) Less(i, j int) bool {
	return q[i].at.Before(q[j].at) || q[i].at.Equal(q[j].at) && q[i].number < q[j].number
}
func (q queue) Swap(i, j int) { q[i], q[j] = q[j], q[i] }
func (q *queue) Push(x any)   { *q = append(*q, x.(waiting)) }
func (q *queue) Pop() any {
	o := *q
	x := o[len(o)-1]
	*q = o[:len(o)-1]
	return x
}

func (h *habits) set(words string) error {
	for _, w := range strings.FieldsFunc(words, func(r rune) bool { return r == ' ' || r == ',' || r == '\n' }) {
		if w == "perfect" {
			*h = perfect
			continue
		}
		k, v, _ := strings.Cut(w, "=")
		f, err := strconv.ParseFloat(v, 64)
		if err != nil {
			return fmt.Errorf("cable: %q", w)
		}
		ms := time.Duration(f * float64(time.Millisecond))
		switch k {
		case "loss":
			h.loss = f
		case "burst":
			h.burst = int(f)
		case "reorder":
			h.reorder = f
		case "late":
			h.late = ms
		case "dup":
			h.dup = f
		case "damage":
			h.damage = f
		case "noise":
			h.noise = f
		case "delay":
			h.delay = ms
		case "rate":
			h.rate = f
		case "queue":
			h.queue = ms
		case "mtu":
			h.mtu = int(f)
		case "tell":
			h.tell = f != 0
		case "cut":
			h.cut = f != 0
		case "once":
			h.once = f != 0
		case "seed":
		default:
			return fmt.Errorf("cable: %q", w)
		}
	}
	return nil
}

// startCable returns for each end what QEMU has to be told.
//
// spare: the cards at its ends are Intel's as older versions of QEMU play them.
func startCable(words string, spare bool) ([2]string, func() error, error) {
	var out [2]string
	c := &cable{h: perfect}
	seed := uint64(1)
	for _, w := range strings.FieldsFunc(words, func(r rune) bool { return r == ',' || r == ' ' }) {
		if s, ok := strings.CutPrefix(w, "seed="); ok {
			seed, _ = strconv.ParseUint(s, 10, 64)
		}
	}
	c.dice = rand.New(rand.NewPCG(seed, 7))
	if err := c.h.set(words); err != nil {
		return out, nil, err
	}
	dir, err := os.MkdirTemp("", "cable")
	if err != nil {
		return out, nil, err
	}
	var ready sync.WaitGroup
	for i := range 2 {
		path := filepath.Join(dir, strconv.Itoa(i))
		l, err := net.Listen("unix", path)
		if err != nil {
			return out, nil, err
		}
		out[i] = "stream,server=off,addr.type=unix,addr.path=" + path
		c.ends[i] = &end{wake: make(chan struct{}, 1), spare: spare}
		ready.Add(1)
		go func() {
			x, err := l.Accept()
			l.Close()
			if err != nil {
				return
			}
			c.ends[i].c = x
			ready.Done()
			ready.Wait()
			go c.ends[i].deliver(&c.mu)
			c.read(i, x)
		}()
	}
	stop := func() error {
		c.mu.Lock()
		defer c.mu.Unlock()
		fmt.Printf("cable: %d packets passed, %d lost, %d damaged, %d made up, %d too much for QEMU\n", c.passed, c.lost, c.damaged, c.noisy, c.ends[0].spared+c.ends[1].spared)
		for i, e := range c.ends {
			for _, b := range e.recent {
				if crashed {
					fmt.Printf("cable: end %d got %d bytes: %x\n", i, len(b), b[:min(len(b), 120)])
				}
			}
		}
		return os.Remove(dir)
	}
	return out, stop, nil
}

// read takes what one machine sends.
func (c *cable) read(from int, r io.Reader) {
	var n [4]byte
	for {
		if _, err := io.ReadFull(r, n[:]); err != nil {
			return
		}
		b := make([]byte, binary.BigEndian.Uint32(n[:]))
		if _, err := io.ReadFull(r, b); err != nil {
			return
		}
		c.mu.Lock()
		c.treat(from, b)
		c.mu.Unlock()
	}
}

func (c *cable) chance(percent float64) bool {
	return percent > 0 && c.dice.Float64()*100 < percent
}

// opens tells whether a packet is the first of a TCP connection's side.
func opens(b []byte) bool {
	at := 14 + 40
	if len(b) > 34 && b[12] == 8 && b[13] == 0 && b[23] == 6 {
		at = 14 + int(b[14]&15)*4
	} else if len(b) < 54 || b[12] != 0x86 || b[13] != 0xdd || b[20] != 6 {
		return false
	}
	return len(b) > at+13 && b[at+13]&2 != 0
}

func (c *cable) treat(from int, b []byte) {
	if w, ok := order(b); ok {
		if err := c.h.set(w); err != nil {
			fmt.Println(err)
		}
		return
	}
	to, h := c.ends[1-from], &c.h
	if to.burst > 0 && time.Since(to.last) < 10*time.Millisecond {
		to.burst--
		to.last = time.Now()
		c.lost++
		return
	}
	if h.cut || c.chance(h.loss) {
		to.burst, to.last = h.burst, time.Now()
		c.lost++
		return
	}
	if h.mtu > 0 && len(b) > 14+h.mtu {
		c.lost++
		if a := tooBig(b, h.mtu); h.tell && a != nil {
			c.ends[from].put(a, time.Now())
		}
		return
	}
	at := time.Now()
	if h.rate > 0 {
		if to.free.Before(at) {
			to.free = at
		}
		if to.free.Sub(at) > h.queue {
			c.lost++
			return
		}
		to.free = to.free.Add(time.Duration(float64(len(b)+24) * 8000 / h.rate))
		at = to.free
	}
	at = at.Add(h.delay)
	c.passed++
	if c.chance(h.noise) {
		if m := c.mutant(b); m != nil {
			c.noisy++
			to.put(m, at)
		}
	}
	if c.chance(h.dup) && !(h.once && opens(b)) {
		to.put(b, at.Add(time.Duration(c.dice.Float64()*float64(h.late))))
	}
	if c.chance(h.reorder) {
		at = at.Add(time.Duration(c.dice.Float64() * float64(h.late)))
	}
	// Real cards check what comes in; so only what has a checksum of its
	// own is damaged.
	if len(b) > 34 && b[12] != 8 || len(b) > 34 && b[13] == 0 {
		if c.chance(h.damage) {
			b = append([]byte(nil), b...)
			b[14+c.dice.IntN(len(b)-14)] ^= 1 << c.dice.IntN(8)
			c.damaged++
		}
	}
	to.put(b, at)
}

// put hands a packet to the machine at this end, at the given time.
func (e *end) put(b []byte, at time.Time) {
	if e.spare && stumbles(b) {
		e.spared++
		return
	}
	if len(e.late) == 0 && time.Until(at) <= 0 {
		e.send(b)
		return
	}
	e.number++
	heap.Push(&e.late, waiting{at, e.number, b})
	select {
	case e.wake <- struct{}{}:
	default:
	}
}
func (e *end) send(b []byte) {
	e.write.Lock()
	defer e.write.Unlock()
	copy(e.recent[:], e.recent[1:])
	e.recent[len(e.recent)-1] = b
	out := binary.BigEndian.AppendUint32(make([]byte, 0, 4+len(b)), uint32(len(b)))
	e.c.Write(append(out, b...))
}
func (e *end) deliver(mu *sync.Mutex) {
	for {
		mu.Lock()
		var next []byte
		wait := time.Hour
		if len(e.late) > 0 {
			if wait = time.Until(e.late[0].at); wait <= 0 {
				next = heap.Pop(&e.late).(waiting).b
			}
		}
		mu.Unlock()
		if next != nil {
			e.send(next)
			continue
		}
		t := time.NewTimer(wait)
		select {
		case <-t.C:
		case <-e.wake:
			t.Stop()
		}
	}
}

// ---- what is inside a packet ----

type pieces struct {
	v4     bool
	ip, up int // where they begin
	end    int
	proto  byte
}

func look(b []byte) (p pieces, ok bool) {
	if len(b) < 34 {
		return
	}
	p.ip = 14
	switch binary.BigEndian.Uint16(b[12:]) {
	case 0x0800:
		p.v4 = true
		p.up = 14 + int(b[14]&15)*4
		p.end = 14 + int(binary.BigEndian.Uint16(b[16:]))
		p.proto = b[23]
	case 0x86dd:
		if len(b) < 54 {
			return
		}
		p.up = 54
		p.end = 54 + int(binary.BigEndian.Uint16(b[18:]))
		p.proto = b[20]
	default:
		return
	}
	return p, p.end <= len(b) && p.up+8 <= p.end
}

// stumbles tells whether QEMU 8.2 falls over a packet: its cards that check packets look
// for the sum of SCTP (132) also where the packet ends before it, and then it gives up
// ("iov_to_buf_full: Assertion `offset == 0' failed") or crashes. No system in a machine
// ever sees such a packet, ours neither.
func stumbles(b []byte) bool {
	if len(b) < 34 {
		return false
	}
	size := max(len(b), 60) // the card makes it so long
	b = append(slices.Clone(b), make([]byte, 64)...)
	at, next := 0, byte(0)
	switch {
	case b[12] == 8 && b[13] == 0:
		at, next = 14+int(b[14]&15)*4, b[23]
	case b[12] == 0x86 && b[13] == 0xdd:
		at, next = 54, b[20]
		for slices.Contains([]byte{0, 43, 44, 50, 51, 60, 135}, next) {
			if at+2 > size {
				return false
			}
			next, at = b[at], at+8+int(b[at+1])*8
		}
	}
	return next == 132 && at+12 > size
}

// order finds words for the cable itself.
func order(b []byte) (string, bool) {
	p, ok := look(b)
	if !ok || p.proto != 17 || binary.BigEndian.Uint16(b[p.up+2:]) != 9999 {
		return "", false
	}
	return string(b[p.up+8 : p.end]), true
}
func sum(s uint32, b []byte) uint32 {
	for i := 0; i+1 < len(b); i += 2 {
		s += uint32(b[i])<<8 | uint32(b[i+1])
	}
	if len(b)%2 == 1 {
		s += uint32(b[len(b)-1]) << 8
	}
	for s > 0xffff {
		s = s&0xffff + s>>16
	}
	return s
}

// seal puts the right checksums in.
func seal(b []byte) {
	p, ok := look(b)
	if !ok {
		return
	}
	n := p.end - p.up
	s := uint32(p.proto) + uint32(n)
	if p.v4 {
		binary.BigEndian.PutUint16(b[24:], 0)
		if p.up <= len(b) {
			binary.BigEndian.PutUint16(b[24:], ^uint16(sum(0, b[14:p.up])))
		}
		s = sum(s, b[26:34])
	} else {
		s = sum(s, b[22:54])
	}
	at := map[byte]int{6: 16, 17: 6, 1: 2, 58: 2}[p.proto]
	if at == 0 || n < at+2 {
		return
	}
	if p.proto == 1 {
		s = 0
	}
	binary.BigEndian.PutUint16(b[p.up+at:], 0)
	binary.BigEndian.PutUint16(b[p.up+at:], ^uint16(sum(s, b[p.up:p.end])))
}

// mutant returns a changed copy that looks genuine.
func (c *cable) mutant(b []byte) []byte {
	b = append([]byte(nil), b...)
	d := c.dice
	odd := []uint32{0, 1, 0x7f, 0x80, 0xff, 0x7fff, 0x8000, 0xffff, 0x7fffffff, 0x80000000, 0xffffffff}
	p, ok := look(b)
	for range 1 + d.IntN(4) {
		if !ok || d.IntN(10) == 0 {
			b[12+d.IntN(len(b)-12)] = byte(d.Uint32())
			continue
		}
		head := min(p.end-p.up, 60)
		switch d.IntN(8) {
		case 0: // somewhere in the IP header
			b[14+d.IntN(p.up-14)] = byte(d.Uint32())
		case 1, 2: // somewhere in the header above it
			b[p.up+d.IntN(head)] = byte(d.Uint32())
		case 3: // an odd number there
			v := odd[d.IntN(len(odd))]
			if o := d.IntN(head-3) &^ 1; o+4 <= p.end-p.up {
				binary.BigEndian.PutUint32(b[p.up+o:], v)
			}
		case 4: // near the numbers of the connection
			if p.proto == 6 && p.end-p.up >= 20 {
				o := p.up + 4 + 4*d.IntN(2)
				binary.BigEndian.PutUint32(b[o:], binary.BigEndian.Uint32(b[o:])+uint32(d.IntN(200000)-100000))
			}
		case 5: // other flags
			if p.proto == 6 && p.end-p.up >= 20 {
				b[p.up+13] = byte(d.Uint32())
			}
		case 6: // other options
			if p.proto == 6 && p.end-p.up > 20 {
				for i := p.up + 20; i < min(p.end, p.up+60); i++ {
					if d.IntN(4) == 0 {
						b[i] = []byte{0, 1, 2, 3, 4, 5, 8, 10, 34, 255, byte(d.Uint32())}[d.IntN(11)]
					}
				}
			}
		case 7: // shorter
			b = b[:min(len(b), max(34, d.IntN(len(b)+1)))]
			if d.IntN(2) == 0 { // and it says so
				if p.v4 {
					binary.BigEndian.PutUint16(b[16:], uint16(len(b)-14))
				} else if len(b) >= 54 {
					binary.BigEndian.PutUint16(b[18:], uint16(len(b)-54))
				}
			}
		}
		if p, ok = look(b); ok && p.up < 34 {
			ok = false
		}
	}
	if ok && d.IntN(10) > 0 {
		seal(b)
	}
	return b
}

// tooBig is what a router answers that has no room for a packet.
func tooBig(b []byte, mtu int) []byte {
	p, ok := look(b)
	if !ok {
		return nil
	}
	a := append([]byte(nil), b[6:12]...)
	a = append(a, b[:6]...)
	a = append(a, b[12:14]...)
	quote := b[14:min(p.end, 14+500)]
	if p.v4 {
		h := make([]byte, 28)
		h[0], h[8], h[9] = 0x45, 64, 1
		binary.BigEndian.PutUint16(h[2:], uint16(28+len(quote)))
		copy(h[12:], b[30:34])
		copy(h[16:], b[26:30])
		h[20], h[21] = 3, 4
		binary.BigEndian.PutUint16(h[26:], uint16(mtu))
		a = append(a, h...)
	} else {
		h := make([]byte, 48)
		h[0], h[6], h[7] = 0x60, 58, 64
		binary.BigEndian.PutUint16(h[4:], uint16(8+len(quote)))
		copy(h[8:], b[38:54])
		copy(h[24:], b[22:38])
		h[40] = 2
		binary.BigEndian.PutUint32(h[44:], uint32(mtu))
		a = append(a, h...)
	}
	a = append(a, quote...)
	seal(a)
	return a
}
