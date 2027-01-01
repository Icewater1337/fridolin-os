package pc

import (
	"encoding/binary"
	"fmt"
	"sync"
	"sync/atomic"
	"time"
)

// USB, as the xHCI standard (1.0) describes its controller: eight sockets, of which
// four have something in them. The machine writes orders into rings in its memory and
// rings; one of ours works them off, one after the other, and writes what happened
// into a ring of events.

const (
	usbSockets = 10 // the first five for USB 2, the others for USB 3, which stay empty
	usbSpare   = 4  // here something can be plugged in while the machine runs
	usbSlots   = 16
	usbOwn     = 0x40   // the controller's registers begin here
	usbTimes   = 0x1000 // the events
	usbBells   = 0x2000
	usbTable   = 0x3000
	usbLongest = 4096 // pieces of one order

	// On a real cable nothing takes less than one of its beats. Here all is done before the
	// processor that rang goes on, and an interrupt at once would find it in the middle of
	// what it does after ringing. Windows 11 26H2 then stood still now and then: its driver
	// stopped a device in the interrupt, and waited there for the work it had interrupted.
	usbBeat = 125 * time.Microsecond
)

// Kinds of entries in a ring.
const (
	anOrder    = 1
	aSetup     = 2
	aData      = 3
	aStatus    = 4
	aLink      = 6
	anEcho     = 7 // "event data"
	aNothing   = 8
	enableSlot = 9 + iota - 7
	disableSlot
	addressDevice
	configure
	evaluate
	resetEnd
	stopEnd
	moveEnd
	resetDevice
	noCommand = 23

	saidOrder   = 32
	saidCommand = 33
	saidSocket  = 34
)

// What an event says.
const (
	wentWell  = 1
	badMemory = 2
	badEntry  = 5
	refused   = 6 // "stall"
	noSlots   = 9
	noSlot    = 11
	noEnd     = 12
	wasShort  = 13
	badNumber = 17
	badState  = 19
	wasStop   = 26
)

// gadget is what sits in a socket.
type gadget interface {
	unplug()
	// control: a request of 8 bytes, with what comes along or with what goes back.
	control(q [8]byte, out []byte) (in []byte, ok bool)
	// The rest goes through "ends". in fills the memory and says with how much; less
	// than nothing: there is nothing yet. ok is false if it refuses.
	in(end int, p [][]byte) (n int, ok bool)
	out(end int, p [][]byte) (ok bool)
}

type usb struct {
	f    *function
	m    *Machine
	wake chan struct{}
	ring [usbSlots + 1]atomic.Uint32 // which ends have been rung for

	mu      sync.Mutex // the registers
	command uint32
	status  uint32
	notify  uint32
	config  uint32
	orders  uint64
	list    uint64 // the places of the slots
	sockets [usbSockets]uint32
	manage  uint32 // events: on, and whether there is something
	pause   uint32
	parts   uint32
	table   uint64
	read    uint64 // how far the machine has read them
	until   uint64 // and where the next one goes
	ringing int    // processors that ring at this moment
	quiet   time.Time
	later   bool // it will interrupt after that

	turn sync.Mutex // who holds this works, and only they use the rest

	commands usbRing
	events   struct {
		at, size, next uint64
		cycle          uint32
	}
	slots [usbSlots + 1]usbSlot
	in    [usbSockets]gadget
	stop  chan chan struct{}

	past struct { // what was rare, for somebody who looks for a mistake
		mu sync.Mutex
		l  [64]usbNote
		n  int
	}
}
type usbNote struct {
	when            time.Time
	what            byte // a command, or one of these
	slot, end, code int
	p               uint64
}

const (
	noteBegin   = 100
	noteSocket  = 101
	noteRefused = 102
	noteTouched = 103
)

