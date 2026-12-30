package main

import (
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
	"syscall"
	"time"
	"unsafe"

	"fridolin-os/pc"
)

// Called as "pc-machine", this keeps one PC: like a bucket's keeper (machine.go) it
// has the machine's memory as a part of its own, runs the machine's processors as
// threads, and lives in a cell with nothing in it but a few open files and one line
// to the service outside. What the PC consists of is in the package pc.

const (
	bucketRestart = 0xf505
	bucketApic    = 0xf506
	asPC          = 1 << 16
	pcHole        = 0x8000_0000
	fourGB        = 1 << 32
)

type pcKeeper struct {
	files   []*os.File // held here, or they would be closed as soon as nobody looks at them
	fd      int
	low     uint64
	high    uint64
	machine *pc.Machine
	end     chan int
	begin   sync.Once
	turn    sync.Mutex // one new start at a time
	off     bool
}

func (k *pcKeeper) At(addr, size uint64) []byte {
	if size == 0 || size > 1<<40 || addr > 1<<45 {
		return nil
	}
	if addr+size > k.low && (addr < fourGB || addr+size > fourGB+k.high) {
		return nil
	}
	return unsafe.Slice((*byte)(unsafe.Add(unsafe.Pointer(nil), slot+uintptr(addr))), size)
}
func (k *pcKeeper) Interrupt(address, data uint64) {
	ioctlAt(k.fd, bucketInterrupt, unsafe.Pointer(&[2]uint64{address, data}))
}
func (k *pcKeeper) Controller(cpu int, at uint64, write bool, value uint32) uint32 {
	a := &[4]uint64{uint64(cpu), at, 0, uint64(value)}
	if write {
		a[2] = 1
	}
	ioctlAt(k.fd, bucketApic, unsafe.Pointer(a))
	return uint32(a[3])
}

// Place: the memory of a device is an open file without a name, so that it can lie at
// two places at once: ours, and wherever the machine wants it.
func (k *pcKeeper) Place(b *pc.Block, addr uint64, how pc.Access) {
	size := uintptr(len(b.Bytes))
	prot := map[pc.Access]int{pc.Nothing: syscall.PROT_NONE, pc.ReadOnly: syscall.PROT_READ | syscall.PROT_EXEC, pc.ReadWrite: syscall.PROT_READ | syscall.PROT_WRITE | syscall.PROT_EXEC}[how]
	var err error
	if how == pc.Nothing {
		err = mapAt(slot+uintptr(addr), size, prot, syscall.MAP_ANON, -1)
	} else {
		_, _, e := syscall.Syscall6(syscall.SYS_MMAP, slot+uintptr(addr), size, uintptr(prot), syscall.MAP_FIXED|syscall.MAP_SHARED, uintptr(b.Slot), 0)
		if e != 0 {
			err = e
		}
	}
	if err != nil {
		k.Log("memory of a device at %#x: %v", addr, err)
		k.finish(125)
	}
}
func (k *pcKeeper) Restart() {
	go func() {
		k.turn.Lock()
		defer k.turn.Unlock()
		if k.off {
			return
		}
		ioctl(k.fd, bucketRestart, 0)
		time.Sleep(2 * time.Millisecond) // the others finish what they are at
		k.machine.Reset()
		ioctl(k.fd, bucketRestart, 1)
	}()
}
func (k *pcKeeper) Off() { k.finish(0) }
func (k *pcKeeper) finish(code int) {
	select {
	case k.end <- code:
	default:
	}
}
func (k *pcKeeper) Log(f string, a ...any) { fmt.Printf("pc: "+f+"\n", a...) }

func (k *pcKeeper) run(cpu int) {
	runtime.LockOSThread()
	r := new(pc.Registers)
	still.Store(r, true)
	r[0] = uint64(cpu)
	for {
		if err := ioctlAt(k.fd, bucketRun, unsafe.Pointer(r)); err != nil {
			k.Log("processor %d: %v", cpu, err)
			k.finish(125)
			return
		}
		if !k.machine.Handle(r) {
			k.finish(125)
			select {}
		}
	}
}

