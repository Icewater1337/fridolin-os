package pc

import (
	"encoding/binary"
	"sync"
	"sync/atomic"
	"time"
	"unicode/utf16"
)

// frames counts eighths of milliseconds, as USB does.
func (m *Machine) frames() uint64 { return uint64(time.Since(m.board.begin).Microseconds() / 125) }

// A device that sits in a USB socket says in "descriptors" what it is.
type about struct {
	product string
	number  uint16
	config  []byte
	report  []byte // of a keyboard or a pointer: what its messages mean
}

func (a *about) answer(q [8]byte) ([]byte, bool) {
	cut := func(b []byte) ([]byte, bool) {
		return b[:min(len(b), int(binary.LittleEndian.Uint16(q[6:])))], true
	}
	switch {
	case q[0] == 0x80 && q[1] == 0: // state
		return cut([]byte{1, 0})
	case q[0]&0x1f == 1 && q[0]&0x80 != 0 && q[1] == 0, q[0] == 0x82 && q[1] == 0:
		return cut([]byte{0, 0})
	case q[0] == 0x80 && q[1] == 8:
		return cut([]byte{1})
	case q[0] == 0x81 && q[1] == 10:
		return cut([]byte{0})
	case q[0] == 0x81 && q[1] == 6 && q[3] == 0x22 && a.report != nil:
		return cut(a.report)
	case q[0] == 0x81 && q[1] == 6 && q[3] == 0x21 && a.report != nil:
		return cut(a.config[18:27])
	case q[0] == 0x80 && q[1] == 6:
		switch q[3] {
		case 1:
			b := []byte{18, 1, 0, 2, 0, 0, 0, 64, 0x36, 0x1b, 0, 0, 0, 1, 1, 2, 3, 1}
			binary.LittleEndian.PutUint16(b[10:], a.number)
			return cut(b)
		case 2:
			return cut(a.config)
		case 6:
			return cut([]byte{10, 6, 0, 2, 0, 0, 0, 64, 1, 0})
		case 3:
			var s string
			switch q[2] {
			case 0:
				return cut([]byte{4, 3, 9, 4})
			case 1:
				s = "fridolin-os"
			case 2:
				s = a.product
			case 3:
				s = "000000000001"
			default:
				return nil, false
			}
			b := []byte{0, 3}
			for _, c := range utf16.Encode([]rune(s)) {
				b = binary.LittleEndian.AppendUint16(b, c)
			}
			b[0] = byte(len(b))
			return cut(b)
		}
		return nil, false
	case q[0]&0x60 == 0 && q[0]&0x80 == 0 && (q[1] == 1 || q[1] == 3 || q[1] == 5 || q[1] == 9 || q[1] == 11):
		return nil, true // switched as asked
	}
	return nil, false
}

// ---- things for hands ----

// hand holds messages until somebody fetches them.
type hand struct {
	mu    sync.Mutex
	about about
	queue [][]byte
	last  []byte
	wakes atomic.Bool // the machine wants to be told when it sleeps and is touched
}

func (h *hand) control(q [8]byte, out []byte) ([]byte, bool) {
	if q[0] == 0xa1 && q[1] == 1 {
		h.mu.Lock()
		defer h.mu.Unlock()
		return h.last, true
	}
	if q[0] == 0xa1 && (q[1] == 2 || q[1] == 3) {
		return []byte{1}, true
	}
	if q[0] == 0x21 && (q[1] == 9 || q[1] == 10 || q[1] == 11) {
		return nil, true // the lights on it, how often it repeats, its language
	}
	if q[0] == 0 && (q[1] == 1 || q[1] == 3) && q[2] == 1 {
		h.wakes.Store(q[1] == 3)
	}
	if q[0] == 0x80 && q[1] == 0 && h.wakes.Load() {
		return []byte{3, 0}, true
	}
	return h.about.answer(q)
}
func (h *hand) in(end int, p [][]byte) (int, bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if len(h.queue) == 0 || len(p) == 0 {
		return -1, true
	}
	b := h.queue[0]
	h.queue = h.queue[1:]
	return copy(p[0], b), true
}
func (h *hand) out(int, [][]byte) bool { return false }

