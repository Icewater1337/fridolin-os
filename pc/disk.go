package pc

import (
	"encoding/binary"
	"fmt"
	"sync"
	"sync/atomic"
	"time"
)

// The disk, as the NVMe standard (1.4) describes one: the machine puts orders into
// queues in its memory and rings; the answers go into queues of their own, each with
// an interrupt of its own. The data goes from its memory to the file and back
// without a stop in between.

const (
	diskQueues  = 33 // the first is for administration
	diskEntries = 1024
	diskBlock   = 512
	diskMost    = 1 << 20 // bytes in one order
	diskAtOnce  = 64
)

type disk struct {
	f    *function
	m    *Machine
	s    Storage
	size uint64 // blocks

	mu      sync.Mutex
	mask    uint32
	config  uint32
	status  uint32
	sizes   uint32 // of the first two queues
	places  [2]uint64
	asks    [diskQueues]*askQueue
	answers [diskQueues]*answerQueue
	round   int // counts new starts: what belongs to an older one is forgotten
	events  []uint16
	cache   bool
	free    chan struct{} // places for orders under way

	reads, writes, readBytes, wroteBytes atomic.Uint64

	kinds [5]orders // as in kindNames
	under atomic.Int64
}

// orders is how long those of one kind have taken since somebody last asked.
type orders struct{ n, bytes, ns, longest atomic.Int64 }

var kindNames = [5]string{"reads", "writes", "writes to be safe at once", "to make all safe", "to forget"}

func (d *disk) took(kind int, bytes uint64, begin time.Time) {
	o, ns := &d.kinds[kind], int64(time.Since(begin))
	o.n.Add(1)
	o.bytes.Add(int64(bytes))
	o.ns.Add(ns)
	if ns > o.longest.Load() {
		o.longest.Store(ns)
	}
}

// Orders tells what its disk had to do since the last time.
func (m *Machine) Orders() string {
	s := fmt.Sprintf("disk: %d orders under way", m.disk.under.Load())
	for i := range m.disk.kinds {
		o := &m.disk.kinds[i]
		if n := o.n.Swap(0); n > 0 {
			s += fmt.Sprintf("; %d %s, %d KB, %.1f ms each, %.0f at most", n, kindNames[i], o.bytes.Swap(0)>>10, float64(o.ns.Swap(0))/1e6/float64(n), float64(o.longest.Swap(0))/1e6)
		}
	}
	return s
}

type askQueue struct {
	at     uint64
	size   uint32
	head   uint32
	tail   uint32
	answer uint16
	mu     sync.Mutex
}
type answerQueue struct {
	at        uint64
	size      uint32
	head      uint32
	tail      uint32
	phase     bool
	interrupt int // or -1
	mu        sync.Mutex
}
type order [64]byte

func (o *order) u32(n int) uint32 { return binary.LittleEndian.Uint32(o[4*n:]) }
func (o *order) u64(n int) uint64 { return binary.LittleEndian.Uint64(o[4*n:]) }

// What an answer says, besides that all is well.
const (
	badOrder  = 0x01
	badField  = 0x02
	badData   = 0x04
	stopped   = 0x07
	badSpace  = 0x0b
	badList   = 0x13
	badRange  = 0x80
	noQueue   = 0x101
	badSize   = 0x102
	badVector = 0x108
	readError = 0x281
	writeLost = 0x280
	noAnswer  = 0xffff
)

func (m *Machine) addDisk(s Storage) {
	d := &disk{m: m, s: s, size: uint64(s.Size()) / diskBlock, cache: true, free: make(chan struct{}, diskAtOnce)}
	m.disk = d
	d.f = m.addFunction(2<<3, 0x1b36, 0x0010, 0x010802, 0x1af4, 0x1100)
	d.f.space[8] = 2
	d.f.withBar(0, bar{size: 0x4000, get: d.get, set: d.set})
	d.f.withMSIX(diskQueues, 0, 0x2000)
	d.f.onReset = d.reset
}
func (d *disk) reset() {
	d.mu.Lock()
	d.config, d.status, d.mask = 0, 0, 0
	d.stop()
	d.mu.Unlock()
}