// block is memory that has a number, for Place.
func block(size int) ([]byte, int, error) {
	name, _ := syscall.BytePtrFromString("pc")
	fd, _, e := syscall.Syscall(sysMemfd, uintptr(unsafe.Pointer(name)), 1, 0)
	if e != 0 {
		return nil, 0, e
	}
	if err := syscall.Ftruncate(int(fd), int64(size)); err != nil {
		return nil, 0, err
	}
	b, err := syscall.Mmap(int(fd), 0, size, syscall.PROT_READ|syscall.PROT_WRITE, syscall.MAP_SHARED)
	return b, int(fd), err
}

func (k *pcKeeper) Memory(size int) (*pc.Block, error) {
	b, fd, err := block(size)
	return &pc.Block{Bytes: b, Slot: fd}, err
}

// ---- files as disks ----

type diskFile struct {
	f    *os.File
	size int64
}

func newDiskFile(f *os.File) (*diskFile, error) {
	size, err := f.Seek(0, io.SeekEnd) // of a file, or of a whole disk
	if err != nil {
		return nil, err
	}
	return &diskFile{f: f, size: size}, nil
}
func (d *diskFile) Size() int64 { return d.size }
func (d *diskFile) move(call uintptr, p [][]byte, at int64) error {
	v := make([]syscall.Iovec, 0, len(p))
	for _, b := range p {
		if len(b) > 0 {
			v = append(v, syscall.Iovec{Base: &b[0], Len: uint64(len(b))})
		}
	}
	for len(v) > 0 {
		n, _, e := syscall.Syscall6(call, d.f.Fd(), uintptr(unsafe.Pointer(&v[0])), uintptr(min(len(v), 1024)), uintptr(at), 0, 0)
		if e == syscall.EINTR {
			continue
		}
		if e != 0 {
			return e
		}
		if n == 0 {
			return io.ErrUnexpectedEOF
		}
		at += int64(n)
		for n > 0 {
			if uint64(n) >= v[0].Len {
				n -= uintptr(v[0].Len)
				v = v[1:]
				continue
			}
			v[0].Base = (*byte)(unsafe.Add(unsafe.Pointer(v[0].Base), n))
			v[0].Len -= uint64(n)
			n = 0
		}
	}
	return nil
}
func (d *diskFile) Read(p [][]byte, at int64) error  { return d.move(syscall.SYS_PREADV, p, at) }
func (d *diskFile) Write(p [][]byte, at int64) error { return d.move(syscall.SYS_PWRITEV, p, at) }
func (d *diskFile) Flush() error                     { return syscall.Fdatasync(int(d.f.Fd())) }

// Forget gives the room back to the computer: whole pages; at the edges zeros are
// written.
func (d *diskFile) Forget(at, size int64) error {
	from, to := (at+4095)&^4095, (at+size)&^4095
	if from >= to {
		return d.zero(at, size)
	}
	if err := d.zero(at, from-at); err != nil {
		return err
	}
	if err := d.zero(to, at+size-to); err != nil {
		return err
	}
	const keepSize, punch = 1, 2
	if syscall.Fallocate(int(d.f.Fd()), keepSize|punch, from, to-from) != nil {
		return d.zero(from, to-from)
	}
	return nil
}
func (d *diskFile) zero(at, size int64) error {
	b := make([]byte, min(size, 1<<20))
	for size > 0 {
		n, err := d.f.WriteAt(b[:min(size, int64(len(b)))], at)
		if err != nil {
			return err
		}
		at, size = at+int64(n), size-int64(n)
	}
	return nil
}

// settingsFile keeps what the firmware wants to keep.
type settingsFile struct{ f *os.File }

func (s settingsFile) Load() []byte {
	n, err := s.f.Stat()
	if err != nil || n.Size() > 1<<20 {
		return nil
	}
	b := make([]byte, n.Size())
	s.f.ReadAt(b, 0)
	return b
}
func (s settingsFile) Save(at int, b []byte) { s.f.WriteAt(b, int64(at)) }

// ---- the program ----

