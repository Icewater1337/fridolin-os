package main

import (
	"bytes"
	"crypto/rand"
	"debug/elf"
	"encoding/binary"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
	"unsafe"
)

// Called as "machine", this keeps one bucket: a virtual machine whose memory is
// a part of this program's own and whose processors are threads of it. The
// kernel does what is needed at every moment (kernel/src/arch/x86_64/bucket.rs);
// here are its few devices.
//
// Everything the machine says is said by somebody who may want to break out.
// Each number is read once, looked at, and only then used. And because that can
// go wrong all the same, this program runs in a cell that has nothing in it: no
// files, no network, no other programs.

const (
	slot = 0x4000_0000_0000 // the machine's memory, for us

	bucketMake      = 0xf501
	bucketStart     = 0xf502
	bucketRun       = 0xf503
	bucketInterrupt = 0xf504

	// Why a processor came back.
	whyCall = 1

	// What it can call for: kernel/src/arch/x86_64/inside.rs.
	callRead  = 16
	callWrite = 17
	callSay   = 18
	callTime  = 19
	callOff   = 20

	offRestart = 0x100
	offAlone   = 0x101 // nobody at the other end of its line
	bigPage    = 2 << 20
)

type machine struct {
	bucket  *os.File // held here, or it would be closed as soon as nobody looks at it
	fd      int      // its number
	ram     uint64
	devices []*device
	console io.Writer

	once sync.Once
	end  chan int // the result, once
}

func ioctl(fd int, cmd, arg uintptr) error {
	for {
		_, _, e := syscall.Syscall(syscall.SYS_IOCTL, uintptr(fd), cmd, arg)
		if e == 0 {
			return nil
		}
		if e != syscall.EINTR {
			return e
		}
	}
}

// ioctlAt is the same with a place in memory, which stays where it is meanwhile.
func ioctlAt(fd int, cmd uintptr, p unsafe.Pointer) error {
	for {
		_, _, e := syscall.Syscall(syscall.SYS_IOCTL, uintptr(fd), cmd, uintptr(p))
		if e == 0 {
			return nil
		}
		if e != syscall.EINTR {
			return e
		}
	}
}

// numbers have a place that does not move while the kernel writes there: a stack
// of Go's might.
func numbers(n ...uint64) *[8]uint64 {
	p := new([8]uint64)
	copy(p[:], n)
	still.Store(p, true)
	return p
}

var still sync.Map

func mapAt(addr, size uintptr, prot, flags, fd int) error {
	p, _, e := syscall.Syscall6(syscall.SYS_MMAP, addr, size, uintptr(prot), uintptr(flags|syscall.MAP_FIXED|syscall.MAP_PRIVATE|syscall.MAP_NORESERVE), uintptr(fd), 0)
	if e != 0 {
		return e
	}
	if p != addr {
		return syscall.EINVAL
	}
	return nil
}

// at is the machine's memory from an address on, or nil if it has not that much
// there.
func (m *machine) at(addr, size uint64) []byte {
	if size == 0 || addr >= m.ram || size > m.ram-addr {
		return nil
	}
	return unsafe.Slice((*byte)(unsafe.Add(unsafe.Pointer(nil), slot+uintptr(addr))), size)
}
func (m *machine) stop(code int) {
	m.once.Do(func() { m.end <- code })
}
func (m *machine) broken(f string, a ...any) {
	fmt.Fprintf(m.console, "bucket: "+f+"\n", a...)
	m.stop(125)
}

// load puts the kernel into the machine's memory and says where it begins.
func (m *machine) load(kernel io.ReaderAt) (uint64, error) {
	f, err := elf.NewFile(kernel)
	if err != nil {
		return 0, err
	}
	for _, p := range f.Progs {
		if p.Type != elf.PT_LOAD || p.Filesz == 0 {
			continue
		}
		to := m.at(p.Paddr, p.Memsz)
		if to == nil {
			return 0, errors.New("the kernel does not fit")
		}
		if _, err := p.ReadAt(to[:p.Filesz], 0); err != nil {
			return 0, err
		}
	}
	return f.Entry, nil
}

