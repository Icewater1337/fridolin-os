package pc

import (
	"encoding/binary"
	"sync"
)

// The bus that all devices sit on, as PCI describes it: each has 256 bytes that say
// what it is, where its registers should lie, and how it interrupts.

type bus struct {
	mu   sync.Mutex
	list [256]*function // by device and function
	pick uint32         // what the old way at the ports 0xcf8 and 0xcfc means
}

func (b *bus) all() (l []*function) {
	for _, f := range b.list {
		if f != nil {
			l = append(l, f)
		}
	}
	return l
}

type function struct {
	m     *Machine
	place int // device << 3 | function

	mu         sync.Mutex
	first      [256]byte // after switching on
	space      [256]byte
	may        [256]byte // bits that the machine can change
	capability byte      // where the next one goes
	last       byte
	bars       [6]bar

	msi, msix byte // where these are, or 0
	vectors   []vector
	table     tablePlace

	onReset func()
}
type bar struct {
	size  uint64
	io    bool
	get   func(at uint64, size int) uint64
	set   func(at uint64, size int, v uint64)
	block *Block

	on bool
	at uint64
}
type vector struct {
	address uint64
	data    uint32
	off     bool
	waits   bool
}
type tablePlace struct {
	bar        int
	from, bits uint64 // the table, and which of them wait
}

const (
	commandIO     = 1
	commandMemory = 2
)

// addFunction puts a device onto the bus.
func (m *Machine) addFunction(place int, vendor, device uint16, class uint32, sub ...uint16) *function {
	f := &function{m: m, place: place, capability: 0x40}
	s := &f.space
	binary.LittleEndian.PutUint16(s[0:], vendor)
	binary.LittleEndian.PutUint16(s[2:], device)
	binary.LittleEndian.PutUint32(s[8:], class<<8)
	if len(sub) == 2 {
		binary.LittleEndian.PutUint16(s[0x2c:], sub[0])
		binary.LittleEndian.PutUint16(s[0x2e:], sub[1])
	}
	f.may[4], f.may[5] = 0x07, 0x04 // ports, memory, sending; no old interrupts
	f.may[0x0c], f.may[0x3c] = 0xff, 0xff
	m.bus.list[place] = f
	return f
}

// add puts in one more capability and says where.
func (f *function) add(id byte, body []byte, may []byte) byte {
	at := f.capability
	if f.last == 0 {
		f.space[0x34] = at
		f.space[6] |= 0x10
	} else {
		f.space[f.last+1] = at
	}
	f.space[at] = id
	copy(f.space[at+2:], body)
	copy(f.may[at+2:], may)
	f.last = at
	f.capability = (at + 2 + byte(len(body)) + 3) &^ 3
	return at
}
func (f *function) withBar(n int, b bar) {
	f.bars[n] = b
	mask := ^uint32(b.size - 1)
	if b.io {
		f.space[0x10+4*n] = 1
	}
	binary.LittleEndian.PutUint32(f.may[0x10+4*n:], mask)
}

// withMSI: interrupts as one write that the device does itself.
func (f *function) withMSI() {
	f.msi = f.add(0x05, make([]byte, 12), []byte{0x71, 0, 0xfc, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff})
	f.space[f.msi+2] = 0x80 // addresses of 64 bits
	f.may[f.msi+2] = 1
}

// withMSIX: the same with many of them, in a table at a place of a bar.
func (f *function) withMSIX(n, bar int, from uint64) {
	bits := from + 0x800 // in the same page: up to 128 of them
	if n > 128 || bits+16 > f.bars[bar].size {
		panic("the interrupts have no place")
	}
	b := binary.LittleEndian.AppendUint16(nil, uint16(n-1))
	b = binary.LittleEndian.AppendUint32(b, uint32(from)|uint32(bar))
	b = binary.LittleEndian.AppendUint32(b, uint32(bits)|uint32(bar))
	f.msix = f.add(0x11, b, []byte{0, 0xc0})
	f.vectors = make([]vector, n)
	f.table = tablePlace{bar, from, bits}
	o := f.bars[bar]
	inner := o
	o.get = func(at uint64, size int) uint64 {
		if at >= from && at < from+16*uint64(n) {
			f.mu.Lock()
			defer f.mu.Unlock()
			v := &f.vectors[(at-from)/16]
			var w uint64
			switch at & 8 {
			case 0:
				w = v.address
			default:
				w = uint64(v.data)
				if v.off {
					w |= 1 << 32
				}
			}
			return part(w, at&7, size)
		}
		if at >= bits {
			f.mu.Lock()
			defer f.mu.Unlock()
			var w uint64
			for i := range f.vectors {
				if f.vectors[i].waits && uint64(i/64) == (at-bits)/8 {
					w |= 1 << (i % 64)
				}
			}
			return part(w, at&7, size)
		}
		return inner.get(at, size)
	}
	o.set = func(at uint64, size int, x uint64) {
		if at >= from && at < from+16*uint64(n) {
			f.mu.Lock()
			i := int(at-from) / 16
			v := &f.vectors[i]
			if at&8 == 0 {
				v.address = mix(v.address, x, at&7, size)
			} else {
				w := uint64(v.data)
				if v.off {
					w |= 1 << 32
				}
				w = mix(w, x, at&7, size)
				v.data, v.off = uint32(w), w>>32&1 != 0
			}
			f.mu.Unlock()
			f.catchUp()
			return
		}
		if at < bits {
			inner.set(at, size, x)
		}
	}
	f.bars[bar] = o
}

