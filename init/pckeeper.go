package main

import (
	"bytes"
	"encoding/binary"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"os/signal"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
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
	bucketLook    = 0xf507
	asPC          = 1 << 16
	pcHole        = 0x8000_0000
	fourGB        = 1 << 32
)

type pcKeeper struct {
	files   []*os.File // held here, or they would be closed as soon as nobody looks at them
	fd      int
	cpus    int
	low     uint64
	high    uint64
	machine *pc.Machine
	net     *pc.Net
	end     chan int
	begin   sync.Once
	turn    sync.Mutex // one new start at a time
	off     bool

	watched atomic.Bool // see explain
	asking  sync.Mutex
	asks    map[[3]uint64]int
	last    pc.Registers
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
	if k.watched.Load() {
		k.note(nil, 100, address, data)
	}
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
func (k *pcKeeper) Off() {
	k.Log("it has switched itself off")
	k.finish(0)
}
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
		if k.watched.Load() {
			at := r[4]
			if r[2] == pc.WhyPort {
				at = 0
			}
			k.note(r, r[2], r[3], at)
		}
		if !k.machine.Handle(r) {
			k.finish(125)
			select {}
		}
	}
}

// explain shows every five seconds what a machine does that seems to do nothing: whoever
// sends the signal USR1 wants to know it, until the next one.
func (k *pcKeeper) explain() {
	wish := make(chan os.Signal, 1)
	signal.Notify(wish, syscall.SIGUSR1)
	var tick <-chan time.Time
	for {
		select {
		case <-wish:
			k.watched.Store(!k.watched.Load())
			if tick = nil; k.watched.Load() {
				tick = time.Tick(5 * time.Second)
			}
			continue
		case <-tick:
		}
		type ask struct {
			what [3]uint64
			n    int
		}
		var l []ask
		k.asking.Lock()
		for w, n := range k.asks {
			l = append(l, ask{w, n})
		}
		clear(k.asks)
		r := k.last
		k.asking.Unlock()
		slices.SortFunc(l, func(a, b ask) int { return b.n - a.n })
		for _, w := range k.machine.USB() {
			k.Log("%s", w)
		}
		k.Log("%s", k.machine.Orders())
		k.Log("%s", k.machine.Card.State())
		if k.net != nil {
			k.Log("%s", k.net.State())
		}
		for _, a := range l[:min(len(l), 16)] {
			k.Log("%7d times %d: %#x %#x", a.n, a.what[0], a.what[1], a.what[2])
		}
		if d, ok := k.machine.Installer.(*diskFile); ok {
			k.Log("%d MB of the installer read", d.read.Load()>>20)
		}
		k.Log("registers % x", r[8:30])
		for i := range k.cpus {
			k.state(i)
		}
	}
}

