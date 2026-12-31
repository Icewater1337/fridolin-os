package pc

import (
	"encoding/binary"
	"errors"
	"sync"
	"time"
)

// The board: what every PC has, whatever is plugged in. The firmware (OVMF) expects
// the one that QEMU calls "q35", so it is that, as far as anybody looks.
//
//	0x70    the clock with the battery, and a little memory
//	0x510   what the firmware asks about the machine (see tables.go)
//	0x600   the power button, switching off, a timer
//	0x3f8   a serial port, for tests
//	0xcf8   the bus; 0xcf9 starts anew

const powerPorts = 0x600
const powerLine = 9

type board struct {
	m        *Machine
	lines    lines
	flash    flash
	firmware *Block
	codeAt   uint64
	files    files

	mu       sync.Mutex
	index    byte
	memory   [128]byte
	settings byte // register B of the clock
	// While the machine sets its clock, the new time as far as it is there, and what it began with.
	held, before moment
	status       uint16
	enable       uint16
	control      uint16
	begin        time.Time
	serial       [8]byte
	spoken       bool // the serial port could take more, and has not said so yet
}

func (m *Machine) addBoard() error {
	b := &m.board
	b.m, b.begin = m, time.Now()
	if n := len(m.Firmware); n == 0 || n%4096 != 0 || n > 8<<20 {
		return errors.New("this is no firmware")
	}
	var err error
	if b.firmware, err = m.Kernel.Memory(len(m.Firmware)); err != nil {
		return err
	}
	copy(b.firmware.Bytes, m.Firmware)
	b.codeAt = fourGB - uint64(len(m.Firmware))
	b.flash = flash{m: m, store: m.Settings}
	n := len(m.Settings.Load())
	if n == 0 || n%4096 != 0 {
		return errors.New("the file for the firmware's settings is broken")
	}
	if b.flash.block, err = m.Kernel.Memory(n); err != nil {
		return err
	}
	b.flash.at = b.codeAt - uint64(len(b.flash.block.Bytes))
	m.addBus()
	host := m.addFunction(0, 0x8086, 0x29c0, 0x060000, 0x1af4, 0x1100)
	for i := 0x40; i < 256; i++ {
		host.may[i] = 0xff // what the firmware sets there we know already
	}
	bridge := m.addFunction(0x1f<<3, 0x8086, 0x2918, 0x060100, 0x1af4, 0x1100)
	bridge.space[0x0e] = 0x80
	for i := 0x40; i < 256; i++ {
		bridge.may[i] = 0xff
	}
	binary.LittleEndian.PutUint32(bridge.space[0x40:], powerPorts|1)
	b.lines.m = m
	m.memory.change(0, false, region{from: lineChip, size: 0x1000, get: b.lines.get, set: b.lines.set})
	m.memory.change(0, false, region{from: b.flash.at, size: uint64(len(b.flash.block.Bytes)), get: b.flash.get, set: b.flash.set})
	m.memory.change(0, false, region{from: b.codeAt, size: uint64(len(m.Firmware)),
		get: func(at uint64, size int) uint64 { return take(m.Firmware[at:at+uint64(size)], size) },
		set: func(uint64, int, uint64) {}})
	ports := func(from, size uint64, get func(uint64, int) uint64, set func(uint64, int, uint64)) {
		m.ports.change(0, false, region{from, size, get, set})
	}
	ports(0x70, 2, b.clockGet, b.clockSet)
	ports(powerPorts, 0x80, b.powerGet, b.powerSet)
	ports(0x3f8, 8, b.serialGet, b.serialSet)
	// Where firmware that was made for it says what it is doing.
	ports(0x402, 1, func(uint64, int) uint64 { return 0xe9 }, func(_ uint64, _ int, v uint64) {
		if m.Said != nil {
			m.Said.Write([]byte{byte(v)})
		}
	})
	b.files.m = m
	ports(0x510, 12, b.files.get, b.files.set)
	return m.describe()
}
func (b *board) reset() {
	m := b.m
	m.Place(b.firmware, b.codeAt, ReadOnly)
	b.flash.reset()
	b.lines.reset()
	b.mu.Lock()
	b.status, b.enable, b.control, b.index, b.settings = 0, 0, 1, 0, 2
	low, high := (m.Low()-16<<20)>>16, (m.Config.Memory-m.Low())>>16
	b.memory[0x34], b.memory[0x35] = byte(low), byte(low>>8)
	b.memory[0x5b], b.memory[0x5c], b.memory[0x5d] = byte(high), byte(high>>8), byte(high>>16)
	b.mu.Unlock()
}

