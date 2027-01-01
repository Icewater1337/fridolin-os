package pc

import (
	"bytes"
	"encoding/binary"
	"math/rand"
	"sync"
	"testing"
	"time"
)

// A PC without a processor: the tests touch its devices as a system would.

type bare struct {
	t      testing.TB
	memory []byte
	mu     sync.Mutex
	heard  []uint64 // the data of the interrupts
}

func (k *bare) At(at, size uint64) []byte {
	if n := uint64(len(k.memory)); at < n && size <= n-at {
		return k.memory[at : at+size : at+size]
	}
	return nil
}
func (k *bare) Interrupt(_, data uint64) {
	k.mu.Lock()
	if len(k.heard) < 1000 {
		k.heard = append(k.heard, data)
	}
	k.mu.Unlock()
}
func (k *bare) Controller(int, uint64, bool, uint32) uint32 { return 0 }
func (k *bare) Place(*Block, uint64, Access)                {}
func (k *bare) Memory(size int) (*Block, error)             { return &Block{Bytes: make([]byte, size)}, nil }
func (k *bare) Restart()                                    {}
func (k *bare) Off()                                        {}
func (k *bare) Log(string, ...any)                          {}

type ramDisk struct {
	mu sync.Mutex
	b  []byte
}

func (d *ramDisk) Size() int64 { return int64(len(d.b)) }
func (d *ramDisk) each(p [][]byte, at int64, f func(disk, piece []byte)) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	for _, b := range p {
		f(d.b[at:at+int64(len(b))], b)
		at += int64(len(b))
	}
	return nil
}
func (d *ramDisk) Read(p [][]byte, at int64) error {
	return d.each(p, at, func(disk, b []byte) { copy(b, disk) })
}
func (d *ramDisk) Write(p [][]byte, at int64) error {
	return d.each(p, at, func(disk, b []byte) { copy(disk, b) })
}
func (d *ramDisk) Forget(at, size int64) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	clear(d.b[at : at+size])
	return nil
}
func (d *ramDisk) Flush() error { return nil }

type noSettings struct{}

func (noSettings) Load() []byte     { return make([]byte, 8192) }
func (noSettings) Save(int, []byte) {}

const usbPlace, diskPlace, cardPlace = 0xc000_0000, 0xc100_0000, 0xc200_0000

func newPC(t testing.TB) (*Machine, *bare, *ramDisk) {
	k := &bare{t: t, memory: make([]byte, 64<<20)}
	d := &ramDisk{b: content(1 << 20)}
	m, err := New(k, Config{CPUs: 1, Memory: 64 << 20, Firmware: make([]byte, 4096), Settings: noSettings{}, Disk: d,
		Installer: &ramDisk{b: content(1 << 20)}, Width: 640, Height: 480, Clock: func() int64 { return 1 }, Network: func([]byte, bool) {}})
	if err != nil {
		t.Fatal(err)
	}
	m.Reset()
	for place, at := range map[int]uint64{2 << 3: diskPlace, 3 << 3: usbPlace, m.Card.f.place: cardPlace} {
		m.store(0, ecamPlace+uint64(place)<<12+0x10, 4, at)
		m.store(0, ecamPlace+uint64(place)<<12+4, 2, 6)
	}
	return m, k, d
}

// Windows does not use a device whose list of interrupts lies outside its registers.
func TestInterruptsLieInside(t *testing.T) {
	m, _, _ := newPC(t)
	for _, f := range m.bus.all() {
		if f.msix == 0 {
			continue
		}
		n := uint64(binary.LittleEndian.Uint16(f.space[f.msix+2:])&0x7ff) + 1
		for i, size := range []uint64{16 * n, (n + 63) / 64 * 8} {
			w := binary.LittleEndian.Uint32(f.space[int(f.msix)+4+4*i:])
			if b := f.bars[w&7]; uint64(w&^7)+size > b.size {
				t.Errorf("device %#x: %#x is outside of its %#x bytes", f.place, w&^7, b.size)
			}
		}
	}
}

// ring is what a driver has in memory for the USB controller.
type ring struct {
	m     *Machine
	at, n uint64
}

func (r *ring) put(p uint64, status, control uint32) uint64 {
	at := r.at + 16*r.n
	r.n++
	r.m.store(0, at, 8, p)
	r.m.store(0, at+8, 4, uint64(status))
	r.m.store(0, at+12, 4, uint64(control|1))
	return at
}

