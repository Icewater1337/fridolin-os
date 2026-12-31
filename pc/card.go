package pc

import (
	"encoding/binary"
	"fmt"
	"sync"
	"time"
)

// The network card: Intel's 82574L, from its public data sheet, as far as drivers use
// it. What the machine sends goes out in one piece even if the card was to cut it up:
// at the other end is a program (package net of ours), not a wire.

const (
	cardControl = 0x0000
	cardStatus  = 0x0008
	cardCauses  = 0x00c0
	cardPause   = 0x00c4
	cardCause   = 0x00c8
	cardMask    = 0x00d0
	cardUnmask  = 0x00d8
	cardAuto    = 0x00e0
	cardReceive = 0x0100
	cardSend    = 0x0400
	cardIn      = 0x2800 // where the ring is; also its size, head and tail
	cardOut     = 0x3800
	cardRegs    = 0x8000

	causeSent    = 1 << 0
	causeLink    = 1 << 2
	causeFew     = 1 << 4 // little room for more frames
	causeLost    = 1 << 6
	causeCame    = 1 << 7
	causePhy     = 1 << 9
	causeCameQ   = 1 << 20
	causeSentQ   = 1 << 22
	causeOther   = 1 << 24
	causeAny     = 1 << 31
	cardMostSend = 1 << 17
)

type Card struct {
	f *function
	m *Machine

	mu     sync.Mutex
	reg    [cardRegs / 4]uint32
	phy    [32]uint16
	pick   uint32 // the way over ports
	round  int
	lost   int
	quiet  time.Time // no interrupt before
	later  bool
	room   *sync.Cond
	wake   chan struct{}
	offers struct {
		mss    uint32
		packet []byte
		check  bool
		too    bool
	}
}

func (m *Machine) addCard() {
	c := &Card{m: m, wake: make(chan struct{}, 1)}
	c.room = sync.NewCond(&c.mu)
	m.Card = c
	c.f = m.addFunction(4<<3, 0x8086, 0x10d3, 0x020000, 0x8086, 0)
	c.f.withBar(0, bar{size: 0x20000, get: c.get, set: c.set})
	c.f.withBar(2, bar{size: 32, io: true,
		get: func(at uint64, size int) uint64 {
			c.mu.Lock()
			pick := uint64(c.pick)
			c.mu.Unlock()
			if at == 4 && size == 4 {
				return c.get(pick, 4)
			}
			return pick
		},
		set: func(at uint64, size int, v uint64) {
			c.mu.Lock()
			pick := uint64(c.pick)
			if at == 0 {
				c.pick = uint32(v)
			}
			c.mu.Unlock()
			if at == 4 && size == 4 {
				c.set(pick, 4, v)
			}
		}})
	c.f.add(0x01, []byte{0x22, 0xc8, 0, 0, 0, 0}, []byte{0, 0, 3, 1})
	c.f.withMSI()
	c.f.add(0x10, append([]byte{0x92, 0, 0xc0, 0x8c, 0, 0, 0x10, 0x28, 0, 0, 0x11, 0xf4, 1, 0, 0x40, 0, 0x11, 0x10}, make([]byte, 40)...),
		[]byte{0, 0, 0, 0, 0, 0, 0xff, 0x7f, 0, 0, 0, 0, 0, 0, 0xc3})
	c.f.onReset = func() { c.mu.Lock(); c.begin(); c.mu.Unlock() }
	go c.send()
}