type usbRing struct {
	at    uint64
	cycle uint32
}
type usbSlot struct {
	used   bool
	socket int // 0: nothing
	ends   [32]usbEnd
}
type usbEnd struct {
	state byte // 0 off, 1 runs, 2 refused, 3 stands
	kind  byte
	ring  usbRing
	setup [8]byte
	out   []byte
	reply []byte
	asked bool // the reply is there
}
type entry struct {
	at      uint64
	p       uint64
	status  uint32
	control uint32
}

func (e *entry) kind() uint32 { return e.control >> 10 & 63 }

func (m *Machine) addUSB() {
	x := &usb{m: m, wake: make(chan struct{}, 1), stop: make(chan chan struct{})}
	m.usb = x
	m.Keyboard, m.Pointer = &Keyboard{}, &Pointer{}
	m.Keyboard.news = func() { x.touched(0, &m.Keyboard.hand) }
	m.Pointer.news = func() { x.touched(1, &m.Pointer.hand) }
	x.in[0], x.in[1] = m.Keyboard, m.Pointer
	if m.Installer != nil {
		x.in[2] = newDrive(m, m.Installer)
	}
	if m.Extra != nil {
		x.in[3] = newDrive(m, m.Extra)
	}
	x.f = m.addFunction(3<<3, 0x1b36, 0x000d, 0x0c0330, 0x1af4, 0x1100)
	x.f.space[0x60] = 0x30 // USB 3.0
	x.f.capability = 0x70
	x.f.withBar(0, bar{size: 0x4000, get: x.get, set: x.set})
	x.f.withMSIX(1, 0, usbTable)
	x.f.onReset = func() {
		done := make(chan struct{})
		x.stop <- done
		<-done
	}
	go x.work()
}

// plug puts something into the spare socket. After the next start of the machine it is gone.
func (x *usb) plug(g gadget) {
	x.turn.Lock()
	x.mu.Lock()
	g.unplug()
	x.in[usbSpare] = g
	x.sockets[usbSpare] = hasPower | 7<<5 | inUse | hasChanged | highSpeed
	x.status |= usbSocket
	x.ring[0].Or(1 << (usbSpare + 1))
	x.mu.Unlock()
	x.turn.Unlock()
	x.wakeUp()
}

// touched: somebody has pressed a key, or moved the pointer.
func (x *usb) touched(socket int, h *hand) {
	x.mu.Lock()
	// Windows lets it sleep when nobody has used it for a while. Then it says first that it
	// has been touched, and what happened when the machine has woken it.
	if p := &x.sockets[socket]; *p>>5&15 == asleep && h.wakes.Load() {
		*p = *p&^(15<<5) | wakes<<5
		x.moved(socket)
		x.note(usbNote{what: noteTouched, slot: socket + 1})
	}
	x.mu.Unlock()
	for i := 1; i <= usbSlots; i++ {
		x.ring[i].Or(1) // that is no end: "look at those that wait"
	}
	x.wakeUp()
}

// moved: a socket has fallen asleep or woken up, and that is told. With x.mu held.
func (x *usb) moved(socket int) {
	x.sockets[socket] |= hasMoved
	x.status |= usbSocket
	x.ring[0].Or(1 << (socket + 1))
	x.wakeUp()
}
func (x *usb) wakeUp() {
	select {
	case x.wake <- struct{}{}:
	default:
	}
}

const (
	usbRuns    = 1
	usbReset   = 2
	usbTells   = 4
	usbHalted  = 1 << 0
	usbEvent   = 1 << 3
	usbSocket  = 1 << 4
	inUse      = 1 << 0
	isOn       = 1 << 1
	hasPower   = 1 << 9
	highSpeed  = 3 << 10
	hasChanged = 1 << 17
	wasReset   = 1 << 21
	hasMoved   = 1 << 22
	anyChange  = 0x7f << 17

	// How a socket stands, in 4 bits of its register.
	asleep = 3
	wakes  = 15
)