// It asks a device who it is, in the way of Windows' driver: with "event data", whose
// length has to be that of the answer alone, without the question.
func TestUSB(t *testing.T) {
	m, k, _ := newPC(t)
	set := func(at uint64, v uint64) { m.store(0, usbPlace+at, 4, v) }
	const events, table, slots, orders, in, own, asks, buffer = 0x10000, 0x11000, 0x12000, 0x13000, 0x14000, 0x15000, 0x16000, 0x17000
	set(0x3000, 0xfee00000)
	set(0x3008, 0x41)
	set(0x300c, 0)
	m.store(0, ecamPlace+3<<15+uint64(m.bus.list[3<<3].msix)+2, 2, 0x8000)
	m.store(0, table, 8, events)
	m.store(0, table+8, 4, 256)
	set(0x1028, 1)
	set(0x1038, events)
	set(0x103c, 0)
	set(0x1030, table)
	set(0x1034, 0)
	set(0x1020, 2)
	set(0x70, slots)
	set(0x74, 0)
	set(0x58, orders|1)
	set(0x5c, 0)
	set(0x40, usbRuns|usbTells)
	seen := uint64(0)
	next := func() (p uint64, status, control uint32) {
		t.Helper()
		for end := time.Now().Add(3 * time.Second); time.Now().Before(end); time.Sleep(time.Millisecond) {
			if c := uint32(m.load(0, events+16*seen+12, 4)); c&1 == 1 {
				p, status = m.load(0, events+16*seen, 8), uint32(m.load(0, events+16*seen+8, 4))
				seen++
				set(0x1038, events+16*seen|8)
				set(0x103c, 0)
				return p, status, c
			}
		}
		t.Fatal("nothing happens")
		return
	}
	o := &ring{m: m, at: orders}
	order := func(p uint64, control uint32) uint32 {
		t.Helper()
		o.put(p, 0, control)
		set(usbBells, 0)
		_, status, c := next()
		if status>>24 != wentWell || c>>10&63 != saidCommand {
			t.Fatalf("order %#x: %#x %#x", control, status, c)
		}
		return c >> 24
	}
	set(0x440, 1<<9|1<<4) // bring the keyboard to life
	if _, _, c := next(); c>>10&63 != saidSocket {
		t.Fatalf("%#x", c)
	}
	slot := order(0, enableSlot<<10)
	m.store(0, slots+8*uint64(slot), 8, own)
	m.store(0, in+4, 4, 3)
	m.store(0, in+0x20, 4, 1<<27|3<<20)
	m.store(0, in+0x24, 4, 1<<16)
	m.store(0, in+0x40+4, 4, 64<<16|4<<3)
	m.store(0, in+0x40+8, 8, asks|1)
	order(in, addressDevice<<10|slot<<24)
	a := &ring{m: m, at: asks}
	a.put(0x0012_0000_0100_0680, 8, aSetup<<10|1<<6|3<<16)
	a.put(buffer, 18, aData<<10|1<<16|1<<4|2)
	a.put(0xabc0, 0, anEcho<<10|1<<5)
	a.put(0, 0, aStatus<<10|1<<4|2)
	a.put(0xdef0, 0, anEcho<<10|1<<5)
	set(usbBells+4*uint64(slot), 1)
	if p, status, c := next(); p != 0xabc0 || status != wentWell<<24|18 || c>>16 != slot<<8|1 || c&4 == 0 {
		t.Errorf("data: %#x %#x %#x", p, status, c)
	}
	if p, status, _ := next(); p != 0xdef0 || status != wentWell<<24 {
		t.Errorf("status: %#x %#x", p, status)
	}
	if d := k.At(buffer, 19); d[0] != 18 || d[1] != 1 || d[17] != 1 || d[18] != 0 {
		t.Errorf("% x", d)
	}
	k.mu.Lock()
	if len(k.heard) == 0 || k.heard[0] != 0x41 {
		t.Errorf("interrupts: %x", k.heard)
	}
	k.heard = nil
	k.mu.Unlock()
	// Two events and one interrupt, for the machine has not said yet that it is done.
	// When it has fetched both there is nothing to interrupt it for, but for the next.
	heard := func(want int, why string) {
		t.Helper()
		time.Sleep(5 * time.Millisecond)
		k.mu.Lock()
		if len(k.heard) != want {
			t.Errorf("%s: %d interrupts, not %d", why, len(k.heard), want)
		}
		k.mu.Unlock()
	}
	ring := func() {
		o.put(0, 0, 23<<10) // an order to do nothing
		set(usbBells, 0)
	}
	ring()
	heard(1, "the first event")
	set(0x1020, 3)
	ring()
	heard(1, "one more")
	seen += 2
	set(0x1038, events+16*seen|8)
	set(0x103c, 0)
	heard(1, "both fetched")
	ring()
	heard(2, "the next")
	ring()
	set(0x1038, events+16*(seen+1)|8)
	set(0x103c, 0)
	heard(3, "one is left")
	// Whoever rings can go on for a beat before it is interrupted.
	seen += 2
	set(0x1038, events+16*seen|8)
	set(0x103c, 0)
	k.mu.Lock()
	k.heard = nil
	k.mu.Unlock()
	for i := range 20 {
		ring()
		back := time.Now()
		k.mu.Lock()
		early := len(k.heard) > i && time.Since(back) < usbBeat/2
		k.mu.Unlock()
		if early {
			t.Fatal("the interrupt is there before the bell has gone quiet")
		}
		heard(i+1, "a beat later")
		seen++
		set(0x1038, events+16*seen|8)
		set(0x103c, 0)
	}
	// An end that was stopped stays so until its bell rings, whatever happens at the device.
	// Ours went on by itself with each key, while the driver took down what it had stopped.
	const keys, pressed = 0x18000, 0x19000
	m.store(0, in+4, 4, 1<<3|1)
	m.store(0, in+0x80+4, 4, 8<<16|7<<3)
	m.store(0, in+0x80+8, 8, keys|1)
	order(in, configure<<10|slot<<24)
	r := *a
	r.at, r.n = keys, 0
	state := func() uint64 { return m.load(0, own+3*32, 4) & 7 }
	press := func(code byte) { m.Keyboard.Key(code, true); m.Keyboard.Key(code, false) }
	r.put(pressed, 8, anOrder<<10|1<<5)
	set(usbBells+4*uint64(slot), 3)
	press(4)
	if _, status, c := next(); status>>24 != wentWell || c>>16 != slot<<8|3 {
		t.Fatalf("a key: %#x %#x", status, c)
	}
	for range 3 { // down was fetched; up, and what else there is
		r.put(pressed, 8, anOrder<<10|1<<5)
	}
	set(usbBells+4*uint64(slot), 3)
	next()
	o.put(0, 0, stopEnd<<10|slot<<24|3<<16)
	set(usbBells, 0)
	if _, status, _ := next(); status>>24 != wasStop {
		t.Fatalf("what waits when it is stopped: %#x", status)
	}
	if _, status, c := next(); status>>24 != wentWell || c>>10&63 != saidCommand || state() != 3 {
		t.Fatalf("stopped: %#x %#x, state %d", status, c, state())
	}
	before := seen
	press(5)
	time.Sleep(30 * time.Millisecond)
	if state() != 3 || m.load(0, events+16*before+12, 4)&1 == 1 {
		t.Fatalf("a stopped end went on by itself, state %d", state())
	}
	set(usbBells+4*uint64(slot), 3)
	if _, status, c := next(); status>>24 != wentWell || c>>16 != slot<<8|3 || state() != 1 {
		t.Fatalf("after its bell: %#x %#x, state %d", status, c, state())
	}
	next() // the key let go
	// It sleeps, somebody touches it, it wakes up, and nothing is lost. Before the machine
	// wants to hear of that it goes on sleeping.
	stands := func() uint64 { return m.load(0, usbPlace+0x440, 4) >> 5 & 15 }
	told := func(want uint64, why string) {
		t.Helper()
		if p, _, c := next(); c>>10&63 != saidSocket || p>>24 != 1 || stands() != want || m.load(0, usbPlace+0x440, 4)&hasMoved == 0 {
			t.Fatalf("%s: %#x %#x, stands at %d", why, p, c, stands())
		}
		set(0x440, 1<<9|hasMoved)
	}
	order(0, stopEnd<<10|slot<<24|3<<16)
	set(0x440, 1<<9|1<<16|asleep<<5)
	press(6)
	time.Sleep(20 * time.Millisecond)
	if stands() != asleep {
		t.Fatalf("it woke up although nobody wanted that: %d", stands())
	}
	m.Keyboard.control([8]byte{0, 3, 1}, nil)
	if b, _ := m.Keyboard.control([8]byte{0x80, 0, 0, 0, 0, 0, 2}, nil); len(b) != 2 || b[0] != 3 {
		t.Errorf("its state: %x", b)
	}
	press(7)
	told(wakes, "touched")
	set(0x440, 1<<9|1<<16)
	told(0, "awake")
	for range 4 {
		r.put(pressed, 8, anOrder<<10|1<<5)
	}
	set(usbBells+4*uint64(slot), 3)
	for range 4 { // two keys, down and up
		if _, status, c := next(); status>>24 != wentWell || c>>16 != slot<<8|3 {
			t.Fatalf("what happened while it slept: %#x %#x", status, c)
		}
	}
	if state() != 1 || m.load(0, pressed+2, 1) != 0 {
		t.Errorf("after it woke up: state %d", state())
	}
	if l := m.USB(); len(l) < 5 {
		t.Errorf("it says little about itself: %q", l)
	}
}