func handConfig(kind, protocol byte, report []byte, size byte) []byte {
	return []byte{9, 2, 34, 0, 1, 1, 0, 0xa0, 50, // it can wake up by itself
		9, 4, 0, 0, 1, 3, kind, protocol, 0,
		9, 0x21, 0x11, 1, 0, 1, 0x22, byte(len(report)), byte(len(report) >> 8),
		7, 5, 0x81, 3, size, 0, 7}
}

// Keyboard has 6 keys down at once at most, and those that go along with others.
type Keyboard struct {
	hand
	news func()
	down [8]byte
}

var keyboardReport = []byte{0x05, 1, 0x09, 6, 0xa1, 1,
	0x05, 7, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0, 0x25, 1, 0x75, 1, 0x95, 8, 0x81, 2,
	0x95, 1, 0x75, 8, 0x81, 1,
	0x95, 5, 0x75, 1, 0x05, 8, 0x19, 1, 0x29, 5, 0x91, 2, 0x95, 1, 0x75, 3, 0x91, 1,
	0x95, 6, 0x75, 8, 0x15, 0, 0x26, 0xff, 0, 0x05, 7, 0x19, 0, 0x2a, 0xff, 0, 0x81, 0,
	0xc0}

func (k *Keyboard) unplug() {
	k.mu.Lock()
	k.about = about{"Keyboard", 1, handConfig(1, 1, keyboardReport, 8), keyboardReport}
	k.queue, k.down, k.last = nil, [8]byte{}, make([]byte, 8)
	k.wakes.Store(false)
	k.mu.Unlock()
}

// Key presses or releases one, by its number in the USB list of keys.
func (k *Keyboard) Key(code byte, down bool) {
	k.mu.Lock()
	was := k.down
	if code >= 0xe0 && code < 0xe8 {
		bit := byte(1) << (code & 7)
		if k.down[0] &^= bit; down {
			k.down[0] |= bit
		}
	} else if code > 3 {
		at := 0
		for i := 2; i < 8; i++ {
			if k.down[i] == code {
				at = i
			}
		}
		switch {
		case !down && at > 0:
			copy(k.down[at:], k.down[at+1:])
			k.down[7] = 0
		case down && at == 0:
			for i := 2; i < 8; i++ {
				if k.down[i] == 0 {
					k.down[i] = code
					break
				}
			}
		}
	}
	if k.down != was && len(k.queue) < 256 {
		k.last = append([]byte(nil), k.down[:]...)
		k.queue = append(k.queue, k.last)
	}
	k.mu.Unlock()
	k.news()
}

// Release lets go of all of them: whoever pressed them is gone.
func (k *Keyboard) Release() {
	k.mu.Lock()
	keys := k.down
	k.mu.Unlock()
	for _, c := range keys[2:] {
		if c != 0 {
			k.Key(c, false)
		}
	}
	for i := range 8 {
		if keys[0]>>i&1 != 0 {
			k.Key(0xe0+byte(i), false)
		}
	}
}

// Pointer says where it is, not how far it has moved: so it is always where the one
// in the browser is.
type Pointer struct {
	hand
	news    func()
	buttons byte
}

var pointerReport = []byte{0x05, 1, 0x09, 2, 0xa1, 1, 0x09, 1, 0xa1, 0,
	0x05, 9, 0x19, 1, 0x29, 5, 0x15, 0, 0x25, 1, 0x95, 5, 0x75, 1, 0x81, 2, 0x95, 1, 0x75, 3, 0x81, 1,
	0x05, 1, 0x09, 0x30, 0x09, 0x31, 0x15, 0, 0x26, 0xff, 0x7f, 0x35, 0, 0x46, 0xff, 0x7f, 0x75, 16, 0x95, 2, 0x81, 2,
	0x05, 1, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x35, 0, 0x45, 0, 0x75, 8, 0x95, 1, 0x81, 6,
	0xc0, 0xc0}

func (p *Pointer) unplug() {
	p.mu.Lock()
	p.about = about{"Pointer", 2, handConfig(0, 0, pointerReport, 8), pointerReport}
	p.queue, p.last, p.buttons = nil, make([]byte, 6), 0
	p.wakes.Store(false)
	p.mu.Unlock()
}