// begin is the state after switching on.
func (x *usb) begin() {
	x.mu.Lock()
	x.in[usbSpare] = nil
	x.command, x.status, x.notify, x.config, x.orders, x.list = 0, usbHalted, 0, 0, 0, 0
	x.manage, x.pause, x.parts, x.table, x.read, x.until = 0, 4000, 0, 0, 0, 0
	for i := range x.sockets {
		x.sockets[i] = hasPower | 5<<5
		if x.in[i] != nil {
			x.sockets[i] = hasPower | 7<<5 | inUse | hasChanged | highSpeed
		}
	}
	x.mu.Unlock()
	x.note(usbNote{what: noteBegin})
	x.commands = usbRing{}
	x.slots = [usbSlots + 1]usbSlot{}
	for i := range x.ring {
		x.ring[i].Store(0)
	}
	for _, g := range x.in {
		if g != nil {
			g.unplug()
		}
	}
}

func (x *usb) get(at uint64, size int) uint64 {
	x.mu.Lock()
	defer x.mu.Unlock()
	w := uint64(x.look(at&^7)) | uint64(x.look(at&^7+4))<<32
	return part(w, at&7, size)
}
func (x *usb) look(at uint64) uint32 {
	switch at {
	case 0x00:
		return usbOwn | 0x0100<<16
	case 0x04:
		return usbSlots | 1<<8 | usbSockets<<24
	case 0x08:
		return 0x0f
	case 0x10:
		return 1 | 0x20/4<<16
	case 0x14:
		return usbBells
	case 0x18:
		return usbTimes
	case 0x20:
		return 2 | 4<<8 | 2<<24 // the first sockets are USB 2.0
	case 0x24, 0x34:
		return 0x20425355
	case 0x28:
		return 1 | usbSockets/2<<8
	case 0x30:
		return 2 | 3<<24
	case 0x38:
		return 1 + usbSockets/2 | usbSockets/2<<8
	case usbOwn:
		return x.command
	case usbOwn + 4:
		return x.status
	case usbOwn + 8:
		return 1
	case usbOwn + 0x14:
		return x.notify
	case usbOwn + 0x18:
		if x.command&usbRuns != 0 {
			return 8
		}
		return 0
	case usbOwn + 0x30:
		return uint32(x.list)
	case usbOwn + 0x34:
		return uint32(x.list >> 32)
	case usbOwn + 0x38:
		return x.config
	case usbTimes:
		return uint32(x.m.frames() & 0x3fff)
	case usbTimes + 0x20:
		return x.manage
	case usbTimes + 0x24:
		return x.pause
	case usbTimes + 0x28:
		return x.parts
	case usbTimes + 0x30:
		return uint32(x.table)
	case usbTimes + 0x34:
		return uint32(x.table >> 32)
	case usbTimes + 0x38:
		return uint32(x.read)
	case usbTimes + 0x3c:
		return uint32(x.read >> 32)
	}
	if at >= usbOwn+0x400 && at < usbOwn+0x400+16*usbSockets && at&15 == 0 {
		return x.sockets[(at-usbOwn-0x400)/16]
	}
	return 0
}
func (x *usb) set(at uint64, size int, v uint64) {
	if size == 8 {
		x.set(at, 4, v&0xffff_ffff)
		x.set(at+4, 4, v>>32)
		return
	}
	if size != 4 || at&3 != 0 {
		return
	}
	if at >= usbBells && at < usbTable {
		if n := (at - usbBells) / 4; n <= usbSlots {
			bit := uint32(1) << (v & 31)
			if n == 0 {
				bit = 1
			} else if bit == 1 {
				return
			}
			x.ring[n].Or(bit)
			x.mu.Lock()
			x.ringing++
			x.mu.Unlock()
			x.now()
			x.mu.Lock()
			x.ringing--
			x.quiet = time.Now().Add(usbBeat)
			x.mu.Unlock()
			x.tell()
		}
		return
	}
	w := uint32(v)
	low := func(p *uint64, clear uint64) { *p = *p&^0xffff_ffff | v&^clear }
	high := func(p *uint64) { *p = *p&0xffff_ffff | v<<32 }
	x.mu.Lock()
	tell := false
	switch at {
	case usbOwn:
		x.command = w & (usbRuns | usbReset | usbTells | 8 | 1<<10)
		if w&usbRuns != 0 {
			x.status &^= usbHalted
		} else {
			x.status |= usbHalted
		}
		tell = true
		x.wakeUp()
	case usbOwn + 4:
		x.status &^= w & (usbEvent | usbSocket | 1<<2 | 1<<10)
	case usbOwn + 0x14:
		x.notify = w
	case usbOwn + 0x18:
		low(&x.orders, 0x30)
	case usbOwn + 0x1c:
		high(&x.orders)
		x.orders |= 0x10 // a new place
		x.wakeUp()
	case usbOwn + 0x30:
		low(&x.list, 0x3f)
	case usbOwn + 0x34:
		high(&x.list)
	case usbOwn + 0x38:
		x.config = w & 0xff
	case usbTimes + 0x20:
		x.manage = x.manage&^(w&1)&^2 | w&2
		tell = true
	case usbTimes + 0x24:
		x.pause = w
	case usbTimes + 0x28:
		x.parts = w & 0xffff
	case usbTimes + 0x30:
		low(&x.table, 0x3f)
	case usbTimes + 0x34:
		high(&x.table)
		x.table |= 1 // also this
		x.wakeUp()
	case usbTimes + 0x38:
		busy := x.read & 8
		if w&8 != 0 {
			busy = 0
		}
		low(&x.read, 8)
		x.read |= busy
	case usbTimes + 0x3c:
		high(&x.read)
		tell = true
	default:
		if at >= usbOwn+0x400 && at < usbOwn+0x400+16*usbSockets && at&15 == 0 {
			x.socket(int(at-usbOwn-0x400)/16, w)
		}
	}
	x.mu.Unlock()
	if tell {
		x.tell()
	}
}