func TestDisk(t *testing.T) {
	m, k, d := newPC(t)
	const asks, answers, asks1, answers1, buffer, list = 0x20000, 0x21000, 0x22000, 0x23000, 0x30000, 0x24000
	set := func(at uint64, v uint64, size int) { m.store(0, diskPlace+at, size, v) }
	set(0x24, 15|15<<16, 4)
	set(0x28, asks, 8)
	set(0x30, answers, 8)
	set(0x14, 6<<16|4<<20|1, 4)
	if m.load(0, diskPlace+0x1c, 4) != 1 {
		t.Fatal("it does not begin")
	}
	place := map[int][2]uint64{0: {asks, answers}, 1: {asks1, answers1}}
	n := map[int]uint64{}
	do := func(q int, words ...uint64) uint32 {
		t.Helper()
		i := n[q]
		n[q]++
		for w := range uint64(16) {
			v := uint64(0)
			if w < uint64(len(words)) {
				v = words[w]
			}
			m.store(0, place[q][0]+64*i+4*w, 4, v)
		}
		set(0x1000+8*uint64(q), i+1, 4)
		at := place[q][1] + 16*i + 12
		for end := time.Now().Add(3 * time.Second); m.load(0, at, 4)>>16&1 == 0; time.Sleep(time.Millisecond) {
			if time.Now().After(end) {
				t.Fatal("no answer")
			}
		}
		set(0x1004+8*uint64(q), i+1, 4)
		return uint32(m.load(0, at, 4) >> 17)
	}
	if s := do(0, 6, 0, 0, 0, 0, 0, buffer, 0, 0, 0, 1); s != 0 || !bytes.Contains(k.At(buffer, 4096), []byte("fridolin")) {
		t.Fatalf("who are you: %#x", s)
	}
	if s := do(0, 5, 0, 0, 0, 0, 0, answers1, 0, 0, 0, 1|15<<16, 1); s != 0 {
		t.Fatalf("a queue for answers: %#x", s)
	}
	if s := do(0, 1, 0, 0, 0, 0, 0, asks1, 0, 0, 0, 1|15<<16, 1|1<<16); s != 0 {
		t.Fatalf("a queue: %#x", s)
	}
	block := d.Size() / int64(m.load(0, buffer, 0+8)|1) // only so that it is used
	_ = block
	// 12 KB, whose pages do not lie one after the other.
	want := content(3 * 4096)
	for i, p := range []uint64{buffer, buffer + 0x5000, buffer + 0x2000} {
		copy(k.At(p, 4096), want[4096*i:])
		if i > 0 {
			m.store(0, list+8*uint64(i-1), 8, p)
		}
	}
	blocks := uint64(3 * 4096 / diskBlock)
	if s := do(1, 1, 1, 0, 0, 0, 0, buffer, 0, list, 0, 4, 0, blocks-1); s != 0 || !bytes.Equal(d.b[4*diskBlock:][:len(want)], want) {
		t.Errorf("writing: %#x", s)
	}
	if s := do(1, 2, 1, 0, 0, 0, 0, buffer+0x8000, 0, 0, 0, 4, 0, 4096/diskBlock-1); s != 0 || !bytes.Equal(k.At(buffer+0x8000, 4096), want[:4096]) {
		t.Errorf("reading: %#x", s)
	}
	if s := do(1, 2, 1, 0, 0, 0, 0, buffer, 0, 0, 0, uint64(len(d.b)/diskBlock), 0, 0); s&0xff != badRange {
		t.Errorf("behind the end: %#x", s)
	}
	if s := do(1, 2, 1, 0, 0, 0, 0, 1<<40&0xffff_ffff, 1<<8, 0, 0, 0, 0, 0); s == 0 {
		t.Error("into memory that is not there")
	}
}