// Move: x and y from 0 to 32767, the buttons as bits, and how far the wheel turned.
func (p *Pointer) Move(x, y int, buttons byte, wheel int) {
	x, y, wheel = min(max(x, 0), 0x7fff), min(max(y, 0), 0x7fff), min(max(wheel, -127), 127)
	b := []byte{buttons & 31, byte(x), byte(x >> 8), byte(y), byte(y >> 8), byte(int8(wheel))}
	p.mu.Lock()
	// A way that nobody has fetched yet is made shorter, a click is never lost.
	if n := len(p.queue); n > 0 && buttons == p.buttons && wheel == 0 && p.queue[n-1][5] == 0 && (n < 2 || p.queue[n-2][0] == p.queue[n-1][0]) {
		p.queue[n-1] = b
	} else if n < 256 {
		p.queue = append(p.queue, b)
	}
	p.last, p.buttons = b, buttons
	p.mu.Unlock()
	p.news()
}

// ---- a battery ----

// Battery is a battery for a whole computer, a "UPS", that says how much is left and that there
// is no other power. Windows believes that also where it does not listen to the power button:
// while it is locked. Then it switches itself off in order. Written after the USB list of things
// that batteries say ("Usage Tables for HID Power Devices", 1.0).
type Battery struct {
	hand
	news func()
	left byte // percent
}

const batteryLow = 5

var batteryReport = []byte{0x05, 0x84, 0x09, 0x04, 0xa1, 1, 0x09, 0x24, 0xa1, 0,
	// What never changes: names, that we count in percent, how much fits in, when it is low.
	0x85, 1, 0x75, 8, 0x95, 1, 0x15, 0, 0x26, 0xff, 0,
	0x09, 0xfe, 0xb1, 2, 0x09, 0xff, 0xb1, 2,
	0x05, 0x85, 0x09, 0x89, 0xb1, 2, 0x09, 0x2c, 0xb1, 2, 0x09, 0x8b, 0xb1, 2, 0x25, 100,
	0x09, 0x83, 0xb1, 2, 0x09, 0x67, 0xb1, 2, 0x09, 0x8c, 0xb1, 2, 0x09, 0x29, 0xb1, 2, 0x09, 0x8d, 0xb1, 2, 0x09, 0x8e, 0xb1, 2,
	// How it is now, told by itself and when asked: 8 words with yes or no, percent, seconds.
	0x85, 2, 0x05, 0x84, 0x09, 0x02, 0xa1, 2, 0x25, 1, 0x75, 1, 0x95, 8,
	0x05, 0x85, 0x09, 0x44, 0x09, 0x45, 0x09, 0x46, 0x09, 0x47, 0x09, 0x42, 0x09, 0xd0, 0x09, 0xd1, 0x05, 0x84, 0x09, 0x69, 0x81, 0x82,
	0x05, 0x85, 0x09, 0x44, 0x09, 0x45, 0x09, 0x46, 0x09, 0x47, 0x09, 0x42, 0x09, 0xd0, 0x09, 0xd1, 0x05, 0x84, 0x09, 0x69, 0xb1, 0x82,
	0xc0, 0x05, 0x85, 0x25, 100, 0x75, 8, 0x95, 1, 0x09, 0x66, 0x81, 0x82, 0x09, 0x66, 0xb1, 0x82,
	0x27, 0xff, 0xff, 0, 0, 0x75, 16, 0x66, 1, 0x10, 0x09, 0x68, 0x81, 0x82, 0x09, 0x68, 0xb1, 0x82,
	0xc0, 0xc0}

func (b *Battery) unplug() {
	b.mu.Lock()
	b.about = about{"Battery", 4, handConfig(0, 0, batteryReport, 8), batteryReport}
	b.queue = [][]byte{b.state()}
	b.wakes.Store(false)
	b.mu.Unlock()
}
func (b *Battery) state() []byte {
	now := byte(1<<1 | 1<<6) // it gives power, and it is there
	if b.left <= batteryLow {
		now |= 1<<4 | 1<<7
	}
	s := binary.LittleEndian.AppendUint16([]byte{2, now, b.left}, uint16(b.left)*6)
	b.last = s
	return s
}
func (b *Battery) set(left byte) {
	b.mu.Lock()
	b.left = left
	if len(b.queue) < 16 {
		b.queue = append(b.queue, b.state())
	}
	b.mu.Unlock()
	b.news()
}
func (b *Battery) control(q [8]byte, out []byte) ([]byte, bool) {
	const product, number, chemistry = 2, 3, 4
	n := int(binary.LittleEndian.Uint16(q[6:]))
	switch {
	case q[0] == 0xa1 && q[1] == 1 && q[2] == 1:
		r := []byte{1, product, number, chemistry, 2, 1, 100, 100, 2 * batteryLow, batteryLow, 1, 1}
		return r[:min(len(r), n)], true
	case q[0] == 0xa1 && q[1] == 1 && q[2] == 2:
		b.mu.Lock()
		defer b.mu.Unlock()
		return b.last[:min(len(b.last), n)], true
	case q[0] == 0x80 && q[1] == 6 && q[3] == 3 && q[2] == chemistry:
		r := []byte{10, 3, 'P', 0, 'b', 0, 'A', 0, 'c', 0}
		return r[:min(len(r), n)], true
	}
	return b.hand.control(q, out)
}