// socket: the machine orders something from one of them.
func (x *usb) socket(n int, w uint32) {
	p := &x.sockets[n]
	*p &^= w & anyChange
	if w&isOn != 0 {
		*p &^= isOn
	}
	if w&(1<<4) != 0 && *p&inUse != 0 {
		*p = *p&^(15<<5) | isOn | wasReset
		x.status |= usbSocket
		x.ring[0].Or(1 << (n + 1)) // the event about it
		x.wakeUp()
	}
	if w&(1<<16) != 0 {
		was, is := *p>>5&15, w>>5&15
		*p = *p&^(15<<5) | is<<5
		if is == 0 && (was == asleep || was == wakes) {
			x.moved(n)
		}
	}
	x.note(usbNote{what: noteSocket, slot: n + 1, p: uint64(w)})
}

// ---- the one who works ----

func (x *usb) work() {
	for {
		select {
		case done := <-x.stop:
			x.turn.Lock()
			x.begin()
			x.turn.Unlock()
			close(done)
		case <-x.wake:
			x.turn.Lock()
			x.serveAll()
			x.turn.Unlock()
		}
	}
}

// now does what there is to do on the spot, if nobody is at it. The machine's processor
// waits for that long; asking again and again whether it is done would take it longer.
func (x *usb) now() {
	if x.turn.TryLock() {
		x.serveAll()
		x.turn.Unlock()
	} else {
		x.wakeUp()
	}
}
func (x *usb) serveAll() {
	x.mu.Lock()
	command, orders, table, parts := x.command, x.orders, x.table, x.parts
	x.orders &^= 0x10
	x.table &^= 1
	x.mu.Unlock()
	if command&usbReset != 0 {
		x.begin()
		return
	}
	if orders&0x10 != 0 {
		x.commands = usbRing{orders &^ 0x3f, uint32(orders & 1)}
	}
	if table&1 != 0 && parts > 0 {
		if b := x.m.At(table&^1, 16); b != nil {
			at, size := take(b, 8)&^0x3f, take(b[8:], 4)&0xffff
			if size >= 16 && x.m.At(at, 16*size) != nil {
				x.events.at, x.events.size, x.events.next, x.events.cycle = at, size, 0, 1
			}
		}
	}
	if command&usbRuns == 0 {
		return
	}
	rung := x.ring[0].Swap(0)
	for n := range usbSockets {
		if rung>>(n+1)&1 != 0 {
			x.say(uint64(n+1)<<24, wentWell<<24, saidSocket<<10)
		}
	}
	if rung&1 != 0 {
		x.obey()
	}
	for n := 1; n <= usbSlots; n++ {
		rung := x.ring[n].Swap(0)
		s := &x.slots[n]
		if rung == 0 || !s.used {
			continue
		}
		for e := 1; e < 32; e++ {
			// What was stopped goes on when its bell rings, not when a key is pressed.
			if rung>>e&1 != 0 || rung&1 != 0 && s.ends[e].kind == 7 && s.ends[e].state == 1 {
				x.serve(n, e)
			}
		}
	}
}