// The network card, in the way of drivers: they look at the cable again and again, and
// only when it was really gone may there be word of that.
func TestCard(t *testing.T) {
	m, _, _ := newPC(t)
	set := func(at uint64, v uint64) { m.store(0, cardPlace+at, 4, v) }
	get := func(at uint64) uint64 { return m.load(0, cardPlace+at, 4) }
	set(cardControl, 1<<26) // anew
	if get(cardStatus)&2 == 0 {
		t.Fatal("no cable")
	}
	get(cardCauses)
	for range 3 {
		set(cardControl, get(cardControl)|1<<6)
		if x := get(cardCauses); x&causeLink != 0 {
			t.Fatalf("something is said to have happened to the cable: %#x", x)
		}
	}
	set(0x20, 1<<26|1<<21|0x1340) // now it finds out anew who is at the other end
	if x := get(cardCauses); x&causeLink == 0 {
		t.Fatalf("no word of the cable: %#x", x)
	}
	// Who looks without an interrupt neither takes something away nor masks the card. With one,
	// it is answered. (Intel's data sheet, 10.2.4.1)
	set(cardAuto, 1<<2|1<<7)
	set(0x18, 1<<27)
	set(cardMask, 1<<7)
	set(cardCause, 1<<2)
	if a, b, mask := get(cardCauses), get(cardCauses), get(cardMask); a != 1<<2|causeOther || b != a || mask != 1<<7 {
		t.Fatalf("a look without an interrupt: %#x, then %#x, mask %#x", a, b, mask)
	}
	set(cardCause, 1<<7)
	if a, b, mask := get(cardCauses), get(cardCauses), get(cardMask); a != causeAny|1<<7|1<<2|causeOther || b != 0 || mask != 0 {
		t.Fatalf("a look with one: %#x, then %#x, mask %#x", a, b, mask)
	}
	set(0x18, 0)
	const in, buffer = 0x10000, 0x20000
	m.store(0, in, 8, buffer)
	set(cardIn, in)
	set(cardIn+8, 128)
	set(cardIn+0x18, 7)
	set(cardReceive, 2)
	if !m.Card.Receive(content(1000)) || !bytes.Equal(m.At(buffer, 1000), content(1000)) || m.load(0, in+8, 2) != 1000 {
		t.Fatal("a packet did not arrive")
	}
	if n, b := get(0x4074), get(0x4088); n != 1 || b != 1000 || get(0x4074) != 0 {
		t.Fatalf("counted %d packets and %d bytes", n, b)
	}
	// It has room for eight. When half of it is used up, and when nothing is left, the driver
	// has to hear of it: one that has no room any more will hear nothing else.
	for i := range 8 {
		m.store(0, in+16*uint64(i), 8, buffer)
	}
	get(cardCauses)
	for i := range 6 {
		m.Card.Receive(content(100))
		if x := get(cardCauses); x&causeCame == 0 || (x&causeFew != 0) != (i == 1) {
			t.Fatalf("frame %d: %#x", i, x)
		}
	}
	if m.Card.Receive(content(100)) {
		t.Fatal("a frame came where there is no room")
	}
	if x := get(cardCauses); x&(causeFew|causeLost|causeOther|causeCame) != causeFew|causeLost|causeOther || get(0x4010) != 1 || get(0x40a0) != 1 {
		t.Fatalf("no word of a lost frame: %#x", x)
	}
}