// stop forgets all queues. What is under way ends unheard.
func (d *disk) stop() {
	d.round++
	d.asks, d.answers, d.events = [diskQueues]*askQueue{}, [diskQueues]*answerQueue{}, nil
}
func (d *disk) get(at uint64, size int) uint64 {
	d.mu.Lock()
	defer d.mu.Unlock()
	var w uint64
	switch at &^ 7 {
	case 0:
		// Queues of 1024 in one piece, 10 seconds to begin, one set of orders.
		w = (diskEntries - 1) | 1<<16 | 20<<24 | 1<<37
	case 8:
		w = 0x0001_0400 | uint64(d.mask)<<32
	case 0x10:
		w = uint64(d.mask) | uint64(d.config)<<32
	case 0x18:
		w = uint64(d.status) << 32
	case 0x20:
		w = uint64(d.sizes) << 32
	case 0x28, 0x30:
		w = d.places[at>>3-5]
	}
	return part(w, at&7, size)
}
func (d *disk) set(at uint64, size int, v uint64) {
	if at >= 0x1000 {
		d.ring(int(at-0x1000)/4, uint32(v))
		return
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	switch at {
	case 0x0c:
		d.mask |= uint32(v)
	case 0x10:
		d.mask &^= uint32(v)
	case 0x14:
		was := d.config
		d.config = uint32(v)
		switch {
		case was&1 == 0 && v&1 != 0:
			d.begin()
		case was&1 != 0 && v&1 == 0:
			d.stop()
			d.status = 0
		}
		if v>>14&3 != 0 && was>>14&3 == 0 {
			d.s.Flush()
			d.status = d.status&^0xc | 8 // nothing more will be lost
		}
	case 0x24:
		d.sizes = uint32(v)
	case 0x28, 0x30:
		if size == 8 {
			d.places[at>>3-5] = v &^ 0xfff
			return
		}
		fallthrough
	case 0x2c, 0x34:
		p := &d.places[at>>3-5]
		*p = mix(*p, v, at&7, size) &^ 0xfff
	}
}
func (d *disk) begin() {
	asks, answers := d.sizes&0xfff+1, d.sizes>>16&0xfff+1
	if d.config>>7&15 != 0 || d.m.At(d.places[0], 64*uint64(asks)) == nil || d.m.At(d.places[1], 16*uint64(answers)) == nil {
		d.status = 2 // that cannot be
		return
	}
	d.asks[0] = &askQueue{at: d.places[0], size: asks}
	d.answers[0] = &answerQueue{at: d.places[1], size: answers, phase: true}
	d.status = 1
}

// ring: somebody has put something in, or taken something out.
func (d *disk) ring(n int, v uint32) {
	q := n / 2
	if q >= diskQueues {
		return
	}
	d.mu.Lock()
	ask, answer, round := d.asks[q], d.answers[q], d.round
	d.mu.Unlock()
	if n&1 == 1 {
		if answer != nil && v < answer.size {
			answer.mu.Lock()
			answer.head = v
			answer.mu.Unlock()
		}
		return
	}
	if ask == nil || v >= ask.size {
		return
	}
	ask.mu.Lock()
	defer ask.mu.Unlock()
	ask.tail = v
	for ask.head != ask.tail {
		b := d.m.At(ask.at+64*uint64(ask.head), 64)
		if b == nil {
			return
		}
		var o order
		copy(o[:], b)
		ask.head = (ask.head + 1) % ask.size
		head := ask.head
		if q == 0 {
			result, status := d.administer(&o)
			if status != noAnswer {
				d.answer(round, q, int(ask.answer), head, &o, result, status)
			}
			continue
		}
		d.free <- struct{}{}
		go func() {
			d.under.Add(1)
			status := d.do(&o)
			d.under.Add(-1)
			<-d.free
			d.answer(round, q, int(ask.answer), head, &o, 0, status)
		}()
	}
}
func (d *disk) answer(round, from, to int, head uint32, o *order, result uint32, status uint16) {
	d.mu.Lock()
	q := d.answers[to]
	if round != d.round || q == nil {
		d.mu.Unlock()
		return
	}
	d.mu.Unlock()
	q.mu.Lock()
	b := d.m.At(q.at+16*uint64(q.tail), 16)
	if b == nil {
		q.mu.Unlock()
		return
	}
	last := uint32(binary.LittleEndian.Uint16(o[2:])) | uint32(status)<<17
	if q.phase {
		last |= 1 << 16
	}
	put(b[0:], 4, uint64(result))
	put(b[8:], 4, uint64(head)|uint64(from)<<16)
	put(b[12:], 4, uint64(last)) // this makes it count
	if q.tail++; q.tail == q.size {
		q.tail, q.phase = 0, !q.phase
	}
	n := q.interrupt
	q.mu.Unlock()
	if n >= 0 {
		d.f.interrupt(n)
	}
}

// memory of an order: its pages are named one by one, or in lists of names.
func (d *disk) memory(o *order, size uint64) ([][]byte, uint16) {
	if size == 0 {
		return nil, 0
	}
	if size > diskMost {
		return nil, badField
	}
	if o[1]>>6 != 0 {
		return nil, badField
	}
	first, second := o.u64(6), o.u64(8)
	var l [][]byte
	var from, long uint64
	add := func(at, n uint64) bool {
		if long > 0 && from+long == at {
			long += n
			return true
		}
		if long > 0 {
			b := d.m.At(from, long)
			if b == nil {
				return false
			}
			l = append(l, b)
		}
		from, long = at, n
		return true
	}
	n := min(size, 0x1000-first&0xfff)
	add(first, n)
	left := size - n
	switch {
	case left == 0:
	case left <= 0x1000:
		if second&0xfff != 0 || !add(second, left) {
			return nil, badList
		}
	default:
		list := second &^ 7
		for left > 0 {
			b := d.m.At(list, 8)
			if b == nil {
				return nil, badData
			}
			page := take(b, 8)
			if list&0xfff == 0xff8 && left > 0x1000 {
				list = page &^ 7
				if page&0xfff != 0 {
					return nil, badList
				}
				continue
			}
			n := min(left, 0x1000)
			if page&0xfff != 0 || !add(page, n) {
				return nil, badList
			}
			left -= n
			list += 8
		}
	}
	if !add(^uint64(0), 0) {
		return nil, badData
	}
	return l, 0
}

// do is one order of an ordinary queue.
func (d *disk) do(o *order) uint16 {
	const flush, write, read, zeros, manage = 0, 1, 2, 8, 9
	begin := time.Now()
	if o[0] == flush {
		if d.s.Flush() != nil {
			return writeLost
		}
		d.took(3, 0, begin)
		return 0
	}
	if o.u32(1) != 1 {
		return badSpace
	}
	from, blocks := o.u64(10), uint64(o.u32(12)&0xffff)+1
	inside := from <= d.size && blocks <= d.size-from
	switch o[0] {
	case read, write:
		if !inside {
			return badRange
		}
		l, bad := d.memory(o, blocks*diskBlock)
		if bad != 0 {
			return bad
		}
		if o[0] == read {
			if err := d.s.Read(l, int64(from*diskBlock)); err != nil {
				d.m.Log("disk: reading %d at %d: %v", blocks, from, err)
				return readError
			}
			d.reads.Add(1)
			d.readBytes.Add(blocks * diskBlock)
			d.took(0, blocks*diskBlock, begin)
			return 0
		}
		if err := d.s.Write(l, int64(from*diskBlock)); err != nil {
			d.m.Log("disk: writing %d at %d: %v", blocks, from, err)
			return writeLost
		}
		kind := 1
		if o.u32(12)>>30&1 != 0 {
			if kind = 2; d.s.Flush() != nil {
				return writeLost
			}
		}
		d.took(kind, blocks*diskBlock, begin)
		d.writes.Add(1)
		d.wroteBytes.Add(blocks * diskBlock)
	case zeros:
		if !inside {
			return badRange
		}
		if d.s.Forget(int64(from*diskBlock), int64(blocks*diskBlock)) != nil {
			return writeLost
		}
		d.took(4, blocks*diskBlock, begin)
	case manage:
		if o.u32(11)&4 == 0 {
			return 0 // only hints
		}
		n := uint64(o.u32(10)&0xff) + 1
		l, bad := d.memory(o, 16*n)
		if bad != 0 {
			return bad
		}
		var b []byte
		for _, p := range l {
			b = append(b, p...)
		}
		for ; len(b) >= 16; b = b[16:] {
			long, at := uint64(binary.LittleEndian.Uint32(b[4:])), binary.LittleEndian.Uint64(b[8:])
			if at > d.size || long > d.size-at {
				return badRange
			}
			if long > 0 && d.s.Forget(int64(at*diskBlock), int64(long*diskBlock)) != nil {
				return writeLost
			}
			d.took(4, long*diskBlock, begin)
		}
	default:
		return badOrder
	}
	return 0
}

// administer is one order of the first queue.
func (d *disk) administer(o *order) (uint32, uint16) {
	reply := func(b []byte, size uint64) (uint32, uint16) {
		size = min(size, uint64(len(b)))
		l, bad := d.memory(o, size)
		for _, p := range l {
			b = b[copy(p, b):]
		}
		return 0, bad
	}
	n, size := int(o.u32(10)&0xffff), o.u32(10)>>16+1
	switch o[0] {
	case 0x00, 0x04: // a queue is not needed any more
		d.mu.Lock()
		defer d.mu.Unlock()
		if n == 0 || n >= diskQueues {
			return 0, noQueue
		}
		if o[0] == 0 {
			d.asks[n] = nil
		} else {
			d.answers[n] = nil
		}
		return 0, 0
	case 0x01, 0x05: // a new one
		d.mu.Lock()
		defer d.mu.Unlock()
		at, flags := o.u64(6), o.u32(11)
		each := uint64(64)
		if o[0] == 5 {
			each = 16
		}
		switch {
		case n == 0 || n >= diskQueues:
			return 0, noQueue
		case size < 2 || size > diskEntries:
			return 0, badSize
		case flags&1 == 0 || at&0xfff != 0 || d.m.At(at, each*uint64(size)) == nil:
			return 0, badField
		}
		if o[0] == 5 {
			line := int(flags >> 16)
			if line >= diskQueues {
				return 0, badVector
			}
			if flags&2 == 0 {
				line = -1
			}
			d.answers[n] = &answerQueue{at: at, size: size, phase: true, interrupt: line}
			return 0, 0
		}
		to := flags >> 16
		if to == 0 || to >= diskQueues || d.answers[to] == nil {
			return 0, 0x100
		}
		d.asks[n] = &askQueue{at: at, size: size, answer: uint16(to)}
		return 0, 0
	case 0x06:
		return reply(d.about(o.u32(10)&0xff, o.u32(1)), 4096)
	case 0x02: // its diary: nothing to report
		b := make([]byte, 4096)
		if o.u32(10)&0xff == 2 {
			b[1], b[2], b[3], b[4] = 0x2c, 1, 100, 10 // 300 K, all spare blocks left
			for i, v := range []uint64{d.readBytes.Load() / 512000, d.wroteBytes.Load() / 512000, d.reads.Load(), d.writes.Load()} {
				binary.LittleEndian.PutUint64(b[32+16*i:], v)
			}
		}
		if o.u32(10)&0xff == 3 {
			b[0] = 1
			copy(b[8:], "1.0     ")
		}
		return reply(b, (uint64(o.u32(10)>>16)+uint64(o.u32(11)&0xffff)<<16+1)*4)
	case 0x09, 0x0a: // how it should behave, how it does
		set, v := o[0] == 9, o.u32(11)
		switch o.u32(10) & 0xff {
		case 7:
			return (diskQueues - 2) | (diskQueues-2)<<16, 0
		case 6:
			d.mu.Lock()
			defer d.mu.Unlock()
			if set {
				d.cache = v&1 != 0
			}
			if d.cache {
				return 1, 0
			}
			return 0, 0
		case 4:
			return 0x157, 0
		case 1, 2, 5, 8, 9, 10, 11:
			return 0, 0
		}
		return 0, badField
	case 0x0c: // "tell me if something happens": nothing ever does
		d.mu.Lock()
		defer d.mu.Unlock()
		if len(d.events) >= 4 {
			return 0, 0x105
		}
		d.events = append(d.events, 0)
		return 0, noAnswer
	case 0x08:
		return 1, 0 // too late to stop it
	}
	return 0, badOrder
}

// about is what it says about itself.
func (d *disk) about(what, space uint32) []byte {
	b := make([]byte, 4096)
	word := func(at int, v uint64, size int) {
		for i := range size {
			b[at+i] = byte(v >> (8 * i))
		}
	}
	switch what {
	case 0:
		if space != 1 {
			return b
		}
		for _, at := range []int{0, 8, 16} {
			word(at, d.size, 8)
		}
		b[24] = 1                 // blocks may be given back
		b[33] = 1 | 8             // and read as zeros then
		word(128, 9<<16, 4)       // 512 bytes
		copy(b[120:], "fridolin") // a number that is its own
	case 1:
		word(0, 0x1b36, 2)
		word(2, 0x1af4, 2)
		copy(b[4:], fmt.Sprintf("%-20s%-40s%-8s", cmpOr(d.m.Serial, "1"), "fridolin-os disk", "1.0"))
		b[77] = 8 // 1 MB in one order
		word(78, 1, 2)
		word(80, 0x0001_0400, 4)
		b[258], b[259], b[260] = 3, 3, 3
		b[262] = 0
		word(266, 0x157, 2)
		word(268, 0x175, 2)
		b[512], b[513] = 0x66, 0x44
		word(516, 1, 4)
		word(520, 4|8, 2) // giving back, writing zeros
		b[525] = 1        // it holds something back until it is told to flush
		copy(b[768:], "nqn.2026-12.os.fridolin:"+cmpOr(d.m.Serial, "1"))
		word(2048, 100, 2)
	case 2:
		if space < 1 {
			word(0, 1, 4)
		}
	case 3:
		if space == 1 {
			b[0], b[1] = 2, 8
			copy(b[4:], "fridolin")
		}
	}
	return b
}