// code is the firmware's memory, for somebody who has to read its instructions.
func (b *board) code(at, size uint64) []byte {
	if at >= b.codeAt && at+size <= fourGB {
		return b.firmware.Bytes[at-b.codeAt:][:size]
	}
	return nil
}

// ---- the clock with the battery ----

// moment is a time as this clock has it: second, minute, hour, day, month, year.
type moment [6]int

func (b *board) moment() moment {
	if b.settings&holds != 0 {
		return b.held
	}
	t := time.Unix(b.m.Clock()+b.m.Shift, 0).UTC()
	return moment{t.Second(), t.Minute(), t.Hour(), t.Day(), int(t.Month()), t.Year()}
}
func (b *board) setMoment(t moment) {
	if b.settings&holds != 0 {
		b.held = t
		return
	}
	shift := time.Date(t[5], time.Month(t[4]), t[3], t[2], t[1], t[0], 0, time.UTC).Unix() - b.m.Clock()
	if shift != b.m.Shift {
		b.m.Shift = shift
		if b.m.Shifted != nil {
			b.m.Shifted(shift)
		}
	}
}

// Bits of register B.
const (
	holds  = 0x80 // the clock stands still while it is set
	plain  = 4    // numbers, or else two decimal digits
	hour24 = 2
)

func (b *board) clockGet(at uint64, size int) uint64 {
	if at == 0 {
		return 0xff
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	t := b.moment()
	n := func(v int) uint64 {
		if b.settings&plain == 0 {
			v = v/10%10<<4 | v%10
		}
		return uint64(v) & 0xff
	}
	switch b.index {
	case 0:
		return n(t[0])
	case 2:
		return n(t[1])
	case 4:
		if b.settings&hour24 == 0 {
			h, late := (t[2]+11)%12+1, uint64(0)
			if t[2] >= 12 {
				late = 0x80
			}
			return n(h) | late
		}
		return n(t[2])
	case 6:
		return n(int(time.Date(t[5], time.Month(t[4]), t[3], 0, 0, 0, 0, time.UTC).Weekday()) + 1)
	case 7:
		return n(t[3])
	case 8:
		return n(t[4])
	case 9:
		return n(t[5] % 100)
	case 0x32:
		return n(t[5] / 100)
	case 0x0a:
		return 0x26
	case 0x0b:
		return uint64(b.settings)
	case 0x0c:
		return 0
	case 0x0d:
		return 0x80
	}
	return uint64(b.memory[b.index])
}
func (b *board) clockSet(at uint64, size int, v uint64) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if at == 0 {
		b.index = byte(v) & 0x7f
		return
	}
	t := b.moment()
	n := func(v uint64) int {
		if b.settings&plain == 0 {
			return int(v>>4&15*10 + v&15)
		}
		return int(v & 0xff)
	}
	switch b.index {
	case 0:
		t[0] = n(v)
	case 2:
		t[1] = n(v)
	case 4:
		t[2] = n(v)
		if b.settings&hour24 == 0 {
			t[2] = n(v&0x7f)%12 + int(v>>7&1)*12
		}
	case 7:
		t[3] = n(v)
	case 8:
		t[4] = n(v)
	case 9:
		t[5] = t[5]/100*100 + n(v)
	case 0x32:
		t[5] = n(v)*100 + t[5]%100
	case 0x0b:
		began := b.settings&holds == 0
		b.settings = byte(v) &^ 0x70 // it does not interrupt
		if began {
			b.before = t
		} else if t == b.before {
			return // it has only looked
		}
		if began == (b.settings&holds != 0) {
			b.setMoment(t)
		}
		return
	case 6, 0x0a, 0x0c, 0x0d:
		return
	default:
		b.memory[b.index] = byte(v)
		return
	}
	b.setMoment(t)
}