// Instructions that touch a device, as compilers write them.
func TestInstructions(t *testing.T) {
	const flags = flagC | flagZ | flagS | flagO
	type regs map[int]uint64
	for _, c := range []struct {
		name   string
		code   string
		device uint64 // what is there before
		regs   regs   // before; rbx (3) is the device
		want   uint64 // there afterwards
		after  regs
		flags  uint64
	}{
		{"mov eax,[rbx]", "\x8b\x03", 0x1122334455667788, regs{0: ^uint64(0)}, 0x1122334455667788, regs{0: 0x55667788}, 0},
		{"mov rax,[rbx]", "\x48\x8b\x03", 0x1122334455667788, nil, 0x1122334455667788, regs{0: 0x1122334455667788}, 0},
		{"mov ax,[rbx]", "\x66\x8b\x03", 0x7788, regs{0: 0xffff_ffff}, 0x7788, regs{0: 0xffff_7788}, 0},
		{"mov ah,[rbx]", "\x8a\x23", 0x99, regs{0: 0x1111}, 0x99, regs{0: 0x9911}, 0},
		{"mov sil,[rbx]", "\x40\x8a\x33", 0x99, regs{6: 0x1111}, 0x99, regs{6: 0x1199}, 0},
		{"mov [rbx],ecx", "\x89\x0b", ^uint64(0), regs{1: 0x12345678}, 0xffffffff_12345678, nil, 0},
		{"mov [rbx+rcx*4-8],r9d", "\x44\x89\x4c\x8b\xf8", 0, regs{1: 2, 9: 7}, 7, nil, 0},
		{"mov dword [rbx],imm", "\xc7\x03\x01\x02\x03\x04", 0, nil, 0x04030201, nil, 0},
		{"mov qword [rbx],-1", "\x48\xc7\x03\xff\xff\xff\xff", 0, nil, ^uint64(0), nil, 0},
		{"movzx eax,byte [rbx]", "\x0f\xb6\x03", 0xf1f2, regs{0: ^uint64(0)}, 0xf1f2, regs{0: 0xf2}, 0},
		{"movsx rax,word [rbx]", "\x48\x0f\xbf\x03", 0x8001, nil, 0x8001, regs{0: 0xffffffff_ffff8001}, 0},
		{"movsxd rax,dword [rbx]", "\x48\x63\x03", 0x80000001, nil, 0x80000001, regs{0: 0xffffffff_80000001}, 0},
		{"or dword [rbx],8", "\x83\x0b\x08", 0x11, nil, 0x19, nil, 0},
		{"and dword [rbx],~1", "\x83\x23\xfe", 1, nil, 0, nil, flagZ},
		{"add [rbx],eax", "\x01\x03", 0xffff_ffff, regs{0: 1}, 0, nil, flagC | flagZ},
		{"sub ecx,[rbx]", "\x2b\x0b", 2, regs{1: 1}, 2, regs{1: 0xffff_ffff}, flagC | flagS},
		{"cmp dword [rbx],5", "\x83\x3b\x05", 5, nil, 5, nil, flagZ},
		{"test byte [rbx],80h", "\xf6\x03\x80", 0x80, nil, 0x80, nil, flagS},
		{"test [rbx],ecx", "\x85\x0b", 6, regs{1: 1}, 6, nil, flagZ},
		{"xchg [rbx],eax", "\x87\x03", 5, regs{0: 9}, 9, regs{0: 5}, 0},
		{"lock cmpxchg [rbx],ecx", "\xf0\x0f\xb1\x0b", 5, regs{0: 5, 1: 9}, 9, nil, flagZ},
		{"the same, others there", "\xf0\x0f\xb1\x0b", 6, regs{0: 5, 1: 9}, 6, regs{0: 6}, flagC | flagS},
		{"lock xadd [rbx],ecx", "\xf0\x0f\xc1\x0b", 5, regs{1: 9}, 14, regs{1: 5}, 0},
		{"lock bts dword [rbx],3", "\xf0\x0f\xba\x2b\x03", 0, nil, 8, nil, 0},
		{"btr dword [rbx],3", "\x0f\xba\x33\x03", 8, nil, 0, nil, flagC},
		{"inc dword [rbx]", "\xff\x03", 1, nil, 2, nil, 0},
		{"not dword [rbx]", "\xf7\x13", 0, nil, 0xffff_ffff, nil, 0},
		{"stosd", "\xab", 0, regs{0: 7, 7: 0xd000_0000}, 7, regs{7: 0xd000_0004}, 0},
		{"rep stosb", "\xf3\xaa", 0, regs{0: 7, 1: 3, 7: 0xd000_0000}, 0x070707, regs{1: 0, 7: 0xd000_0003}, 0},
		{"rep movsd", "\xf3\xa5", 0x2_00000001, regs{1: 2, 6: 0xd000_0000, 7: 0x8000}, 0x2_00000001, regs{1: 0, 6: 0xd000_0008, 7: 0x8008}, 0},
	} {
		m, k, _ := newPC(t)
		var there uint64
		m.memory.change(0, false, region{from: 0xd000_0000, size: 8,
			get: func(at uint64, size int) uint64 { return part(there, at, size) },
			set: func(at uint64, size int, v uint64) { there = mix(there, v, at, size) }})
		// Tables that show everything where it is.
		put(k.At(0x1000, 8), 8, 0x2003)
		for i := range uint64(4) {
			put(k.At(0x2000+8*i, 8), 8, i<<30|0x83)
		}
		var r Registers
		r[atWhy], r[atA] = WhyTouched, 0xd000_0000
		r[atCR0], r[atCR3], r[atCR4], r[atEFER], r[atKind] = 0x8000_0001, 0x1000, 0x20, 0x500, 0xa9b
		r[atIP], r[atFlags] = 0x4ffe, 2 // the instruction lies on two pages
		copy(k.At(0x4ffe, 15), c.code)
		r[atRegs+3] = 0xd000_0000
		for n, v := range c.regs {
			r[atRegs+n] = v
		}
		before := r
		there = c.device
		if !m.Handle(&r) {
			t.Errorf("%s: not known", c.name)
			continue
		}
		if there != c.want || r[atIP] != 0x4ffe+uint64(len(c.code)) {
			t.Errorf("%s: %#x is there instead of %#x, next is %#x", c.name, there, c.want, r[atIP])
		}
		if r[atFlags]&flags != c.flags {
			t.Errorf("%s: flags %#x instead of %#x", c.name, r[atFlags]&flags, c.flags)
		}
		for n := range 16 {
			want, ok := c.after[n]
			if !ok {
				want = before[atRegs+n]
			}
			if r[atRegs+n] != want {
				t.Errorf("%s: register %d is %#x instead of %#x", c.name, n, r[atRegs+n], want)
			}
		}
	}
}