// say puts in an event.
func (x *usb) say(p uint64, status, control uint32) {
	v := &x.events
	b := x.m.At(v.at+16*v.next, 16)
	x.mu.Lock()
	read := x.read &^ 15
	x.mu.Unlock()
	next := (v.next + 1) % max(v.size, 1)
	if b == nil || v.size == 0 || v.at+16*next == read {
		x.m.Log("USB: no place for an event")
		return
	}
	x.mu.Lock()
	x.until = v.at + 16*next
	x.mu.Unlock()
	put(b, 8, p)
	put(b[8:], 4, uint64(status))
	put(b[12:], 4, uint64(control|v.cycle)) // this makes it count
	if v.next = next; next == 0 {
		v.cycle ^= 1
	}
	x.mu.Lock()
	x.status |= usbEvent
	x.manage |= 1
	x.mu.Unlock()
	x.tell()
}

// tell interrupts, if there is something that the machine has not heard of.
func (x *usb) tell() {
	x.mu.Lock()
	if x.read&^15 == x.until {
		x.manage &^= 1 // it has fetched all of them by itself
	}
	on := x.manage&3 == 3 && x.command&usbTells != 0 && x.read&8 == 0
	if wait := time.Until(x.quiet); on && (x.ringing > 0 || wait > 0) {
		on = false // whoever rings comes here again
		if x.ringing == 0 && !x.later {
			x.later = true
			time.AfterFunc(wait, func() {
				x.mu.Lock()
				x.later = false
				x.mu.Unlock()
				x.tell()
			})
		}
	}
	if on {
		x.manage &^= 1
		x.read |= 8
	}
	x.mu.Unlock()
	if on {
		x.f.interrupt(0)
	}
}

// next takes an entry out of a ring.
func (x *usb) next(r *usbRing) (e entry, ok bool) {
	for range 8 {
		b := x.m.At(r.at, 16)
		if b == nil {
			return e, false
		}
		e.control = uint32(take(b[12:], 4))
		if e.control&1 != r.cycle {
			return e, false
		}
		e.at, e.p, e.status = r.at, take(b, 8), uint32(take(b[8:], 4))
		if e.kind() != aLink {
			r.at += 16
			return e, true
		}
		r.at = e.p &^ 15
		if e.control&2 != 0 {
			r.cycle ^= 1
		}
	}
	return e, false
}