// state shows how a processor is: kernel/src/arch/x86_64/bucket/pc.rs, "all".
func (k *pcKeeper) state(cpu int) {
	const words = len(pc.Registers{})
	var x [3 * words]uint64
	x[0] = uint64(cpu)
	if err := ioctlAt(k.fd, bucketLook, unsafe.Pointer(&x)); err != nil {
		k.Log("processor %d: %v", cpu, err)
		return
	}
	r, s, n := pc.Registers(x[:words]), x[words:2*words], x[2*words:]
	k.Log("processor %d: %s, in %d, %d times out, the last for %#x; at %x, flags %x, cr3 %x", cpu, []string{"off", "halted", "runs"}[s[0]%3], s[1], s[2], s[3], r[24], r[25], r[27])
	k.Log("   offered %x, event %x, shadow %x, priority %x, wanted %x, served %x, timer %x of %d since %d", s[4], s[5], s[6], s[7], s[16:20], s[20:24], s[10], s[11], int64(s[9]-s[12]))
	k.Log("   now %d, control %x, messages %x, assist %x, clocks %x", s[8], s[13], s[14], s[15], s[24:40])
	k.Log("   registers %x", r[8:24])
	k.Log("   %d million cycles inside; out for: devices %d, all pages %d, registers %d (end %d, command %d, priority %d, time %d, clocks %d, read %d, write %d), rest %d, ports %d, interrupts %d, questions %d, calls %d, steps %d %d, others %d",
		n[1]/1e6, n[2], n[3], n[4], n[20], n[21], n[22], n[23], n[24], n[25], n[26], n[5], n[6], n[7], n[8], n[9], n[10], n[11], n[12]+n[13])
	ns := func(cycles uint64) uint64 { return cycles * 1000 / max(n[33]/1e6, 1) }
	k.Log("   the shortest trip: %d ns inside and %d ns outside; clocks rest for %d us; %d numbers, %d large pieces of memory", ns(n[30]), ns(n[31]), n[32]/1000, n[34], n[29])
	for _, l := range k.machine.Trace(&r) {
		k.Log("   %s", l)
	}
}
func (k *pcKeeper) note(r *pc.Registers, what, a, b uint64) {
	k.asking.Lock()
	k.asks[[3]uint64{what, a, b}]++
	if r != nil {
		k.last = *r
	}
	k.asking.Unlock()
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
	read atomic.Int64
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
func (d *diskFile) Read(p [][]byte, at int64) error {
	for _, b := range p {
		d.read.Add(int64(len(b)))
	}
	return d.move(syscall.SYS_PREADV, p, at)
}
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
// The firmware's settings, and after them what the PC has set its clock to: Windows sets it to
// its local time and counts on that, as on any PC.
type settingsFile struct{ f *os.File }

func (s settingsFile) Load() []byte {
	n, err := s.f.Stat()
	if err != nil || n.Size() > 1<<20 {
		return nil
	}
	b := make([]byte, n.Size()&^4095)
	s.f.ReadAt(b, 0)
	return b
}
func (s settingsFile) clock() (shift int64, set func(int64)) {
	var b [8]byte
	at := int64(len(s.Load()))
	s.f.ReadAt(b[:], at)
	if shift = int64(binary.LittleEndian.Uint64(b[:])); shift < -1<<33 || shift > 1<<33 {
		shift = 0
	}
	return shift, func(shift int64) {
		binary.LittleEndian.PutUint64(b[:], uint64(shift))
		s.f.WriteAt(b[:], at)
	}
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
	address := fs.String("address", "52:54:00:01:02:03", "of its network card")
	number := fs.String("number", "1", "its serial number")
	wire := fs.Int("wire", -1, "an open file as the line out of it")
	answers := fs.String("answers", "", "a file with answers for the installer of Windows; \"usual\" only lets it pass without a TPM")
	serial := fs.Bool("serial", false, "show what comes out of its serial port")
	bound := fs.Bool("bound", false, "it ends with whoever started it")
	fd := fs.String(inCell[1:], "", "the open files, for the second step")
	if fs.Parse(args) != nil {
		return 2
	}
	if *fd == "" {
		fmt.Fprintf(os.Stderr, "pc: %v\n", pcIntoCell(args, *ram<<20, *bound, []fileAs{
			{"/dev/bucket", os.O_RDWR}, {*firmware, os.O_RDONLY}, {*settings, os.O_RDWR}, {*disk, os.O_RDWR}, {*installer, os.O_RDONLY}, {strings.TrimPrefix(*answers, "usual"), os.O_RDONLY}}))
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
	c := pc.Config{CPUs: *cpus, Memory: *ram << 20, Serial: *number, Clock: func() int64 { return time.Now().Unix() }}
	fmt.Sscanf(*size, "%dx%d", &c.Width, &c.Height)
	if a, err := net.ParseMAC(*address); err == nil && len(a) == 6 {
		c.Address = [6]byte(a)
	}
	if *serial {
		c.Said = os.Stdout
	}
	if *answers != "" {
		text := usualAnswers
		if len(files) > 5 && files[5] != nil {
			text, _ = io.ReadAll(files[5])
		}
		c.Extra = pc.SmallDrive("autounattend.xml", text)
	}
	code, err := runPC(c, files, *wire)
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
	most := uint64(64 << 20) // nothing that it writes to gets longer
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
			var st syscall.Stat_t
			if f.how&syscall.O_ACCMODE != syscall.O_RDONLY && syscall.Fstat(fd, &st) == nil {
				most = max(most, uint64(st.Size))
			}
		}
		n = append(n, strconv.Itoa(fd))
	}
	if err := syscall.Setrlimit(syscall.RLIMIT_FSIZE, &syscall.Rlimit{Cur: most, Max: most}); err != nil {
		return err
	}
	// Go's supervisor looks around every 20 microseconds as long as anything runs, and with
	// a PC something always does. It may take a little longer over that (PR_SET_TIMERSLACK).
	runtime.LockOSThread()
	syscall.RawSyscall(syscall.SYS_PRCTL, 29, uintptr(time.Millisecond), 0)
	me, err := os.Executable()
	if err != nil {
		return err
	}
	// Its memory, the tables for that, its screen, and this program.
	most = ram + ram/128 + 384<<20
	cell := []string{"--clearenv", "--unshare-net"}
	if bound {
		cell = append(cell, "--die-with-parent")
	}
	cell = append(cell, "--ro-bind", me, "/pc-machine", "--chdir", "/", "--tasks", "200", "--memory", strconv.FormatUint(most, 10),
		"/pc-machine", inCell, strings.Join(n, ","))
	return enterCell(append(cell, args...))
}