// begin is the state after switching on, and after the machine asked for that.
func (c *Card) begin() {
	c.round++
	a := c.m.Address
	c.reg = [cardRegs / 4]uint32{}
	r := func(at int, v uint32) { c.reg[at/4] = v }
	r(cardControl, 1|1<<3|1<<6|2<<8)
	r(cardStatus, 1|1<<1|2<<6|1<<10|1<<19)
	r(0x10, 1<<8|1<<9)
	r(0x18, 0)
	r(0x1000, 0x0014_0014)
	r(0x2828, 1<<24|1<<16)
	r(0x3828, 1<<22)
	r(0x5400, binary.LittleEndian.Uint32(a[:]))
	r(0x5404, uint32(a[4])|uint32(a[5])<<8|1<<31)
	r(0x5b00, 0)
	c.phy = [32]uint16{0: 0x1140, 1: 0x796d, 2: 0x0141, 3: 0x0cb1, 4: 0x0de1, 5: 0xc1e1, 6: 0x000f, 9: 0x0e00, 10: 0x7c00, 15: 0x3000,
		16: 0x0068, 17: 0xac08, 20: 0x0d60, 26: 0x8000}
	c.offers.packet, c.offers.too = nil, false
	c.quiet = time.Time{}
	c.room.Broadcast()
}
func (c *Card) memory(word int) uint16 {
	a := c.m.Address
	w := [64]uint16{3: 0x0420, 5: 0xffff, 10: 0x026b, 11: 0, 12: 0x8086, 13: 0x10d3, 14: 0x8086, 15: 0x3040, 0x1b: 0x0000}
	for i := range 3 {
		w[i] = uint16(a[2*i]) | uint16(a[2*i+1])<<8
	}
	sum := uint16(0)
	for _, v := range w[:63] {
		sum += v
	}
	w[63] = 0xbaba - sum
	return w[word&63]
}