// catchUp sends what had to wait.
func (f *function) catchUp() {
	f.mu.Lock()
	var now []vector
	if f.msix != 0 && f.space[f.msix+3]&0xc0 == 0x80 {
		for i := range f.vectors {
			if v := &f.vectors[i]; v.waits && !v.off {
				v.waits = false
				now = append(now, *v)
			}
		}
	}
	f.mu.Unlock()
	for _, v := range now {
		f.m.Interrupt(v.address, uint64(v.data))
	}
}

// interrupt tells the machine that there is something new.
func (f *function) interrupt(n int) {
	f.mu.Lock()
	switch {
	case f.msix != 0 && f.space[f.msix+3]&0x80 != 0:
		if n >= len(f.vectors) {
			break
		}
		v := &f.vectors[n]
		if v.off || f.space[f.msix+3]&0x40 != 0 {
			v.waits = true
			break
		}
		a, d := v.address, uint64(v.data)
		f.mu.Unlock()
		f.m.Interrupt(a, d)
		return
	case f.msi != 0 && f.space[f.msi+2]&1 != 0:
		a := binary.LittleEndian.Uint64(f.space[f.msi+4:])
		d := uint64(binary.LittleEndian.Uint16(f.space[f.msi+12:]))
		f.mu.Unlock()
		f.m.Interrupt(a, d)
		return
	}
	f.mu.Unlock()
}

func (f *function) reset() {
	f.mu.Lock()
	if f.first == [256]byte{} {
		f.first = f.space
	}
	f.space = f.first
	for i := range f.vectors {
		f.vectors[i] = vector{off: true}
	}
	f.arrange()
	f.mu.Unlock()
	if f.onReset != nil {
		f.onReset()
	}
}

func (f *function) get(at uint64, size int) uint64 {
	if at+uint64(size) > 256 {
		if at >= 256 {
			return 0 // nothing of the newer kind
		}
		return ones(size)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	return take(f.space[at:at+uint64(size)], size)
}
func (f *function) set(at uint64, size int, v uint64) {
	if at+uint64(size) > 256 {
		return
	}
	f.mu.Lock()
	for i := range size {
		p := at + uint64(i)
		f.space[p] = f.space[p]&^f.may[p] | byte(v>>(8*i))&f.may[p]
	}
	if at < 0x28 && at+uint64(size) > 4 {
		f.arrange()
	}
	f.mu.Unlock()
	if f.msix != 0 && at <= uint64(f.msix)+3 && at+uint64(size) > uint64(f.msix)+3 {
		f.catchUp()
	}
}

// arrange lets the registers lie where the machine wants them.
func (f *function) arrange() {
	for i := range f.bars {
		b := &f.bars[i]
		if b.size == 0 {
			continue
		}
		at := uint64(binary.LittleEndian.Uint32(f.space[0x10+4*i:])) &^ 15
		on := f.space[4]&commandMemory != 0
		list := &f.m.memory
		if b.io {
			at = uint64(binary.LittleEndian.Uint32(f.space[0x10+4*i:])) &^ 3
			on, list = f.space[4]&commandIO != 0, &f.m.ports
		}
		// Never where memory is, nor what belongs to the board.
		if at == 0 || !b.io && (at < f.m.Low() || at+b.size > lineChip || at < ecamPlace+ecamSize && at+b.size > ecamPlace) || b.io && at+b.size > 0x10000 {
			on = false
		}
		if on == b.on && (!on || at == b.at) {
			continue
		}
		if b.block != nil {
			if b.on {
				f.m.Place(b.block, b.at, Nothing)
			}
			if on {
				f.m.Place(b.block, at, ReadWrite)
			}
		} else {
			r := region{from: at, size: b.size, get: b.get, set: b.set}
			if !on {
				r.size = 0
			}
			if !list.change(b.at, b.on, r) {
				on = false
			}
		}
		b.on, b.at = on, at
	}
}

// ---- the two ways to that ----

func (b *bus) at(n uint64) *function {
	if n < uint64(len(b.list)) {
		return b.list[n]
	}
	return nil
}
func (m *Machine) addBus() {
	b := &m.bus
	m.memory.change(0, false, region{from: ecamPlace, size: ecamSize,
		get: func(at uint64, size int) uint64 {
			if f := b.at(at >> 12); f != nil {
				return f.get(at&0xfff, size)
			}
			return ones(size)
		},
		set: func(at uint64, size int, v uint64) {
			if f := b.at(at >> 12); f != nil {
				f.set(at&0xfff, size, v)
			}
		}})
	picked := func(at uint64) (*function, uint64) {
		b.mu.Lock()
		p := uint64(b.pick)
		b.mu.Unlock()
		if p>>31&1 == 0 {
			return nil, 0
		}
		return b.at(p >> 8 & 0xffff), p&0xfc | at&3
	}
	m.ports.change(0, false, region{from: 0xcf8, size: 8,
		get: func(at uint64, size int) uint64 {
			if at < 4 {
				b.mu.Lock()
				defer b.mu.Unlock()
				return part(uint64(b.pick), at, size)
			}
			if f, r := picked(at); f != nil {
				return f.get(r, size)
			}
			return ones(size)
		},
		set: func(at uint64, size int, v uint64) {
			switch {
			case at == 1 && size == 1: // 0xcf9: a new start
				if v&4 != 0 {
					m.Restart()
				}
			case at == 0 && size == 4:
				b.mu.Lock()
				b.pick = uint32(v)
				b.mu.Unlock()
			case at >= 4:
				if f, r := picked(at); f != nil {
					f.set(r, size, v)
				}
			}
		}})
}