// Battery plugs in one that has so many percent left, or changes the one that is there.
func (m *Machine) Battery(left byte) {
	left = min(left, 100)
	x := m.usb
	x.turn.Lock()
	b, there := x.in[usbSpare].(*Battery)
	x.turn.Unlock()
	if there {
		b.set(left)
		return
	}
	b = &Battery{left: left}
	b.news = func() { x.touched(usbSpare, &b.hand) }
	x.plug(b)
}

// ---- a drive ----

// Drive is a USB drive: a CD, which can only be read, or an ordinary one. It speaks
// "bulk only": an order of 31 bytes, the data, an answer of 13.
type Drive struct {
	m     *Machine
	s     Storage
	about about
	cd    bool
	block int64

	state int // 0 waits for an order, 1 data comes, 2 data goes, 3 an answer is due
	tag   uint32
	left  int64 // bytes that the machine still expects
	at    int64 // on the drive, or -1: from `reply`
	more  int64 // bytes that we still have for it
	reply []byte
	bad   byte
	sense [3]byte
	stall bool
}

func newDrive(m *Machine, s Storage) *Drive {
	d := &Drive{m: m, s: s, block: 512}
	var b [6]byte
	if s.Size() > 0x8800 && s.Read([][]byte{b[:]}, 0x8000) == nil && (string(b[1:]) == "CD001" || string(b[1:]) == "BEA01") {
		d.cd, d.block = true, 2048
	}
	return d
}
func (d *Drive) unplug() {
	name := "Drive"
	if d.cd {
		name = "CD drive"
	}
	d.about = about{name, 3, []byte{9, 2, 32, 0, 1, 1, 0, 0xc0, 0,
		9, 4, 0, 0, 2, 8, 6, 0x50, 0,
		7, 5, 0x81, 2, 0, 2, 0,
		7, 5, 0x02, 2, 0, 2, 0}, nil}
	d.state, d.sense, d.stall = 0, [3]byte{}, false
}
func (d *Drive) control(q [8]byte, out []byte) ([]byte, bool) {
	switch {
	case q[0] == 0x21 && q[1] == 0xff:
		d.state, d.stall = 0, false
		return nil, true
	case q[0] == 0xa1 && q[1] == 0xfe:
		return []byte{0}, true
	}
	return d.about.answer(q)
}
func (d *Drive) in(end int, p [][]byte) (int, bool) {
	size := 0
	for _, b := range p {
		size += len(b)
	}
	switch d.state {
	case 2:
		if d.stall { // more was expected than there is
			d.stall, d.state = false, 3
			return 0, false
		}
		n := min(int64(size), d.left, d.more)
		p = upTo(p, n)
		if d.at >= 0 {
			if err := d.s.Read(p, d.at); err != nil {
				d.m.Log("USB drive: reading at %d: %v", d.at, err)
				d.fail(3, 0x11, 0)
				d.state = 3
				return 0, false
			}
			d.at += n
		} else {
			for _, b := range p {
				d.reply = d.reply[copy(b, d.reply):]
			}
		}
		d.left, d.more = d.left-n, d.more-n
		if d.more == 0 {
			d.state = 3
			// What ends in the middle of a packet says by that that it is all.
			if d.left > 0 && n%512 == 0 && n == int64(size) {
				d.state, d.stall = 2, true
			}
		}
		return int(n), true
	case 3:
		b := make([]byte, 0, 13)
		b = append(b, "USBS"...)
		b = binary.LittleEndian.AppendUint32(b, d.tag)
		b = binary.LittleEndian.AppendUint32(b, uint32(d.left))
		b = append(b, d.bad)
		n := 0
		for _, q := range p {
			c := copy(q, b)
			n, b = n+c, b[c:]
		}
		d.state = 0
		return n, true
	}
	return -1, true
}
func upTo(p [][]byte, n int64) [][]byte {
	var l [][]byte
	for _, b := range p {
		if n <= 0 {
			break
		}
		c := min(int64(len(b)), n)
		l, n = append(l, b[:c]), n-c
	}
	return l
}
func (d *Drive) out(end int, p [][]byte) bool {
	var size int64
	for _, b := range p {
		size += int64(len(b))
	}
	if d.state == 1 {
		n := min(size, d.more)
		if n > 0 {
			if err := d.s.Write(upTo(p, n), d.at); err != nil {
				d.fail(3, 0x0c, 0)
			}
		}
		d.at, d.more, d.left = d.at+n, d.more-n, max(d.left-size, 0)
		if d.left == 0 {
			d.state = 3
		}
		return true
	}
	if size != 31 || len(p) != 1 {
		return false
	}
	var b [31]byte
	copy(b[:], p[0])
	if string(b[:4]) != "USBC" {
		return false
	}
	d.tag = binary.LittleEndian.Uint32(b[4:])
	d.left = int64(binary.LittleEndian.Uint32(b[8:]))
	d.bad, d.at, d.more, d.reply, d.stall = 0, -1, 0, nil, false
	in := b[12]&0x80 != 0
	if b[13]&15 != 0 {
		d.fail(5, 0x25, 0)
	} else {
		d.order(b[15:31])
	}
	switch {
	case d.left == 0:
		d.state = 3
	case in:
		if d.at < 0 {
			d.more = min(int64(len(d.reply)), d.left)
		}
		if d.state = 2; d.more == 0 {
			d.stall = true
		}
	default:
		d.state = 1
	}
	return true
}
func (d *Drive) fail(sense, what, how byte) { d.bad, d.sense = 1, [3]byte{sense, what, how} }