func (c *Card) get(at uint64, size int) uint64 {
	if at&^3 >= cardRegs {
		return 0
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	reg := &c.reg[at/4]
	v := *reg
	switch at &^ 3 {
	case cardCauses:
		if v&c.reg[cardMask/4] != 0 {
			v |= causeAny
			c.taken()
			*reg = 0
		} else if c.reg[cardMask/4] == 0 {
			*reg = 0
		} // Else there was no interrupt, and whoever only looks changes nothing.
	case cardCause, cardUnmask:
		return 0
	case 0x5b50: // who asks first has it
		*reg |= 1
	}
	if at&^3 >= 0x4000 && at&^3 < 0x4128 {
		*reg = 0 // counters start again when they are read
	}
	return part(uint64(v), at&3, size)
}
func (c *Card) set(at uint64, size int, x uint64) {
	if at&3 != 0 || at >= cardRegs || size < 4 {
		return
	}
	v := uint32(x)
	c.mu.Lock()
	defer c.mu.Unlock()
	reg := &c.reg[at/4]
	switch at {
	case cardControl:
		if v&(1<<26) != 0 {
			c.begin()
			return
		}
		// The cable comes and goes only with a real change. Drivers write here each time
		// they look at it: told again then, they begin anew and never get to an end.
		up := *reg&(1<<6) == 0 && v&(1<<6) != 0
		if *reg = v &^ (1 << 31); up || v&(1<<31) != 0 {
			c.cause(causeLink)
		}
	case cardStatus, 0x5b54:
	case 0x10:
		*reg = v&^(1<<7) | v&(1<<6)<<1 | 1<<8 | 1<<9
	case 0x14:
		*reg = 0
		if v&1 != 0 {
			*reg = v&0xfffc | 2 | uint32(c.memory(int(v>>2&0x3fff)))<<16
		}
	case 0x20: // the chip that talks to the wire
		n := v >> 16 & 31
		switch v >> 26 & 3 {
		case 2:
			v = v&^0xffff | uint32(c.phy[n])
		case 1:
			switch n {
			case 0:
				c.phy[0] = uint16(v) &^ (1<<15 | 1<<9)
				if v&(1<<15|1<<9) != 0 {
					c.cause(causeLink)
				}
			case 1, 2, 3, 5, 10, 17:
			default:
				c.phy[n] = uint16(v)
			}
		}
		*reg = v | 1<<28
		if v&(1<<29) != 0 {
			c.cause(causePhy)
		}
	case cardCauses:
		if *reg&c.reg[cardMask/4] != 0 {
			c.taken()
		}
		*reg &^= v
	case cardCause:
		c.cause(v)
	case cardMask:
		*reg |= v
		c.cause(0)
	case cardUnmask:
		c.reg[cardMask/4] &^= v
	case cardIn, cardOut, cardIn + 0x100, cardOut + 0x100:
		*reg = v &^ 15
	case cardIn + 8, cardOut + 8, cardIn + 0x108, cardOut + 0x108:
		*reg = v & 0xfff80
	case cardIn + 0x18, cardReceive:
		*reg = v
		c.room.Broadcast()
	case cardOut + 0x18, cardOut + 0x118, cardSend:
		*reg = v
		select {
		case c.wake <- struct{}{}:
		default:
		}
	default:
		*reg = v
	}
}

// taken: somebody answers an interrupt. The card may have been told to mask itself then.
func (c *Card) taken() {
	if c.reg[0x18/4]>>27&1 != 0 {
		c.reg[cardMask/4] &^= c.reg[cardAuto/4]
	}
}

// cause: something has happened. It interrupts, but not more often than it was told.
func (c *Card) cause(v uint32) {
	if v&(causeLink|causeLost|causePhy) != 0 {
		v |= causeOther
	}
	c.reg[cardCauses/4] |= v
	if c.reg[cardCauses/4]&c.reg[cardMask/4] == 0 || c.later {
		return
	}
	now := time.Now()
	if d := c.quiet.Sub(now); d > 20*time.Microsecond {
		c.later = true
		time.AfterFunc(d, func() {
			c.mu.Lock()
			c.later = false
			c.cause(0)
			c.mu.Unlock()
		})
		return
	}
	c.quiet = now.Add(time.Duration(c.reg[cardPause/4]&0xffff) * 256)
	c.f.interrupt(0)
}

// count is for the card's own numbers of packets and bytes, which systems show: the
// good ones, and all.
func (c *Card) count(good, all, goodBytes, allBytes, n int) {
	c.reg[good/4]++
	c.reg[all/4]++
	for _, at := range []int{goodBytes / 4, allBytes / 4} {
		x := uint64(c.reg[at]) | uint64(c.reg[at+1])<<32
		x += uint64(n)
		c.reg[at], c.reg[at+1] = uint32(x), uint32(x>>32)
	}
}

// State is for a look at a machine that seems to have no network.
func (c *Card) State() string {
	c.mu.Lock()
	defer c.mu.Unlock()
	r := func(at int) uint32 { return c.reg[at/4] }
	ring := func(at int) string { return fmt.Sprintf("%d of %d until %d", r(at+0x10), r(at+8)/16, r(at+0x18)) }
	return fmt.Sprintf("network card: control %#x %#x, masks %#x itself, happened %#x of %#x, later %v; receives %#x at %s, sends %#x at %s; round %d, %d frames too many",
		r(cardControl), r(0x18), r(cardAuto), r(cardCauses), r(cardMask), c.later, r(cardReceive), ring(cardIn), r(cardSend), ring(cardOut), c.round, c.lost)
}

func (c *Card) ring(at int) (from uint64, size uint32) {
	return uint64(c.reg[at/4]) | uint64(c.reg[at/4+1])<<32, c.reg[at/4+2] / 16
}

// send works off what the machine wants to send.
func (c *Card) send() {
	for range c.wake {
		for _, q := range []int{cardOut, cardOut + 0x100} {
			for c.sendOne(q) {
			}
		}
	}
}
func (c *Card) sendOne(q int) bool {
	c.mu.Lock()
	from, size := c.ring(q)
	head, tail := &c.reg[q/4+4], c.reg[q/4+6]
	if c.reg[cardSend/4]&2 == 0 || size == 0 || *head >= size || *head == tail || tail >= size {
		c.mu.Unlock()
		return false
	}
	b := c.m.At(from+16*uint64(*head), 16)
	if b == nil {
		c.mu.Unlock()
		return false
	}
	o := &c.offers
	at, word, more := binary.LittleEndian.Uint64(b), binary.LittleEndian.Uint32(b[8:]), binary.LittleEndian.Uint32(b[12:])
	extended := word>>29&1 != 0
	var out []byte
	check := false
	if extended && word>>20&15 == 0 {
		o.mss = more >> 16 // the sizes for what follows: we need none of them
	} else {
		n := uint64(word & 0xfffff)
		if !extended {
			n = uint64(word & 0xffff)
		}
		if p := c.m.At(at, max(n, 1)); p != nil && len(o.packet)+int(n) <= cardMostSend {
			if o.packet == nil {
				o.packet = make([]byte, 0, max(int(n), 1600))
			}
			o.packet = append(o.packet, p[:n]...)
		} else {
			o.too = true
		}
		if extended && more>>8&2 != 0 {
			o.check = true // it left the sums to us
		}
		if word>>24&1 != 0 {
			if !o.too && len(o.packet) >= 14 {
				out, check = o.packet, !o.check
			}
			o.packet, o.too, o.check = nil, false, false
		}
	}
	causes := uint32(0)
	if word>>27&1 != 0 {
		put(b[12:], 4, uint64(more|1))
		causes = causeSent | causeSentQ
	}
	if *head++; *head == size {
		*head = 0
	}
	round := c.round
	if out != nil {
		c.count(0x4080, 0x40d4, 0x4090, 0x40c8, len(out))
	}
	c.mu.Unlock()
	if out != nil && c.m.Network != nil {
		c.m.Network(out, check)
	}
	if causes != 0 {
		c.mu.Lock()
		if round == c.round {
			c.cause(causes)
		}
		c.mu.Unlock()
	}
	return true
}

// Receive hands a frame to the machine. It waits a little for room; then the frame is
// lost, as on any network.
func (c *Card) Receive(p []byte) (good bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	defer func() {
		if !good {
			c.lost++
		}
	}()
	if len(p) < 60 {
		p = append(append(make([]byte, 0, 60), p...), make([]byte, 60-len(p))...)
	}
	long := len(p)
	var until time.Time
	for first := true; ; first = false {
		on := c.reg[cardReceive/4]&2 != 0
		if !on {
			return false
		}
		if c.fits(len(p)) {
			break
		}
		now := time.Now()
		if first {
			c.reg[0x40a0/4]++
			c.cause(causeFew) // a driver may wait for this word before it makes room
			until = now.Add(200 * time.Millisecond)
			t := time.AfterFunc(210*time.Millisecond, c.room.Broadcast)
			defer t.Stop()
		} else if now.After(until) {
			c.reg[0x4010/4]++
			c.cause(causeLost)
			return false
		}
		c.room.Wait()
	}
	from, size := c.ring(cardIn)
	head := &c.reg[cardIn/4+4]
	each, room := c.each(), c.free()
	newer := c.reg[0x5008/4]>>15&1 != 0
	state := uint32(1)
	if len(p) > 34 && p[12] == 8 && p[13] == 0 {
		state |= 1 << 6
		if p[23] == 6 || p[23] == 17 {
			state |= 1 << 5
		}
	}
	for first := true; first || len(p) > 0; first = false {
		b := c.m.At(from+16*uint64(*head), 16)
		if b == nil {
			return false
		}
		n := min(len(p), each)
		to := c.m.At(binary.LittleEndian.Uint64(b), uint64(n))
		if to == nil {
			return false
		}
		copy(to, p[:n])
		p = p[n:]
		s := state
		if len(p) == 0 {
			s |= 2
		}
		if newer {
			put(b, 8, 0)
			put(b[12:], 4, uint64(n))
			put(b[8:], 4, uint64(s))
		} else {
			put(b[8:], 4, uint64(n))
			put(b[12:], 4, uint64(s))
		}
		if *head++; *head == size {
			*head = 0
		}
	}
	c.count(0x4074, 0x40d0, 0x4088, 0x40c0, long)
	came := uint32(causeCame | causeCameQ)
	if few := size >> (1 + c.reg[cardReceive/4]>>8&3); room > few && c.free() <= few {
		came |= causeFew
	}
	c.cause(came)
	return true
}

// each is how much fits into one piece of memory of the machine.
func (c *Card) each() int {
	r := c.reg[cardReceive/4]
	n := 2048 >> (r >> 16 & 3)
	if r>>25&1 != 0 && n < 2048 {
		n *= 16
	}
	if big := int(r >> 27 & 15); big > 0 {
		n = big * 1024
	}
	return n
}

// free is how many pieces of memory the machine has laid out for what comes.
func (c *Card) free() uint32 {
	_, size := c.ring(cardIn)
	head, tail := c.reg[cardIn/4+4], c.reg[cardIn/4+6]
	if size == 0 || head >= size || tail >= size {
		return 0
	}
	return (tail + size - head) % size
}
func (c *Card) fits(n int) bool { return int(c.free())*c.each() >= n }