// place is where the machine wants to see the state of a slot, or of an end of it.
func (x *usb) place(slot, end int) []byte {
	x.mu.Lock()
	list := x.list
	x.mu.Unlock()
	b := x.m.At(list+8*uint64(slot), 8)
	if b == nil {
		return nil
	}
	return x.m.At(take(b, 8)&^0x3f+32*uint64(end), 32)
}
func (x *usb) show(slot, end int) {
	b := x.place(slot, end)
	if b == nil {
		return
	}
	e := &x.slots[slot].ends[end]
	put(b, 4, take(b, 4)&^7|uint64(e.state))
	put(b[8:], 8, e.ring.at|uint64(e.ring.cycle))
}
func (x *usb) showSlot(slot int, state, address uint32) {
	if b := x.place(slot, 0); b != nil {
		put(b[12:], 4, uint64(state<<27|address))
	}
}

// open begins to use an end as the machine describes it.
func (x *usb) open(slot, end int, from []byte) {
	b := x.place(slot, end)
	if b == nil {
		return
	}
	copy(b, from[:32])
	at := binary.LittleEndian.Uint64(b[8:])
	x.slots[slot].ends[end] = usbEnd{state: 1, kind: b[4] >> 3 & 7, ring: usbRing{at &^ 15, uint32(at & 1)}}
	x.show(slot, end)
}

// obey does all orders for the controller itself.
func (x *usb) obey() {
	for range 256 {
		e, ok := x.next(&x.commands)
		if !ok {
			return
		}
		slot, code := x.one(&e)
		x.note(usbNote{what: byte(e.kind()), slot: slot, end: int(e.control >> 16 & 31), code: code, p: e.p})
		x.say(e.at, uint32(code)<<24, saidCommand<<10|uint32(slot)<<24)
	}
	x.ring[0].Or(1)
	x.wakeUp()
}
func (x *usb) one(e *entry) (slot, code int) {
	slot = int(e.control >> 24)
	kind := e.kind()
	switch kind {
	case noCommand:
		return 0, wentWell
	case enableSlot:
		for i := 1; i <= usbSlots; i++ {
			if !x.slots[i].used {
				x.slots[i] = usbSlot{used: true}
				return i, wentWell
			}
		}
		return 0, noSlots
	}
	if slot < 1 || slot > usbSlots || !x.slots[slot].used {
		return slot, noSlot
	}
	s := &x.slots[slot]
	end := int(e.control >> 16 & 31)
	switch kind {
	case disableSlot:
		x.showSlot(slot, 0, 0)
		*s = usbSlot{}
		return slot, wentWell
	case resetDevice:
		for i := 2; i < 32; i++ {
			if s.ends[i].state != 0 {
				s.ends[i] = usbEnd{}
				x.show(slot, i)
			}
		}
		x.showSlot(slot, 1, 0)
		return slot, wentWell
	case resetEnd, stopEnd, moveEnd:
		if end == 0 || s.ends[end].state == 0 {
			return slot, noEnd
		}
		n := &s.ends[end]
		switch {
		case kind == resetEnd && n.state == 2:
			n.asked = false
		case kind == stopEnd && n.state == 1:
			// What waits there is told about.
			look := n.ring
			if t, ok := x.next(&look); ok && t.kind() != aNothing {
				x.say(t.at, t.status&0x1ffff|wasStop<<24, saidOrder<<10|uint32(end)<<16|uint32(slot)<<24)
			}
		case kind == moveEnd && n.state == 3:
			n.ring = usbRing{e.p &^ 15, uint32(e.p & 1)}
			n.asked = false
		default:
			return slot, badState
		}
		n.state = 3
		x.show(slot, end)
		return slot, wentWell
	}
	// The others come with a description.
	in := x.m.At(e.p&^15, 33*32)
	if kind == configure && e.control&(1<<9) != 0 {
		in = make([]byte, 33*32) // away with all of them
		in[0], in[1], in[2], in[3] = 0xfc, 0xff, 0xff, 0xff
	}
	own := x.place(slot, 0)
	if in == nil || own == nil {
		return slot, badMemory
	}
	in = append([]byte(nil), in...)
	drop, add := binary.LittleEndian.Uint32(in), binary.LittleEndian.Uint32(in[4:])
	switch kind {
	case addressDevice:
		socket := int(in[32+6])
		if add&3 != 3 || socket < 1 || socket > usbSockets || x.in[socket-1] == nil {
			return slot, badNumber
		}
		copy(own, in[32:64])
		s.socket = socket
		x.open(slot, 1, in[64:])
		if e.control&(1<<9) != 0 {
			x.showSlot(slot, 1, 0)
		} else {
			x.showSlot(slot, 2, uint32(slot))
		}
	case configure:
		if s.socket == 0 {
			return slot, badState
		}
		for i := 2; i < 32; i++ {
			if drop>>i&1 != 0 {
				s.ends[i] = usbEnd{}
				x.show(slot, i)
			}
			if add>>i&1 != 0 {
				x.open(slot, i, in[32+32*i:])
			}
		}
		most := uint32(1)
		for i := 2; i < 32; i++ {
			if s.ends[i].state != 0 {
				most = uint32(i)
			}
		}
		put(own, 4, take(own, 4)&^(31<<27)|uint64(most)<<27)
		if most > 1 {
			x.showSlot(slot, 3, uint32(slot))
		} else {
			x.showSlot(slot, 2, uint32(slot))
		}
	case evaluate:
		if add&2 != 0 {
			if b := x.place(slot, 1); b != nil {
				copy(b[6:8], in[64+6:])
			}
		}
	default:
		return slot, badEntry
	}
	return slot, wentWell
}

