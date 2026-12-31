// Package pc plays an ordinary PC for a virtual machine, for systems that know
// nothing of ours, such as Windows: a board with firmware, a fast disk, USB with
// keyboard, pointer and a drive, a network card and a screen. All of them are
// devices that Windows has drivers for.
//
// The processors, their interrupts and the clocks that count are the kernel's
// (kernel/src/arch/x86_64/bucket/pc.rs). Here arrives what is neither memory nor
// known there: an instruction that touches a device.
//
// Everything the machine says is said by somebody who may want to break out. Each
// number is read once, looked at, and only then used.
package pc

import (
	"fmt"
	"io"
	"sort"
	"sync"
	"sync/atomic"
	"unsafe"
)

// Where things are. Memory goes up to `hole` and on from 4 GB.
const (
	hole      = 0x8000_0000
	ecamPlace = 0xe000_0000 // the devices' configuration, 1 MB for each bus
	ecamSize  = 0x1000_0000
	lineChip  = 0xfec0_0000
	apicPlace = 0xfee0_0000
	fourGB    = 1 << 32
)

// Kernel is what the machine needs from below.
type Kernel interface {
	// Memory from an address on, or nil if there is not that much in one piece.
	At(addr, size uint64) []byte
	// Interrupt sends a message as devices do: a write to a processor's controller.
	Interrupt(address, data uint64)
	// Controller reads or writes a register of a processor's own controller.
	Controller(cpu int, at uint64, write bool, value uint32) uint32
	// Place shows a piece of our memory at an address of the machine, or takes it
	// away again. What may only be read, or nothing at all, comes here as a touch.
	Place(b *Block, addr uint64, how Access)
	// Memory for that.
	Memory(size int) (*Block, error)
	// Restart starts the machine anew, Off ends it.
	Restart()
	Off()
	Log(format string, a ...any)
}
type Access int

const (
	Nothing Access = iota
	ReadOnly
	ReadWrite
)

// Block is memory of a device that the machine reaches without us: the screen, the
// firmware.
type Block struct {
	Bytes []byte
	Slot  int // whoever places it knows it by that
}

// Registers of a processor, as the kernel hands them over.
type Registers [40]uint64

const (
	atCPU    = 0
	atWhy    = 2
	atWhat   = 3
	atA      = 4
	atB      = 5
	atC      = 6
	atChange = 7
	atRegs   = 8
	atIP     = 24
	atFlags  = 25
	atCR0    = 26
	atCR3    = 27
	atCR4    = 28
	atEFER   = 29
	atBases  = 30 // es cs ss ds fs gs
	atKind   = 36 // of the code segment
	atLevel  = 37

	rax = 0
	rcx = 1
	rdx = 2
	rsp = 4
	rsi = 6
	rdi = 7
)

// Why a processor came back.
const (
	WhyNothing = 0
	WhyStopped = 2
	WhyTouched = 3
	WhyRefused = 4
	WhyPort    = 5
	WhyServed  = 6
	WhyRestart = 7
	WhyCrash   = 8
)

// region is a range of addresses, or of ports, that a device answers for.
type region struct {
	from, size uint64
	get        func(at uint64, size int) uint64
	set        func(at uint64, size int, v uint64)
}
type regions struct {
	list atomic.Pointer[[]region]
	mu   sync.Mutex
}

func (l *regions) find(at uint64) *region {
	p := l.list.Load()
	if p == nil {
		return nil
	}
	all := *p
	i := sort.Search(len(all), func(i int) bool { return all[i].from > at }) - 1
	if i >= 0 && at-all[i].from < all[i].size {
		return &all[i]
	}
	return nil
}

// change takes away what began at `old` and adds r, if it has a size. A place that is
// taken stays with whoever has it.
func (l *regions) change(old uint64, had bool, r region) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	var all []region
	if p := l.list.Load(); p != nil {
		for _, o := range *p {
			if !had || o.from != old {
				all = append(all, o)
			}
		}
	}
	ok := r.size > 0
	for _, o := range all {
		if r.from < o.from+o.size && o.from < r.from+r.size {
			ok = false
		}
	}
	if ok {
		all = append(all, r)
		sort.Slice(all, func(i, j int) bool { return all[i].from < all[j].from })
	}
	l.list.Store(&all)
	return ok
}

// Machine is one PC.
type Machine struct {
	Kernel
	Config
	memory, ports regions
	bus           bus
	board         board

	usb      *usb
	Keyboard *Keyboard
	Pointer  *Pointer
	Screen   *Screen
	Card     *Card
	disk     *disk
}

// Config says what the PC has.
type Config struct {
	CPUs          int
	Memory        uint64 // bytes
	Firmware      []byte // the code
	Settings      Store  // what the firmware keeps, as big as it is
	Disk          Storage
	Installer     Storage // a file that is a USB drive, such as one for installing. Or nil
	Extra         Storage // a second one
	Width, Height int
	Address       [6]byte                          // of the network card
	Network       func(frame []byte, checked bool) // takes what the machine sends
	Serial        string
	Clock         func() int64 // seconds since 1970
	Shift         int64        // what the machine has set its clock to, against that
	Shifted       func(int64)  // it has set it anew; it will expect that after the next start too
	Said          io.Writer    // what comes out of its serial port, or nil
}