// describe leaves what a kernel wants to know, as the public PVH protocol has it,
// and says where.
func (m *machine) describe(line string, image, size uint64) (uint64, error) {
	const info, memory, modules, words = 0x10000, 0x10100, 0x10200, 0x10400
	if len(line) > 2000 {
		return 0, errors.New("too many options for the kernel")
	}
	var b bytes.Buffer
	put := func(at uint64, v ...any) {
		b.Reset()
		for _, x := range v {
			binary.Write(&b, binary.LittleEndian, x)
		}
		copy(m.at(at, uint64(b.Len())), b.Bytes())
	}
	put(info, uint32(0x336ec578), uint32(1), uint32(0), uint32(1), uint64(modules), uint64(words), uint64(0), uint64(memory), uint32(1), uint32(0))
	put(memory, uint64(0), m.ram, uint32(1), uint32(0))
	put(modules, image, size, uint64(0), uint64(0))
	put(words, []byte(line), byte(0))
	return info, nil
}

// run is one processor of the machine, for as long as that lives.
func (m *machine) run(cpu uint64) {
	runtime.LockOSThread()
	r := numbers(cpu)
	for {
		if err := ioctl(m.fd, bucketRun, uintptr(unsafe.Pointer(r))); err != nil {
			m.broken("processor %d: %v", cpu, err)
			return
		}
		switch r[2] {
		case 0:
		case whyCall:
			var done bool
			if r[1], done = m.call(r[3], r[4], r[5], r[6]); done {
				select {}
			}
		default:
			m.broken("processor %d ended: %s %#x (%#x %#x %#x)", cpu, map[uint64]string{2: "a fault while it told of a fault", 3: "memory that is not there", 4: "impossible state"}[r[2]], r[3], r[4], r[5], r[6])
			return
		}
	}
}
func (m *machine) call(what, a, b, c uint64) (answer uint64, off bool) {
	switch what {
	case callRead, callWrite:
		if n := a>>12 - 1; n < uint64(len(m.devices)) {
			if what == callRead {
				return m.devices[n].get(a&0xfff, b), false
			}
			m.devices[n].set(a&0xfff, b, c)
		}
	case callSay:
		if t := m.at(a, min(b, 4096)); t != nil {
			m.console.Write(bytes.Clone(t))
		}
	case callTime:
		return uint64(time.Now().UnixNano()), false
	case callOff:
		m.stop(int(a & 0x1ff))
		return 0, true
	default:
		return ^uint64(0), false
	}
	return 0, false
}

// ---- devices, as the VIRTIO standard describes them ----

// device is one of them, with its rings. The machine's processors are its only
// callers; the work is done by threads of ours.
type device struct {
	m      *machine
	kind   uint32
	can    uint64
	config []byte
	rings  []*ring

	mu     sync.Mutex
	pick   [2]uint32 // which half of the features is meant
	status byte
	ring   uint16
	line   uint32
}
type ring struct {
	d                   *device
	size                uint16
	on                  bool
	table, avail, used_ uint64
	bell                chan struct{}

	mu   sync.Mutex // of those who finish
	used uint16
}

const ringSize = 256