// serve does what waits at an end of a device.
func (x *usb) serve(slot, end int) {
	s := &x.slots[slot]
	e := &s.ends[end]
	if e.state == 0 || e.state == 2 || s.socket == 0 {
		return
	}
	if e.state == 3 {
		e.state = 1
		x.show(slot, end)
	}
	g := x.in[s.socket-1]
	var whole [8]entry
	for range 1024 {
		// An order is one entry, or several that hang together.
		r, l := e.ring, whole[:0]
		for {
			t, ok := x.next(&r)
			if !ok || len(l) == usbLongest {
				return // not complete yet
			}
			l = append(l, t)
			if t.control&(1<<4) == 0 {
				break
			}
		}
		n, code := x.order(g, e, end, l)
		if n < 0 {
			return // nothing yet
		}
		e.ring = r
		x.report(slot, end, e, l, n, code)
		if code != wentWell {
			x.note(usbNote{what: noteRefused, slot: slot, end: end, code: code, p: l[0].at})
			e.state = 2
			x.show(slot, end)
			return
		}
	}
	x.ring[slot].Or(1 << end)
	x.wakeUp()
}

// pieces is the memory of an order.
func (x *usb) pieces(l []entry) (p [][]byte, size int, ok bool) {
	for i := range l {
		t := &l[i]
		n := int(t.status & 0x1ffff)
		if k := t.kind(); k != anOrder && k != aData || n == 0 {
			continue
		}
		if t.control&(1<<6) != 0 { // the few bytes are in the entry itself
			p = append(p, binary.LittleEndian.AppendUint64(nil, t.p)[:min(n, 8)])
			size += min(n, 8)
			continue
		}
		b := x.m.At(t.p, uint64(n))
		if b == nil {
			return nil, 0, false
		}
		p, size = append(p, b), size+n
	}
	return p, size, true
}
func (x *usb) order(g gadget, e *usbEnd, end int, l []entry) (n, code int) {
	p, size, ok := x.pieces(l)
	if !ok {
		return 0, badMemory
	}
	first := &l[0]
	switch first.kind() {
	case aNothing, anEcho:
		return 0, wentWell
	case aSetup:
		binary.LittleEndian.PutUint64(e.setup[:], first.p)
		e.out, e.reply, e.asked = nil, nil, false
		return 8, wentWell
	case aData:
		if first.control&(1<<16) == 0 {
			if len(e.out)+size > 1<<16 {
				return 0, refused
			}
			for _, b := range p {
				e.out = append(e.out, b...)
			}
			return size, wentWell
		}
		if e.reply, ok = g.control(e.setup, nil); !ok {
			return 0, refused
		}
		e.asked = true
		for _, b := range p {
			c := copy(b, e.reply)
			n, e.reply = n+c, e.reply[c:]
		}
		return n, wentWell
	case aStatus:
		if !e.asked {
			if _, ok = g.control(e.setup, e.out); !ok {
				return 0, refused
			}
		}
		e.asked = false
		return 0, wentWell
	case anOrder:
		if end&1 == 1 {
			if n, ok = g.in(end/2, p); !ok {
				return 0, refused
			}
			return n, wentWell
		}
		if !g.out(end/2, p) {
			return 0, refused
		}
		return size, wentWell
	}
	return 0, badEntry
}