// While the screen's memory is off for a moment, whoever draws there draws nowhere.
func TestWide(t *testing.T) {
	for _, code := range []string{"\x0f\x29\x41\xf0", "\x66\x0f\xe7\x03", "\xf3\x0f\x7f\x44\x8b\x10", "\xc5\xfd\x7f\x03", "\xc4\xc1\x7d\x7f\x03", "\x62\xf1\x7d\x48\x7f\x03"} {
		for _, on := range []bool{false, true} {
			m, k, _ := newPC(t)
			put(k.At(0x1000, 8), 8, 0x2003)
			for i := range uint64(4) {
				put(k.At(0x2000+8*i, 8), 8, i<<30|0x83)
			}
			if on {
				m.store(0, ecamPlace+1<<15+0x10, 4, 0xd000_0000)
				m.store(0, ecamPlace+1<<15+4, 2, commandMemory)
			}
			var r Registers
			r[atWhy], r[atA], r[atIP] = WhyTouched, 0xd000_0000, 0x4000
			r[atCR0], r[atCR3], r[atCR4], r[atEFER], r[atKind] = 0x8000_0001, 0x1000, 0x20, 0x500, 0xa9b
			copy(k.At(0x4000, 15), code)
			want := uint64(0x4000 + len(code))
			if on {
				want = 0x4000 // again
			}
			if !m.Handle(&r) || r[atIP] != want {
				t.Errorf("% x, %v: %#x, not %#x", code, on, r[atIP], want)
			}
		}
	}
}