func (m *machine) add(kind uint32, can uint64, config []byte, rings int) *device {
	d := &device{m: m, kind: kind, can: can | 1<<32 | 1<<28, config: config}
	for range rings {
		d.rings = append(d.rings, &ring{d: d, size: ringSize, bell: make(chan struct{}, 1)})
	}
	m.devices = append(m.devices, d)
	return d
}
func (d *device) chosen() *ring {
	if int(d.ring) < len(d.rings) {
		return d.rings[d.ring]
	}
	return nil
}
func (d *device) get(at, size uint64) uint64 {
	d.mu.Lock()
	defer d.mu.Unlock()
	switch r := d.chosen(); {
	case at == 0x04 && d.pick[0] < 2:
		return d.can >> (32 * d.pick[0]) & 0xffffffff
	case at == 0x12:
		return uint64(len(d.rings))
	case at == 0x14:
		return uint64(d.status)
	case at == 0x18 && r != nil:
		return uint64(r.size)
	case at >= 0x300 && at < 0x400:
		var b [8]byte
		if o := at - 0x300; o < uint64(len(d.config)) {
			copy(b[:min(size, 8)], d.config[o:])
		}
		return binary.LittleEndian.Uint64(b[:])
	case at == 0x400:
		return uint64(d.kind)
	}
	return 0
}
func (d *device) set(at, size, v uint64) {
	if at == 0x100 {
		if v < uint64(len(d.rings)) {
			select {
			case d.rings[v].bell <- struct{}{}:
			default:
			}
		}
		return
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	half := func(p *uint64, high bool) {
		if high {
			*p = *p&0xffffffff | v<<32
		} else {
			*p = *p&^0xffffffff | v&0xffffffff
		}
	}
	r := d.chosen()
	switch {
	case at == 0x00:
		d.pick[0] = uint32(v)
	case at == 0x14:
		d.status = byte(v)
		if v == 0 {
			for _, r := range d.rings {
				r.mu.Lock()
				r.on = false
				r.mu.Unlock()
			}
		}
	case at == 0x16:
		d.ring = uint16(v)
	case at == 0x404:
		d.line = uint32(v)
	case r == nil || r.on:
		// A ring that is in use stays as it is.
	case at == 0x18:
		if v > 0 && v <= ringSize && v&(v-1) == 0 {
			r.size = uint16(v)
		}
	case at == 0x1c:
		if v == 1 && d.m.at(r.table, 16*uint64(r.size)) != nil && d.m.at(r.avail, 6+2*uint64(r.size)) != nil && d.m.at(r.used_, 6+8*uint64(r.size)) != nil && (r.table|r.avail|r.used_)&15 == 0 {
			r.mu.Lock()
			r.on, r.used = true, 0
			r.mu.Unlock()
		}
	case at >= 0x20 && at < 0x28:
		half(&r.table, at == 0x24)
	case at >= 0x28 && at < 0x30:
		half(&r.avail, at == 0x2c)
	case at >= 0x30 && at < 0x38:
		half(&r.used_, at == 0x34)
	}
}

// task is a request: what the machine put into a ring: memory to read from, and memory
// to write to.
type task struct {
	id      uint16
	in, out [][]byte
}

func (r *ring) word(at uint64) *uint32 {
	return (*uint32)(unsafe.Pointer(&r.d.m.at(at, 4)[0]))
}

// next is the request after the one before; false if there is none yet.
func (r *ring) next(seen *uint16) (q task, ok bool) {
	m := r.d.m
	r.mu.Lock()
	on := r.on
	r.mu.Unlock()
	if !on {
		return q, false
	}
	now := uint16(atomic.LoadUint32(r.word(r.avail)) >> 16)
	if now == *seen {
		return q, false
	}
	// More than fits: nobody means that.
	if now-*seen > r.size {
		for k := range 4 {
			fmt.Fprintf(m.console, "bucket: device %d says %d requests after %d: table %#x asked %#x answered %#x: % x, thread %d\n",
				r.d.kind, now, *seen, r.table, r.avail, r.used_, m.at(r.avail, 16), syscall.Gettid())
			time.Sleep(time.Millisecond << k)
			now = uint16(atomic.LoadUint32(r.word(r.avail)) >> 16)
		}
		m.broken("its device %d has gone mad", r.d.kind)
		select {}
	}
	e := uint64(*seen % r.size)
	*seen++
	w := atomic.LoadUint32(r.word(r.avail + 4 + 2*(e&^1)))
	q.id = uint16(w >> (16 * (e & 1)))
	table, size, i := r.table, uint32(r.size), uint32(q.id)
	for n, inside := 0, false; n < 1024 && i < size; n++ {
		var d [16]byte
		b := m.at(table+16*uint64(i), 16)
		if b == nil {
			break
		}
		copy(d[:], b)
		addr, long := binary.LittleEndian.Uint64(d[:]), binary.LittleEndian.Uint32(d[8:])
		flags, next := binary.LittleEndian.Uint16(d[12:]), binary.LittleEndian.Uint16(d[14:])
		if flags&4 != 0 {
			if inside || long%16 != 0 {
				break
			}
			table, size, i, inside = addr, min(long/16, 1024), 0, true
			continue
		}
		if p := m.at(addr, uint64(long)); p == nil {
			break
		} else if flags&2 != 0 {
			q.in = append(q.in, p)
		} else {
			q.out = append(q.out, p)
		}
		if flags&1 == 0 {
			break
		}
		i = uint32(next)
	}
	return q, true
}

// done gives a request back, with so many bytes written.
func (r *ring) done(q task, n int) {
	r.mu.Lock()
	if !r.on {
		r.mu.Unlock()
		return
	}
	at := r.used_ + 4 + 8*uint64(r.used%r.size)
	atomic.StoreUint32(r.word(at), uint32(q.id))
	atomic.StoreUint32(r.word(at+4), uint32(n))
	r.used++
	atomic.StoreUint32(r.word(r.used_), uint32(r.used)<<16)
	quiet := atomic.LoadUint32(r.word(r.avail))&1 != 0
	r.mu.Unlock()
	if !quiet {
		r.d.interrupt()
	}
}
func (d *device) interrupt() {
	d.mu.Lock()
	line := d.line
	d.mu.Unlock()
	if line != 0 {
		ioctl(d.m.fd, bucketInterrupt, uintptr(line))
	}
}

// wait returns the next request as soon as there is one.
func (r *ring) wait(seen *uint16) task {
	for {
		if q, ok := r.next(seen); ok {
			return q
		}
		<-r.bell
	}
}

// chance gives the machine numbers nobody can guess.
func (m *machine) chance() {
	r := m.add(4, 0, nil, 1).rings[0]
	go func() {
		for seen := uint16(0); ; {
			q, n := r.wait(&seen), 0
			for _, p := range q.in {
				k, _ := rand.Read(p[:min(len(p), 4096)])
				n += k
			}
			r.done(q, n)
		}
	}()
}

// wire is the machine's only way out: a stream of bytes, whose other end is an
// open file of ours. Without that end the machine is of no use, and ends.
func (m *machine) wire(fd int) {
	d := m.add(3, 0, nil, 2)
	move := func(call uintptr, l [][]byte) int {
		v := make([]syscall.Iovec, 0, len(l))
		for _, p := range l[:min(len(l), 1024)] {
			v = append(v, syscall.Iovec{Base: &p[0], Len: uint64(len(p))})
		}
		for len(v) > 0 {
			n, _, e := syscall.Syscall(call, uintptr(fd), uintptr(unsafe.Pointer(&v[0])), uintptr(len(v)))
			switch {
			case e == syscall.EINTR:
			case e != 0 || n == 0:
				m.stop(offAlone)
				return 0
			default:
				return int(n)
			}
		}
		return 0
	}
	go func() {
		for r, seen := d.rings[0], uint16(0); ; {
			q := r.wait(&seen)
			r.done(q, move(syscall.SYS_READV, q.in))
		}
	}()
	go func() {
		for r, seen := d.rings[1], uint16(0); ; {
			q := r.wait(&seen)
			for len(q.out) > 0 {
				n := move(syscall.SYS_WRITEV, q.out)
				if n == 0 {
					break
				}
				for len(q.out) > 0 && n >= len(q.out[0]) {
					n -= len(q.out[0])
					q.out = q.out[1:]
				}
				if len(q.out) > 0 {
					q.out[0] = q.out[0][n:]
				}
			}
			r.done(q, 0)
		}
	}()
}

// disk shows the machine a file as its disk.
func (m *machine) disk(f *os.File) error {
	s, err := f.Stat()
	if err != nil {
		return err
	}
	size := s.Size() &^ 4095
	const flush = 1 << 9
	r := m.add(2, flush, binary.LittleEndian.AppendUint64(nil, uint64(size/512)), 1).rings[0]
	work := make(chan task)
	for range 8 {
		go func() {
			for q := range work {
				r.done(q, m.transfer(f, size, q))
			}
		}()
	}
	go func() {
		for seen := uint16(0); ; {
			work <- r.wait(&seen)
		}
	}()
	return nil
}
func (m *machine) transfer(f *os.File, size int64, q task) int {
	var head [16]byte
	if len(q.out) == 0 || len(q.out[0]) != 16 || len(q.in) == 0 || len(q.in[len(q.in)-1]) != 1 {
		return 0
	}
	copy(head[:], q.out[0])
	answer := q.in[len(q.in)-1]
	at := binary.LittleEndian.Uint64(head[8:])
	n, ok := 0, true
	each := func(l [][]byte, do func([]byte, int64) (int, error)) {
		if at > uint64(size/512) {
			ok = false
			return
		}
		at := int64(at) * 512
		for _, p := range l {
			if int64(len(p)) > size-at {
				ok = false
				return
			}
			if _, err := do(p, at); err != nil {
				fmt.Fprintf(os.Stderr, "bucket: disk: %d bytes at %d: %v\n", len(p), at, err)
				ok = false
				return
			}
			at += int64(len(p))
			n += len(p)
		}
	}
	switch binary.LittleEndian.Uint32(head[:]) {
	case 0:
		each(q.in[:len(q.in)-1], f.ReadAt)
	case 1:
		each(q.out[1:], f.WriteAt)
		n = 0
	case 4:
		ok = f.Sync() == nil
	default:
		answer[0] = 2
		return 1
	}
	answer[0] = 0
	if !ok {
		answer[0] = 1
	}
	return n + 1
}

// ---- the program ----

// It comes in two steps. The first opens all it needs and goes into a cell with
// nothing in it, as this same program again; there the second makes the machine
// out of the open files, before it has heard a word from inside.
const inCell = "-with"

func machineMain(args []string) int {
	fs := flag.NewFlagSet("machine", flag.ContinueOnError)
	ram := fs.Uint64("memory", 512, "megabytes")
	cpus := fs.Int("cpus", 2, "processors")
	line := fs.String("line", "", "options for its kernel")
	kernel := fs.String("kernel", "/lib/fridolin-os/kernel", "its kernel")
	disk := fs.String("disk", "", "a file as its disk")
	wire := fs.Int("wire", -1, "an open file as the line out of it")
	bound := fs.Bool("bound", false, "it ends with whoever started it")
	fd := fs.String(inCell[1:], "", "the open files, for the second step")
	if fs.Parse(args) != nil {
		return 2
	}
	var err error
	code := 0
	if *fd == "" {
		err = intoCell(args, *ram<<20, *kernel, *disk, *bound)
	} else {
		var n [4]int
		if _, err = fmt.Sscanf(*fd, "%d,%d,%d,%d", &n[0], &n[1], &n[2], &n[3]); err == nil {
			code, err = runMachine(*ram<<20, *cpus, *line, n, *wire)
		}
	}
	if err != nil {
		fmt.Fprintf(os.Stderr, "machine: %v\n", err)
		return 125
	}
	return code & 0xff
}
func intoCell(args []string, ram uint64, kernel, disk string, bound bool) error {
	n := []int{-1, -1, -1, -1}
	for i, f := range []struct {
		name string
		how  int
	}{{"/dev/bucket", os.O_RDWR}, {"/dev/image", os.O_RDONLY}, {kernel, os.O_RDONLY}, {disk, os.O_RDWR}} {
		if f.name == "" {
			continue
		}
		fd, err := syscall.Open(f.name, f.how, 0) // stays open for the next program
		if i == 0 && err == syscall.ENODEV {
			return errors.New("this processor cannot run virtual machines here")
		} else if err != nil {
			return fmt.Errorf("%s: %w", f.name, err)
		}
		n[i] = fd
	}
	me, err := os.Executable()
	if err != nil {
		return err
	}
	// For the machine's memory, the tables for it, and this program.
	most := ram + ram/128 + 256<<20
	cell := []string{"--clearenv", "--unshare-net"}
	if bound {
		cell = append(cell, "--die-with-parent")
	}
	cell = append(cell, "--ro-bind", me, "/machine", "--chdir", "/", "--tasks", "100", "--memory", strconv.FormatUint(most, 10),
		"/machine", inCell, strings.Trim(strings.ReplaceAll(fmt.Sprint(n), " ", ","), "[]"))
	return enterCell(append(cell, args...))
}
func runMachine(ram uint64, cpus int, line string, files [4]int, wire int) (int, error) {
	open := func(i int) *os.File { return os.NewFile(uintptr(files[i]), "") }
	bucket, image, kernel := open(0), open(1), open(2)
	m := &machine{bucket: bucket, fd: files[0], ram: ram, console: os.Stdout, end: make(chan int, 1)}
	if err := ioctl(m.fd, bucketMake, uintptr(cpus)); err != nil {
		return 0, fmt.Errorf("make: %w", err)
	}
	const all = syscall.PROT_READ | syscall.PROT_WRITE | syscall.PROT_EXEC
	if err := mapAt(slot, uintptr(ram), all, syscall.MAP_ANON, -1); err != nil {
		return 0, fmt.Errorf("memory: %w", err)
	}
	// The program image above it: the very pages the whole system uses.
	size, err := image.Seek(0, io.SeekEnd)
	if err != nil {
		return 0, fmt.Errorf("the size of the image: %w", err)
	}
	above := (ram + bigPage - 1) &^ (bigPage - 1)
	if err := mapAt(slot+uintptr(above), uintptr(size), syscall.PROT_READ|syscall.PROT_EXEC, 0, files[1]); err != nil {
		return 0, fmt.Errorf("the image: %w", err)
	}
	entry, err := m.load(kernel)
	if err != nil {
		return 0, fmt.Errorf("its kernel: %w", err)
	}
	kernel.Close()
	image.Close()
	info, err := m.describe(line, above, uint64(size))
	if err != nil {
		return 0, err
	}
	m.chance()
	if files[3] >= 0 {
		if err := m.disk(open(3)); err != nil {
			return 0, err
		}
	}
	if wire >= 0 {
		m.wire(wire)
	}
	if err := ioctl(m.fd, bucketStart, uintptr(unsafe.Pointer(numbers(entry, info)))); err != nil {
		return 0, fmt.Errorf("start: %w", err)
	}
	signal.Ignore(syscall.SIGPIPE)
	for i := range cpus {
		go m.run(uint64(i))
	}
	return <-m.end, nil
}