// Store keeps the few settings of the firmware.
type Store interface {
	Load() []byte
	Save(at int, b []byte)
}

// Storage is a disk. The pieces of one request lie one after the other on it.
type Storage interface {
	Size() int64
	Read(p [][]byte, at int64) error
	Write(p [][]byte, at int64) error
	Forget(at, size int64) error
	Flush() error
}

// New puts it together. Nothing runs yet.
func New(k Kernel, c Config) (*Machine, error) {
	if c.Memory < 64<<20 || c.Memory%(2<<20) != 0 || c.CPUs < 1 || c.CPUs > 32 {
		return nil, fmt.Errorf("a PC with %d processors and %d MB cannot be", c.CPUs, c.Memory>>20)
	}
	m := &Machine{Kernel: k, Config: c}
	if err := m.addBoard(); err != nil {
		return nil, err
	}
	if err := m.addScreen(); err != nil {
		return nil, err
	}
	if c.Disk != nil {
		m.addDisk(c.Disk)
	}
	m.addUSB()
	m.addCard()
	return m, nil
}

// Low is how much of the memory lies below the hole.
func (c *Config) Low() uint64 { return min(c.Memory, hole) }

// Reset brings all devices back to how they are after switching on.
func (m *Machine) Reset() {
	for _, f := range m.bus.all() {
		f.reset()
	}
	m.board.reset()
}

// Handle does what a processor came back for. False: this machine is broken.
func (m *Machine) Handle(r *Registers) bool {
	r[atChange] = 0
	switch r[atWhy] {
	case WhyNothing:
	case WhyTouched:
		if err := m.touch(r, r[atA]); err != nil {
			m.Log("processor %d at %#x: address %#x: %v", r[atCPU], r[atIP], r[atA], err)
			return false
		}
	case WhyPort:
		if err := m.port(r); err != nil {
			m.Log("processor %d at %#x: port %#x: %v", r[atCPU], r[atIP], r[atWhat], err)
			return false
		}
	case WhyServed:
		m.board.lines.served(byte(r[atWhat]))
	case WhyRestart:
		m.Restart()
	case WhyStopped:
		m.Log("processor %d stopped at %#x, stack %#x, tables %#x: starting anew", r[atCPU], r[atA], r[atB], r[atC])
		m.Restart()
	case WhyCrash:
		m.Log("its system gave up: %#x (%#x, %#x, %#x)", r[atWhat], r[atA], r[atB], r[atC])
	default:
		m.Log("processor %d: impossible state (%d) at %#x: %#x %#x", r[atCPU], r[atWhy], r[atA], r[atB], r[atC])
		return false
	}
	return true
}

func ones(size int) uint64 { return ^uint64(0) >> (64 - 8*uint(size)) }

// load and store reach an address: memory, a device, or nothing.
func (m *Machine) load(cpu int, at uint64, size int) uint64 {
	if b := m.At(at, uint64(size)); b != nil {
		return take(b, size)
	}
	if at&^0xfff == apicPlace {
		return uint64(m.Controller(cpu, at&0xfff, false, 0)) >> (8 * (at & 3))
	}
	if r := m.memory.find(at); r != nil && at-r.from+uint64(size) <= r.size {
		return r.get(at-r.from, size) & ones(size)
	}
	return ones(size)
}
func (m *Machine) store(cpu int, at uint64, size int, v uint64) {
	v &= ones(size)
	if b := m.At(at, uint64(size)); b != nil {
		put(b, size, v)
		return
	}
	if at&^0xfff == apicPlace {
		m.Controller(cpu, at&0xfff, true, uint32(v))
		return
	}
	if r := m.memory.find(at); r != nil && at-r.from+uint64(size) <= r.size {
		r.set(at-r.from, size, v)
	}
}

// Numbers in memory that somebody else may be changing at this moment: read and
// written in one piece where the size allows.
func take(b []byte, size int) uint64 {
	p := unsafe.Pointer(&b[0])
	switch a := uintptr(p); {
	case size == 1:
		return uint64(b[0])
	case size == 4 && a&3 == 0:
		return uint64(atomic.LoadUint32((*uint32)(p)))
	case size == 8 && a&7 == 0:
		return atomic.LoadUint64((*uint64)(p))
	}
	var v uint64
	for i := range size {
		v |= uint64(b[i]) << (8 * i)
	}
	return v
}
func put(b []byte, size int, v uint64) {
	p := unsafe.Pointer(&b[0])
	switch a := uintptr(p); {
	case size == 1:
		b[0] = byte(v)
		return
	case size == 4 && a&3 == 0:
		atomic.StoreUint32((*uint32)(p), uint32(v))
		return
	case size == 8 && a&7 == 0:
		atomic.StoreUint64((*uint64)(p), v)
		return
	}
	for i := range size {
		b[i] = byte(v >> (8 * i))
	}
}

// part reads or changes a piece of a register that is wider than what was asked for.
func part(v uint64, at uint64, size int) uint64 { return v >> (8 * at) & ones(size) }
func mix(old, v uint64, at uint64, size int) uint64 {
	m := ones(size) << (8 * at)
	return old&^m | v<<(8*at)&m
}