// ---- power ----

func (b *board) powerGet(at uint64, size int) uint64 {
	b.mu.Lock()
	defer b.mu.Unlock()
	var w uint64
	switch at &^ 7 {
	case 0:
		w = uint64(b.status) | uint64(b.enable)<<16 | uint64(b.control)<<32
	case 8:
		w = uint64(uint32(time.Since(b.begin).Nanoseconds() / 1000 * 3579545 / 1000000))
	}
	return part(w, at&7, size)
}
func (b *board) powerSet(at uint64, size int, v uint64) {
	b.mu.Lock()
	off := false
	if at < 8 {
		w := mix(uint64(b.enable)<<16|uint64(b.control)<<32, v, at, size)
		if at < 2 {
			b.status &^= uint16(w) // those that it names are over
		}
		b.enable, b.control = uint16(w>>16), uint16(w>>32)|1
		off = b.control>>13&1 != 0 && b.control>>10&7 == 5
		b.control &^= 1 << 13
	}
	level := b.status&b.enable != 0
	b.mu.Unlock()
	b.lines.pull(powerLine, level)
	if off {
		b.m.Off()
	}
}

// PressPower is what a short press on the button does: the system in there decides. It says
// whether that is listening already.
func (m *Machine) PressPower() bool {
	b := &m.board
	b.mu.Lock()
	b.status |= 1 << 8
	level := b.status&b.enable != 0
	heard := b.enable>>8&1 != 0
	b.mu.Unlock()
	b.lines.pull(powerLine, level)
	return heard
}

// ---- a serial port that only talks ----

const serialLine = 4

func (b *board) serialGet(at uint64, size int) uint64 {
	b.mu.Lock()
	defer b.mu.Unlock()
	switch at {
	case 0:
		return 0
	case 2:
		if b.spoken && b.serial[1]&2 != 0 {
			b.spoken = false // whoever reads why it was called has been told
			b.serialTell()
			return 2
		}
		return 1
	case 5:
		return 0x60
	case 6:
		return 0xb0
	}
	return uint64(b.serial[at])
}
func (b *board) serialSet(at uint64, size int, v uint64) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if at <= 1 && b.serial[3]&0x80 != 0 {
		return // how fast it is
	}
	if at == 0 {
		if b.m.Said != nil {
			b.m.Said.Write([]byte{byte(v)})
		}
		b.spoken = false // and at once ready for more
		b.serialTell()
		b.spoken = true
	} else {
		b.spoken = b.spoken || at == 1 && v&2 != 0 && b.serial[1]&2 == 0
		b.serial[at] = byte(v)
	}
	b.serialTell()
}
func (b *board) serialTell() {
	b.lines.pull(serialLine, b.spoken && b.serial[1]&2 != 0 && b.serial[4]&8 != 0)
}

// ---- interrupts by lines, for the few that have no message ----

type lines struct {
	m     *Machine
	mu    sync.Mutex
	pick  byte
	to    [24]uint64
	level [24]bool
}

const (
	lineHeld  = 1 << 14 // sent, not served yet
	lineLevel = 1 << 15
	lineOff   = 1 << 16
)