func runPC(c pc.Config, files []*os.File, wire int) (int, error) {
	k := &pcKeeper{cpus: c.CPUs, files: files, fd: int(files[0].Fd()), low: min(c.Memory, pcHole), end: make(chan int, 1), asks: map[[3]uint64]int{}}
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
	c.Shift, c.Shifted = settingsFile{files[2]}.clock()
	for i, to := range []*pc.Storage{&c.Disk, &c.Installer} {
		if f := files[3+i]; f != nil {
			d, err := newDiskFile(f)
			if err != nil {
				return 0, err
			}
			*to = d
		}
	}
	c.Network = func(f []byte, checked bool) {
		if k.net != nil {
			k.net.Take(f, checked)
		}
	}
	cd, _ := c.Installer.(*diskFile)
	c.Said = &listener{k: k, to: c.Said, cd: cd}
	if k.machine, err = pc.New(k, c); err != nil {
		return 0, err
	}
	if wire >= 0 {
		line, err := lineOf(wire)
		if err != nil {
			return 0, err
		}
		k.net = pc.NewNet(k.machine.Card.Receive, &outside{line: k.listen(line), log: k.Log}, k.Log)
	}
	signal.Ignore(syscall.SIGPIPE)
	go k.explain()
	for i := range c.CPUs {
		go k.run(i)
	}
	k.Restart()
	return <-k.end, nil
}

// listener hears what the firmware says at the serial port. A CD for installing Windows
// starts only if somebody presses a key within five seconds. As long as there is nothing
// on the disk that could start instead, that is what everybody wants.
type listener struct {
	k    *pcKeeper
	to   io.Writer
	cd   *diskFile
	mu   sync.Mutex // any processor may say something
	line []byte

	pressed int
	from    time.Time // since then so many lines went into the log
	lines   int
}

func (l *listener) Write(b []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.to != nil {
		l.to.Write(b)
	}
	l.line = append(l.line, b...)
	if bytes.HasSuffix(l.line, []byte("\n")) {
		if l.cd != nil && bytes.Contains(l.line, []byte("BdsDxe: starting")) && bytes.Contains(l.line, []byte("CD drive")) && l.k.empty() {
			go l.press()
		}
		l.note()
		l.line = l.line[:0]
	}
	if len(l.line) > 1000 {
		l.line = l.line[:0]
	}
	return len(b), nil
}

var colours = regexp.MustCompile(`\x1b\[[0-9;?=]*[a-zA-Z]`)

// note puts a line into the log: only what can be printed, and not without end.
func (l *listener) note() {
	if time.Since(l.from) > time.Minute {
		l.from, l.lines = time.Now(), 0
	}
	text := strings.TrimSpace(strings.Map(func(r rune) rune {
		if r < ' ' || r > '~' {
			return -1
		}
		return r
	}, string(colours.ReplaceAll(l.line, nil))))
	if l.lines++; text != "" && l.lines < 300 {
		l.k.Log("serial: " + text)
	}
}

// press until the CD is read in earnest.
func (l *listener) press() {
	for before := l.cd.read.Load(); l.cd.read.Load() < before+4<<20; {
		time.Sleep(500 * time.Millisecond)
		if l.pressed++; l.pressed > 40 {
			return
		}
		l.k.machine.Keyboard.Key(0x1b, true) // an x
		time.Sleep(50 * time.Millisecond)
		l.k.machine.Keyboard.Key(0x1b, false)
	}
}

// empty: there are no parts on the disk yet.
func (k *pcKeeper) empty() bool {
	d := k.machine.Disk
	if d == nil {
		return true
	}
	b := make([]byte, 1024)
	return d.Read([][]byte{b}, 0) == nil && !bytes.Equal(b[512:520], []byte("EFI PART"))
}

// usualAnswers: the installer of Windows 11 wants a chip (TPM) and a check of what
// starts that this PC does not have. Microsoft's own switches for tests turn these two
// questions off. Everything else it asks as usual. And when a battery says that it is almost
// empty, it is to switch itself off: on a PC that cannot hibernate it would do nothing
// (see Battery in the package pc).
var usualAnswers = []byte(`<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend">
  <settings pass="windowsPE">
    <component name="Microsoft-Windows-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add"><Order>1</Order><Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassTPMCheck /t REG_DWORD /d 1 /f</Path></RunSynchronousCommand>
        <RunSynchronousCommand wcm:action="add"><Order>2</Order><Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f</Path></RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
  <settings pass="specialize">
    <component name="Microsoft-Windows-Deployment" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add"><Order>1</Order><Path>powercfg /setdcvalueindex SCHEME_BALANCED SUB_BATTERY BATACTIONCRIT 3</Path></RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
</unattend>
`)