// Whatever a machine writes into its devices and into the memory they look at, we go
// on, and it reaches nothing but its own.
// The battery's messages are as long as its description says, and it can be plugged in
// while the machine runs.
func TestBattery(t *testing.T) {
	m, _, _ := newPC(t)
	m.store(0, usbPlace+0x40, 4, usbRuns)
	if m.load(0, usbPlace+0x480, 4)&inUse != 0 {
		t.Error("it is there already")
	}
	m.Battery(40)
	if s := m.load(0, usbPlace+0x480, 4); s&(inUse|hasChanged) != inUse|hasChanged {
		t.Errorf("nobody can see it: %#x", s)
	}
	m.Battery(3)
	b := m.usb.in[usbSpare].(*Battery)
	long := map[[2]byte]uint32{} // input or feature, number: bits
	var size, count uint32
	var number byte
	deep := 0
	for r := batteryReport; len(r) > 0; {
		n := int([]byte{0, 1, 2, 4}[r[0]&3])
		v := uint32(0)
		for i := range n {
			v |= uint32(r[1+i]) << (8 * i)
		}
		switch r[0] &^ 3 {
		case 0x74:
			size = v
		case 0x94:
			count = v
		case 0x84:
			number = byte(v)
		case 0x80:
			long[[2]byte{1, number}] += size * count
		case 0xb0:
			long[[2]byte{3, number}] += size * count
		case 0xa0:
			deep++
		case 0xc0:
			deep--
		}
		r = r[1+n:]
	}
	if deep != 0 || len(long) != 3 {
		t.Errorf("%d open, %v", deep, long)
	}
	for w, bits := range long {
		got, ok := b.control([8]byte{0xa1, 1, w[1], w[0], 0, 0, 64}, nil)
		if !ok || uint32(len(got)) != 1+bits/8 || got[0] != w[1] {
			t.Errorf("%v: %d bits, % x", w, bits, got)
		}
	}
	p := make([]byte, 8)
	if n, ok := b.in(3, [][]byte{p}); !ok || n != 5 || p[2] != 40 || p[1] != 0x42 {
		t.Errorf("%d % x", n, p)
	}
	if n, _ := b.in(3, [][]byte{p}); n != 5 || p[2] != 3 || p[1] != 0xd2 {
		t.Errorf("%d % x", n, p)
	}
	m.Reset()
	if m.usb.sockets[usbSpare]&inUse != 0 || m.usb.in[usbSpare] != nil { // its registers are not in their place yet
		t.Error("it is still there after a restart")
	}
}