// order is one of the SCSI kind.
func (d *Drive) order(c []byte) {
	big := binary.BigEndian
	blocks := d.s.Size() / d.block
	move := func(from, n int64) {
		if n > 0 && (from < 0 || from > blocks || n > blocks-from) {
			d.fail(5, 0x21, 0)
			return
		}
		d.at, d.more = from*d.block, n*d.block
	}
	give := func(b []byte, most int) { d.reply = b[:min(len(b), most)] }
	switch c[0] {
	case 0x00, 0x1b, 0x1e, 0x35, 0x2f, 0x91: // ready? start, hold it, all written, compare
	case 0x03:
		b := make([]byte, 18)
		b[0], b[2], b[7], b[12], b[13] = 0x70, d.sense[0], 10, d.sense[1], d.sense[2]
		d.sense = [3]byte{}
		give(b, int(c[4]))
	case 0x12:
		if c[1]&1 != 0 {
			switch c[2] {
			case 0:
				give([]byte{d.kind(), 0, 0, 2, 0, 0x80}, int(c[4]))
			case 0x80:
				give(append([]byte{d.kind(), 0x80, 0, 4}, "0001"...), int(c[4]))
			default:
				d.fail(5, 0x24, 0)
			}
			return
		}
		b := append([]byte{d.kind(), 0x80, 5, 2, 31, 0, 0, 0}, "fridolin"...)
		if d.cd {
			b = append(b, "CD drive        1.0 "...)
		} else {
			b = append(b, "Drive           1.0 "...)
		}
		give(b, int(big.Uint16(c[3:])))
	case 0x1a, 0x5a:
		b, most := []byte{0, 0, 0, 0}, int(c[4])
		if d.cd {
			b[1] = 1
		}
		if c[0] == 0x5a {
			b, most = append([]byte{0, 0, 0, 0}, 0, 0, 0, 0), int(big.Uint16(c[7:]))
			b[1] = 6
		} else {
			b[0] = 3
		}
		give(b, most)
	case 0x23:
		b := []byte{0, 0, 0, 8, 0, 0, 0, 0, 2, 0, byte(d.block >> 8), 0}
		big.PutUint32(b[4:], uint32(blocks))
		give(b, int(big.Uint16(c[7:])))
	case 0x25:
		b := make([]byte, 8)
		big.PutUint32(b, uint32(min(blocks-1, 0xffff_ffff)))
		big.PutUint32(b[4:], uint32(d.block))
		give(b, 8)
	case 0x9e:
		b := make([]byte, 32)
		big.PutUint64(b, uint64(blocks-1))
		big.PutUint32(b[8:], uint32(d.block))
		give(b, int(big.Uint32(c[10:])))
	case 0xa0:
		give([]byte{0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0}, int(big.Uint32(c[6:])))
	case 0x28:
		move(int64(big.Uint32(c[2:])), int64(big.Uint16(c[7:])))
	case 0xa8:
		move(int64(big.Uint32(c[2:])), int64(big.Uint32(c[6:])))
	case 0x88:
		move(int64(big.Uint64(c[2:])), int64(big.Uint32(c[10:])))
	case 0x2a:
		if d.cd {
			d.fail(7, 0x27, 0)
			return
		}
		move(int64(big.Uint32(c[2:])), int64(big.Uint16(c[7:])))
	case 0x43: // what is on it: one piece of data
		if !d.cd {
			d.fail(5, 0x20, 0)
			return
		}
		b := []byte{0, 18, 1, 1, 0, 0x14, 1, 0, 0, 0, 0, 0, 0, 0x14, 0xaa, 0, 0, 0, 0, 0}
		if f := c[2]&15 | c[9]>>6; f == 1 {
			b = []byte{0, 10, 1, 1, 0, 0x14, 1, 0, 0, 0, 0, 0}
		} else if f != 0 {
			d.fail(5, 0x24, 0)
			return
		} else if c[1]&2 != 0 { // as minutes, seconds and 75ths
			n := blocks + 150
			copy(b[8:], []byte{0, 0, 2, 0})
			copy(b[16:], []byte{0, byte(n / 75 / 60), byte(n / 75 % 60), byte(n % 75)})
		} else {
			big.PutUint32(b[16:], uint32(blocks))
		}
		give(b, int(big.Uint16(c[7:])))
	case 0x46: // what it can: read DVDs
		if !d.cd {
			d.fail(5, 0x20, 0)
			return
		}
		b := []byte{0, 0, 0, 0, 0, 0, 0, 0x10,
			0, 0, 3, 8, 0, 0x10, 1, 0, 0, 8, 0, 0,
			0, 1, 3, 8, 0, 0, 0, 8, 1, 0, 0, 0,
			0, 0x10, 1, 8, 0, 0, 8, 0, 0, 0x10, 0, 0,
			0, 0x1f, 1, 4, 1, 0, 1, 0}
		big.PutUint32(b, uint32(len(b)-4))
		give(b, int(big.Uint16(c[7:])))
	case 0x4a:
		if !d.cd {
			d.fail(5, 0x20, 0)
			return
		}
		b := []byte{0, 2, 0x80, 0x10}
		if c[4]&0x10 != 0 {
			b = []byte{0, 6, 4, 0x10, 0, 2, 0, 0}
		}
		give(b, int(big.Uint16(c[7:])))
	case 0x51:
		if !d.cd {
			d.fail(5, 0x20, 0)
			return
		}
		b := make([]byte, 34)
		b[1], b[2], b[3], b[4], b[5], b[6], b[7] = 32, 0x0e, 1, 1, 1, 1, 0x20
		give(b, int(big.Uint16(c[7:])))
	case 0xad: // it is a DVD of one layer, not protected
		if !d.cd || c[7] > 1 {
			d.fail(5, 0x24, 0)
			return
		}
		b := make([]byte, 8)
		if c[7] == 0 {
			b = make([]byte, 2052)
			b[4], b[5], b[6] = 1, 2, 1
			big.PutUint32(b[8:], 0x30000)
			big.PutUint32(b[12:], uint32(0x30000+blocks-1))
		}
		big.PutUint16(b, uint16(len(b)-2))
		give(b, int(big.Uint16(c[8:])))
	default:
		d.fail(5, 0x20, 0)
	}
}
func (d *Drive) kind() byte {
	if d.cd {
		return 5
	}
	return 0
}