// report tells what became of an order, at those entries that want it told.
func (x *usb) report(slot, end int, e *usbEnd, l []entry, n, code int) {
	control := saidOrder<<10 | uint32(end)<<16 | uint32(slot)<<24
	short, told := false, false
	count := uint32(0) // since the last echo
	for i := range l {
		t := &l[i]
		want := int(t.status & 0x1ffff)
		wants := t.control&(1<<5) != 0
		if t.kind() == anEcho {
			if wants && !(told && code != wentWell) {
				c := code
				if code == wentWell && short {
					c = wasShort
				}
				x.say(t.p, count&0xff_ffff|uint32(c)<<24, control|4)
			}
			count = 0
			continue
		}
		done := 0
		switch t.kind() {
		case anOrder, aData:
			done = min(want, n)
			n -= done
			count += uint32(done)
		case aSetup:
			done = want
		}
		c := code
		if code == wentWell && done < want {
			short, c = true, wasShort
		}
		last := i == len(l)-1
		if told || !(wants || short && t.control&4 != 0 || code != wentWell && (n == 0 || last)) {
			continue
		}
		told = short || code != wentWell
		x.say(t.at, uint32(want-done)|uint32(c)<<24, control)
	}
}

func (x *usb) note(n usbNote) {
	n.when = time.Now()
	x.past.mu.Lock()
	x.past.l[x.past.n%len(x.past.l)] = n
	x.past.n++
	x.past.mu.Unlock()
}

// USB says how the controller stands and what was asked of it lately. When Windows stands
// still at one of its devices, this tells who waits for whom.
func (m *Machine) USB() (said []string) {
	x := m.usb
	say := func(f string, a ...any) { said = append(said, fmt.Sprintf(f, a...)) }
	free := false
	for i := 0; i < 50 && !free; i++ {
		if free = x.turn.TryLock(); !free {
			time.Sleep(time.Millisecond)
		}
	}
	x.mu.Lock()
	say("USB: command %#x, status %#x, events %#x, read %#x until %#x, %d ring, later %v, sockets %x",
		x.command, x.status, x.manage, x.read, x.until, x.ringing, x.later, x.sockets[:usbSpare+1])
	x.mu.Unlock()
	if !free {
		say("USB: it is at work, for longer than 50 ms")
	} else {
		for n := range x.slots {
			s := &x.slots[n]
			for e := range s.ends {
				if q := &s.ends[e]; q.state != 0 {
					look := q.ring
					t, waits := x.next(&look)
					say("USB: device %d in socket %d, end %d of kind %d, state %d, at %#x, waits %v %#x", n, s.socket, e, q.kind, q.state, q.ring.at, waits, t.control)
				}
			}
		}
		x.turn.Unlock()
	}
	x.past.mu.Lock()
	defer x.past.mu.Unlock()
	for i := max(0, x.past.n-len(x.past.l)); i < x.past.n; i++ {
		n := &x.past.l[i%len(x.past.l)]
		say("USB: %.3f s ago: %d, device %d, end %d, answer %d, %#x", time.Since(n.when).Seconds(), n.what, n.slot, n.end, n.code, n.p)
	}
	return said
}