func pcMachineMain(args []string) int {
	fs := flag.NewFlagSet("pc-machine", flag.ContinueOnError)
	ram := fs.Uint64("memory", 4096, "megabytes")
	cpus := fs.Int("cpus", 2, "processors")
	firmware := fs.String("firmware", "/usr/lib/fridolin-os/pc-firmware", "what starts first")
	settings := fs.String("settings", "", "a file for the firmware's settings")
	disk := fs.String("disk", "", "a file as its disk")
	installer := fs.String("installer", "", "a file as its USB drive")
	size := fs.String("screen", "1280x800", "the size of its screen")
	serial := fs.Bool("serial", false, "show what comes out of its serial port")
	bound := fs.Bool("bound", false, "it ends with whoever started it")
	fd := fs.String(inCell[1:], "", "the open files, for the second step")
	if fs.Parse(args) != nil {
		return 2
	}
	if *fd == "" {
		fmt.Fprintf(os.Stderr, "pc: %v\n", pcIntoCell(args, *ram<<20, *bound, []fileAs{
			{"/dev/bucket", os.O_RDWR}, {*firmware, os.O_RDONLY}, {*settings, os.O_RDWR}, {*disk, os.O_RDWR}, {*installer, os.O_RDONLY}}))
		return 125
	}
	var files []*os.File
	for _, w := range strings.Split(*fd, ",") {
		if n, err := strconv.Atoi(w); err == nil && n >= 0 {
			files = append(files, os.NewFile(uintptr(n), ""))
		} else {
			files = append(files, nil)
		}
	}
	c := pc.Config{CPUs: *cpus, Memory: *ram << 20, Address: [6]byte{0x52, 0x54, 0, 1, 2, 3}, Serial: "1", Clock: func() int64 { return time.Now().Unix() }}
	fmt.Sscanf(*size, "%dx%d", &c.Width, &c.Height)
	if *serial {
		c.Said = os.Stdout
	}
	code, err := runPC(c, files)
	if err != nil {
		fmt.Printf("pc: %v\n", err)
		return 125
	}
	return code
}

type fileAs struct {
	name string
	how  int
}

func pcIntoCell(args []string, ram uint64, bound bool, files []fileAs) error {
	var n []string
	for i, f := range files {
		fd := -1
		if f.name != "" {
			var err error
			fd, err = syscall.Open(f.name, f.how, 0)
			if i == 0 && err == syscall.ENODEV {
				return errors.New("this processor cannot run virtual machines here")
			} else if err != nil {
				return fmt.Errorf("%s: %w", f.name, err)
			}
		}
		n = append(n, strconv.Itoa(fd))
	}
	me, err := os.Executable()
	if err != nil {
		return err
	}
	// Its memory, the tables for that, its screen, and this program.
	most := ram + ram/128 + 384<<20
	cell := []string{"--clearenv", "--unshare-net"}
	if bound {
		cell = append(cell, "--die-with-parent")
	}
	cell = append(cell, "--ro-bind", me, "/pc-machine", "--chdir", "/", "--tasks", "200", "--memory", strconv.FormatUint(most, 10),
		"/pc-machine", inCell, strings.Join(n, ","))
	return enterCell(append(cell, args...))
}

func runPC(c pc.Config, files []*os.File) (int, error) {
	k := &pcKeeper{files: files, fd: int(files[0].Fd()), low: min(c.Memory, pcHole), end: make(chan int, 1)}
	k.high = c.Memory - k.low
	if err := ioctl(k.fd, bucketMake, uintptr(c.CPUs|asPC)); err != nil {
		return 0, fmt.Errorf("make: %w", err)
	}
	const all = syscall.PROT_READ | syscall.PROT_WRITE | syscall.PROT_EXEC
	err := mapAt(slot, uintptr(k.low), all, syscall.MAP_ANON, -1)
	if err == nil && k.high > 0 {
		err = mapAt(slot+fourGB, uintptr(k.high), all, syscall.MAP_ANON, -1)
	}
	if err != nil {
		return 0, fmt.Errorf("memory: %w", err)
	}
	if c.Firmware, err = io.ReadAll(files[1]); err != nil {
		return 0, err
	}
	if files[2] == nil {
		return 0, errors.New("there is no file for its settings")
	}
	c.Settings = settingsFile{files[2]}
	for i, to := range []*pc.Storage{&c.Disk, &c.Installer} {
		if f := files[3+i]; f != nil {
			d, err := newDiskFile(f)
			if err != nil {
				return 0, err
			}
			*to = d
		}
	}
	if k.machine, err = pc.New(k, c); err != nil {
		return 0, err
	}
	signal.Ignore(syscall.SIGPIPE)
	for i := range c.CPUs {
		go k.run(i)
	}
	k.Restart()
	return <-k.end, nil
}