func TestHostile(t *testing.T) {
	r := rand.New(rand.NewSource(3))
	end := time.Now().Add(4 * time.Second)
	for time.Now().Before(end) {
		m, k, _ := newPC(t)
		r.Read(k.memory[:1<<20])
		some := func() uint64 {
			switch r.Intn(5) {
			case 0:
				return uint64(r.Intn(0x100000)) &^ 0x3f
			case 1:
				return uint64(r.Intn(64))
			case 2:
				return uint64(len(k.memory)-r.Intn(100)) &^ 3
			case 3:
				return ^uint64(0) >> r.Intn(64)
			}
			return r.Uint64()
		}
		for range 3000 {
			size := []int{1, 2, 4, 4, 4, 8}[r.Intn(6)]
			place := []uint64{usbPlace, diskPlace, cardPlace, ecamPlace, lineChip}[r.Intn(5)]
			at := uint64(r.Intn(0x4000)) &^ uint64(size-1)
			switch r.Intn(4) {
			case 0:
				at &= 0x1f0
			case 1:
				if place == usbPlace {
					at = []uint64{0x40, 0x58, 0x5c, 0x70, 0x74, 0x1028, 0x1030, 0x1034, 0x1038, 0x2000, 0x2004, 0x2008}[r.Intn(12)]
				}
			}
			if place == ecamPlace {
				at = uint64(r.Intn(6))<<15 | at&0xff
			}
			if r.Intn(3) == 0 {
				m.load(0, place+at, size)
			} else {
				m.store(0, place+at, size, some())
			}
			if p := uint64(r.Intn(0x10000)); m.ports.find(p) != nil {
				var x Registers
				x[atWhy], x[atWhat], x[atA], x[atRegs] = WhyPort, p, uint64([]int{0x10, 0x20, 0x40}[r.Intn(3)]|r.Intn(2)), some()
				m.Handle(&x)
			}
		}
		m.Card.Receive(content(r.Intn(3000)))
		m.Keyboard.Key(4, true)
		m.Pointer.Move(5, 5, 1, 0)
		m.Battery(byte(r.Intn(101)))
		m.USB()
	}
}

// The clock with the battery: what Windows sets counts on, also after the next start.
func TestPowerButton(t *testing.T) {
	m, _, _ := newPC(t)
	b := &m.board
	is := func(what string, rings bool, status uint64) {
		t.Helper()
		if l, s := b.lines.level[powerLine], b.powerGet(0, 2); l != rings || s != status {
			t.Errorf("%s: it rings: %v, %#x", what, l, s)
		}
	}
	if m.PressPower() {
		t.Error("nobody listens yet")
	}
	is("before", false, 1<<8)
	b.powerSet(0, 2, 1<<8) // a system that starts forgets what was, and then listens
	b.powerSet(2, 2, 1<<8)
	is("listens", false, 0)
	if !m.PressPower() {
		t.Error("now somebody does")
	}
	is("pressed", true, 1<<8)
	b.powerSet(0, 2, 1<<8)
	is("heard", false, 0)
}

func TestClock(t *testing.T) {
	m, _, _ := newPC(t)
	at := time.Date(2027, 1, 31, 12, 0, 0, 0, time.UTC)
	saved := int64(-1)
	m.Clock, m.Shifted = func() int64 { return at.Unix() }, func(s int64) { saved = s }
	b := &m.board
	get := func(i uint64) uint64 { b.clockSet(0, 1, i); return b.clockGet(1, 1) }
	set := func(i, v uint64) { b.clockSet(0, 1, i); b.clockSet(1, 1, v) }
	is := func(what string, want ...uint64) {
		t.Helper()
		for i, r := range []uint64{0x32, 9, 8, 7, 4, 2, 0, 6} {
			if x := get(r); x != want[i] {
				t.Errorf("%s: register %#x is %#x, not %#x", what, r, x, want[i])
			}
		}
	}
	is("at first", 0x20, 0x27, 1, 0x31, 0x12, 0, 0, 1)
	set(0x0b, 0x82)
	at = at.Add(3 * time.Second)
	is("while it is held", 0x20, 0x27, 1, 0x31, 0x12, 0, 0, 1)
	set(0x0b, 2)
	is("only looked", 0x20, 0x27, 1, 0x31, 0x12, 0, 3, 1)
	if saved != -1 {
		t.Error("it has kept something")
	}
	// Month first: there is no 31 February on the way.
	set(0x0b, 0x82)
	for r, v := range map[uint64]uint64{8: 2, 7: 0x28, 4: 0x13, 2: 0x59, 0: 0x30} {
		set(r, v)
	}
	set(0x0b, 2)
	is("set", 0x20, 0x27, 2, 0x28, 0x13, 0x59, 0x30, 1)
	at = at.Add(time.Minute)
	is("a minute later", 0x20, 0x27, 2, 0x28, 0x14, 0, 0x30, 1)
	if want := int64(28*24*3600 + 2*3600 - 33); saved != want {
		t.Errorf("it is %d s ahead, not %d", saved, want)
	}
	// Without holding it, as numbers, with twelve hours.
	set(0x0b, plain)
	set(4, 0x80|11)
	is("eleven at night", 20, 27, 2, 28, 0x80|11, 0, 30, 1)
	set(4, 12)
	set(0x0b, hour24)
	is("midnight", 0x20, 0x27, 2, 0x28, 0, 0, 0x30, 1)
}