func (l *lines) reset() {
	l.mu.Lock()
	for i := range l.to {
		l.to[i], l.level[i] = lineOff, false
	}
	l.mu.Unlock()
}
func (l *lines) get(at uint64, size int) uint64 {
	l.mu.Lock()
	defer l.mu.Unlock()
	switch {
	case at == 0:
		return uint64(l.pick)
	case at != 0x10:
		return 0
	case l.pick == 1:
		return 0x20 | 23<<16
	case l.pick >= 0x10 && l.pick < 0x40:
		return l.to[(l.pick-0x10)/2] >> (32 * (l.pick & 1)) & 0xffff_ffff
	}
	return 0
}
func (l *lines) set(at uint64, size int, v uint64) {
	switch at {
	case 0:
		l.mu.Lock()
		l.pick = byte(v)
		l.mu.Unlock()
	case 0x10:
		l.mu.Lock()
		if n := int(l.pick) - 0x10; n >= 0 && n < 48 {
			const only = lineHeld | 1<<12
			t := &l.to[n/2]
			*t = mix(*t, v, uint64(n&1*4), 4)&^only | *t&only
			if *t&lineLevel == 0 {
				*t &^= lineHeld
			}
			l.mu.Unlock()
			l.look(n / 2)
			return
		}
		l.mu.Unlock()
	case 0x40:
		l.served(byte(v))
	}
}
func (l *lines) pull(n int, level bool) {
	l.mu.Lock()
	was := l.level[n]
	l.level[n] = level
	edge := l.to[n]&lineLevel == 0
	l.mu.Unlock()
	if level && (!edge || !was) {
		l.look(n)
	}
}
func (l *lines) look(n int) {
	l.mu.Lock()
	t := l.to[n]
	if !l.level[n] || t&(lineOff|lineHeld) != 0 {
		l.mu.Unlock()
		return
	}
	if t&lineLevel != 0 {
		l.to[n] |= lineHeld
	}
	l.mu.Unlock()
	l.m.Interrupt(apicPlace|t>>56<<12|t>>11&1<<2, t&0x7ff|1<<14|t&lineLevel)
}
func (l *lines) served(vector byte) {
	var again []int
	l.mu.Lock()
	for i := range l.to {
		if byte(l.to[i]) == vector && l.to[i]&lineHeld != 0 {
			l.to[i] &^= lineHeld
			again = append(again, i)
		}
	}
	l.mu.Unlock()
	for _, i := range again {
		l.look(i)
	}
}

// ---- where the firmware keeps its settings ----

// A chip that is read like memory, and written by commands.
type flash struct {
	m     *Machine
	store Store
	block *Block
	at    uint64

	mu     sync.Mutex
	mode   byte // the last command
	status byte
	left   int // of a write in one go: bytes still to come, or -1 for their number
}

func (f *flash) reset() {
	f.mu.Lock()
	defer f.mu.Unlock()
	copy(f.block.Bytes, f.store.Load())
	f.mode, f.status = 0xff, 0x80
	f.m.Place(f.block, f.at, ReadOnly)
}
func (f *flash) get(at uint64, size int) uint64 {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.mode == 0xff {
		return take(f.block.Bytes[at:at+uint64(size)], size)
	}
	return uint64(f.status) * 0x0101_0101_0101_0101
}
func (f *flash) write(at uint64, size int, v uint64) {
	b := f.block.Bytes[at : at+uint64(size)]
	put(b, size, v)
	f.store.Save(int(at), b)
}
func (f *flash) set(at uint64, size int, v uint64) {
	f.mu.Lock()
	defer f.mu.Unlock()
	to := func(mode byte) {
		if (mode == 0xff) != (f.mode == 0xff) {
			how := Nothing
			if mode == 0xff {
				how = ReadOnly
			}
			f.m.Place(f.block, f.at, how)
		}
		f.mode = mode
	}
	switch c := byte(v); f.mode {
	case 0x10, 0x40: // one number
		f.write(at, size, v)
		to(0x70)
	case 0x20:
		if c == 0xd0 {
			b := f.block.Bytes[at&^0xfff:][:0x1000]
			for i := range b {
				b[i] = 0xff
			}
			f.store.Save(int(at&^0xfff), b)
		}
		to(0x70)
	case 0xe8:
		switch {
		case f.left < 0:
			f.left = int(v&0xffff) + 1
		case f.left > 0:
			f.write(at, size, v)
			f.left--
		default:
			to(0x70)
		}
	default:
		switch c {
		case 0x50:
			f.status = 0x80
			to(0x70)
		case 0xe8:
			f.left = -1
			to(c)
		case 0x10, 0x40, 0x20, 0x70:
			to(c)
		case 0x90, 0x98:
			to(0x70)
		default:
			to(0xff)
		}
	}
}
