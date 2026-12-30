package pc

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"slices"
	"strings"
	"sync"
	"time"
)

// What the PC says about itself. The firmware asks for it at two ports, as QEMU's
// has it: files with names. Among them are the tables that ACPI and SMBIOS describe
// for the system that starts, and a list of what the firmware has to fill in.

type files struct {
	m    *Machine
	mu   sync.Mutex
	pick uint16
	at   int
	all  map[uint16][]byte
	dir  []string
	aim  uint64 // where the next order lies
}

const firstFile = 0x20

func (f *files) add(name string, b []byte) {
	f.all[firstFile+uint16(len(f.dir))] = b
	f.dir = append(f.dir, name)
	d := binary.BigEndian.AppendUint32(nil, uint32(len(f.dir)))
	for i, n := range f.dir {
		k := firstFile + uint16(i)
		d = binary.BigEndian.AppendUint32(d, uint32(len(f.all[k])))
		d = binary.BigEndian.AppendUint16(d, k)
		d = append(d, 0, 0)
		d = append(d, append([]byte(n), make([]byte, 56-len(n))...)...)
	}
	f.all[0x19] = d
}
func (f *files) next() byte {
	b := f.all[f.pick&0x3fff]
	f.at++
	if f.at > len(b) {
		return 0
	}
	return b[f.at-1]
}
func (f *files) get(at uint64, size int) uint64 {
	f.mu.Lock()
	defer f.mu.Unlock()
	switch {
	case at == 1:
		return uint64(f.next())
	case at >= 4: // "QEMU CFG", first letter first
		return part(0x4746_4320_554d_4551, at-4, size)
	}
	return 0
}
func (f *files) set(at uint64, size int, v uint64) {
	f.mu.Lock()
	defer f.mu.Unlock()
	turn := func(v uint64) uint64 {
		var b [8]byte
		binary.LittleEndian.PutUint64(b[:], v<<(64-8*uint(size)))
		return binary.BigEndian.Uint64(b[:])
	}
	switch {
	case at == 0 && size == 2:
		f.pick, f.at = uint16(v), 0
	case at == 4 && size == 4:
		f.aim = turn(v) << 32
	case at == 4 && size == 8:
		f.aim = turn(v)
		f.order()
	case at == 8 && size == 4:
		f.aim = f.aim&^0xffff_ffff | turn(v)
		f.order()
	}
}

// order: what to do and with which memory lies in the memory itself.
func (f *files) order() {
	o := f.m.At(f.aim, 16)
	f.aim = 0
	if o == nil {
		return
	}
	what, long, to := binary.BigEndian.Uint32(o), binary.BigEndian.Uint32(o[4:]), binary.BigEndian.Uint64(o[8:])
	if what&8 != 0 {
		f.pick, f.at = uint16(what>>16), 0
	}
	var bad uint32
	switch {
	case what&2 != 0:
		if b := f.m.At(to, uint64(long)); b != nil {
			for i := range b {
				b[i] = f.next()
			}
		} else if long > 0 {
			bad = 1
		}
	case what&4 != 0:
		f.at = min(f.at+int(long), 1<<30)
	case what&16 != 0:
		bad = 1 // nothing here can be written
	}
	binary.BigEndian.PutUint32(o, bad)
}

func le(v ...any) []byte {
	var b bytes.Buffer
	for _, x := range v {
		switch x := x.(type) {
		case string:
			b.WriteString(x)
		case []byte:
			b.Write(x)
		default:
			binary.Write(&b, binary.LittleEndian, x)
		}
	}
	return b.Bytes()
}

// ---- the language in which ACPI describes devices ----

func amlLength(body []byte) []byte {
	n := len(body)
	switch {
	case n+1 < 0x40:
		return []byte{byte(n + 1)}
	case n+2 < 0x1000:
		n += 2
		return []byte{0x40 | byte(n&15), byte(n >> 4)}
	default:
		n += 3
		return []byte{0x80 | byte(n&15), byte(n >> 4), byte(n >> 12)}
	}
}
func amlInt(v uint32) []byte {
	switch {
	case v == 0 || v == 1:
		return []byte{byte(v)}
	case v < 0x100:
		return []byte{0x0a, byte(v)}
	case v < 0x10000:
		return le(byte(0x0b), uint16(v))
	}
	return le(byte(0x0c), v)
}
func amlName(name string, value []byte) []byte { return le(byte(8), name, value) }
func amlBuffer(b []byte) []byte {
	body := le(amlInt(uint32(len(b))), b)
	return le(byte(0x11), amlLength(body), body)
}
func amlPackage(v ...uint32) []byte {
	body := []byte{byte(len(v))}
	for _, x := range v {
		body = append(body, amlInt(x)...)
	}
	return le(byte(0x12), amlLength(body), body)
}
func amlScope(name string, in ...[]byte) []byte {
	body := le(name, slices.Concat(in...))
	return le(byte(0x10), amlLength(body), body)
}
func amlDevice(name string, in ...[]byte) []byte {
	body := le(name, slices.Concat(in...))
	return le([]byte{0x5b, 0x82}, amlLength(body), body)
}

// amlKind is the short form of a name like PNP0A08.
func amlKind(s string) []byte {
	var n uint32
	fmt.Sscanf(s[3:], "%x", &n)
	v := uint32(s[0]-0x40)<<26 | uint32(s[1]-0x40)<<21 | uint32(s[2]-0x40)<<16 | n
	return binary.BigEndian.AppendUint32([]byte{0x0c}, v)
}

// Places that a device has.
func placeRange(kind byte, flags byte, from, to uint32) []byte {
	if kind == 0 {
		return le(byte(0x87), uint16(23), kind, byte(0x0c), flags, uint32(0), from, to, uint32(0), to-from+1)
	}
	return le(byte(0x88), uint16(13), kind, byte(0x0c), flags, uint16(0), uint16(from), uint16(to), uint16(0), uint16(to-from+1))
}
func placePorts(from uint16, n byte) []byte {
	return le(byte(0x47), byte(1), from, from, byte(1), n)
}
func placeMemory(from, size uint32) []byte { return le(byte(0x86), uint16(9), byte(1), from, size) }

var placeEnd = []byte{0x79, 0}

func (m *Machine) devices() []byte {
	var cpus []byte
	for i := range m.CPUs {
		cpus = append(cpus, amlDevice(fmt.Sprintf("C%03X", i), amlName("_HID", le(byte(0x0d), "ACPI0007", byte(0))), amlName("_UID", amlInt(uint32(i))))...)
	}
	// All that the system wants to manage of the bus it may.
	may := le("_OSC", byte(4), []byte{0xa4, 0x6b})
	bus := amlDevice("PCI0",
		amlName("_HID", amlKind("PNP0A08")), amlName("_CID", amlKind("PNP0A03")), amlName("_UID", amlInt(0)),
		amlName("_CCA", amlInt(1)),
		amlName("_CRS", amlBuffer(slices.Concat(
			placeRange(2, 0, 0, 0xff),
			placePorts(0xcf8, 8),
			placeRange(1, 3, 0, 0xcf7),
			placeRange(1, 3, 0xd00, 0xffff),
			placeRange(0, 1, 0xa_0000, 0xb_ffff), // which a VGA card claims
			placeRange(0, 1, hole, ecamPlace-1),
			placeEnd))),
		le(byte(0x14), amlLength(may), may),
		amlDevice("SBRG", amlName("_ADR", amlInt(0x1f_0000)),
			amlDevice("RTC0", amlName("_HID", amlKind("PNP0B00")), amlName("_CRS", amlBuffer(slices.Concat(placePorts(0x70, 2), placeEnd))))))
	taken := amlDevice("MBRD", amlName("_HID", amlKind("PNP0C02")), amlName("_UID", amlInt(1)),
		amlName("_CRS", amlBuffer(slices.Concat(placeMemory(ecamPlace, ecamSize), placePorts(powerPorts, 0x80), placePorts(0x510, 12), placeEnd))))
	return slices.Concat(amlScope("\\_SB_", cpus, bus, taken), amlName("\\_S5_", amlPackage(5, 5, 0, 0)))
}

// ---- the tables ----

func (m *Machine) describe() error {
	f := &m.board.files
	f.all = map[uint16][]byte{
		0x00: []byte("QEMU"),
		0x01: {3, 0, 0, 0}, // by the port, and by orders
		0x03: le(m.Config.Memory),
		0x05: le(uint16(m.CPUs)),
		0x0f: le(uint16(m.CPUs)),
	}
	// Memory: ordinary, but for what the board has.
	ram := le(uint64(0), m.Low(), uint32(1))
	if m.Config.Memory > hole {
		ram = append(ram, le(uint64(fourGB), m.Config.Memory-hole, uint32(1))...)
	}
	f.add("etc/e820", ram)

	var all, orders []byte
	order := func(kind uint32, v ...any) {
		b := le(append([]any{kind}, v...)...)
		orders = append(orders, append(b, make([]byte, 128-len(b))...)...)
	}
	name := func(s string) []byte { return append([]byte(s), make([]byte, 56-len(s))...) }
	const tables, root = "etc/acpi/tables", "etc/acpi/rsdp"
	order(1, name(root), uint32(16), byte(2))
	order(1, name(tables), uint32(64), byte(1))
	place := func(b []byte) int {
		for len(all)%64 != 0 {
			all = append(all, 0)
		}
		all = append(all, b...)
		return len(all) - len(b)
	}
	table := func(sign string, version byte, body []byte) int {
		b := le(sign, uint32(36+len(body)), version, byte(0), "FRIDOS", "FRIDOLIN", uint32(1), "FRID", uint32(1), body)
		at := place(b)
		return at
	}
	sum := func(at int) {
		n := binary.LittleEndian.Uint32(all[at+4:])
		order(3, name(tables), uint32(at+9), uint32(at), n)
	}
	// A number in a table that is the place of another one.
	points := func(at, size, to int) {
		b := all[at : at+size]
		for i := range b {
			b[i] = byte(uint64(to) >> (8 * i))
		}
		order(2, name(tables), name(tables), uint32(at), byte(size))
	}
	facs := place(le("FACS", uint32(64), make([]byte, 24), byte(2), make([]byte, 31)))
	dsdt := table("DSDT", 2, m.devices())
	sum(dsdt)

	fadt := make([]byte, 276-36)
	set := func(at int, v any) { copy(fadt[at-36:], le(v)) }
	port := func(at int, where, size uint64) {
		set(at, le(byte(1), byte(8*size), byte(0), byte(map[uint64]int{1: 1, 2: 2, 4: 3}[size]), where))
	}
	set(45, byte(1)) // a computer on a desk
	set(46, uint16(powerLine))
	set(56, uint32(powerPorts))
	set(64, uint32(powerPorts+4))
	set(76, uint32(powerPorts+8))
	set(88, []byte{4, 2, 0, 4})
	set(96, uint16(101)) // no deeper sleep of processors
	set(98, uint16(1001))
	set(108, byte(0x32)) // where the clock has the century
	set(109, uint16(0))  // no old chips, nor a keyboard on the board
	set(112, uint32(1|1<<2|1<<5|1<<6|1<<8|1<<10))
	port(116, 0xcf9, 1)
	set(128, byte(0x0e))
	set(131, byte(3))
	port(148, powerPorts, 4)
	port(172, powerPorts+4, 2)
	port(208, powerPorts+8, 4)
	at := table("FACP", 6, fadt)
	points(at+36, 4, facs)
	points(at+40, 4, dsdt)
	points(at+140, 8, dsdt)
	sum(at)

	madt := le(uint32(apicPlace), uint32(0))
	for i := range m.CPUs {
		madt = append(madt, le(byte(0), byte(8), byte(i), byte(i), uint32(1))...)
	}
	madt = append(madt, le(byte(1), byte(12), byte(0), byte(0), uint32(lineChip), uint32(0),
		byte(2), byte(10), byte(0), byte(powerLine), uint32(powerLine), uint16(0xd),
		byte(4), byte(6), byte(0xff), uint16(0), byte(1))...)
	apic := table("APIC", 3, madt)
	sum(apic)
	mcfg := table("MCFG", 1, le(uint64(0), uint64(ecamPlace), uint16(0), byte(0), byte(0xff), uint32(0)))
	sum(mcfg)
	// To Windows: clock and timer are imitated well, no need to read them twice.
	waet := table("WAET", 1, le(uint32(3)))
	sum(waet)
	list := []int{at, apic, mcfg, waet}
	xsdt := table("XSDT", 1, make([]byte, 8*len(list)))
	for i, t := range list {
		points(xsdt+36+8*i, 8, t)
	}
	sum(xsdt)
	rsdp := le("RSD PTR ", byte(0), "FRIDOS", byte(2), uint32(0), uint32(36), uint64(xsdt), byte(0), []byte{0, 0, 0})
	order(2, name(root), name(tables), uint32(24), byte(8))
	order(3, name(root), uint32(8), uint32(0), uint32(20))
	order(3, name(root), uint32(32), uint32(0), uint32(36))
	f.add(tables, all)
	f.add(root, rsdp)
	f.add("etc/table-loader", orders)

	entry, more := m.about()
	f.add("etc/smbios/smbios-anchor", entry)
	f.add("etc/smbios/smbios-tables", more)
	return nil
}

// about is what programs show as the maker and kind of the computer.
func (m *Machine) about() (entry, all []byte) {
	n := uint16(0)
	add := func(kind byte, body []byte, words ...string) uint16 {
		all = append(all, le(kind, byte(4+len(body)), 0x100+n, body)...)
		for _, w := range words {
			all = append(all, append([]byte(w), 0)...)
		}
		if len(words) == 0 {
			all = append(all, 0)
		}
		all = append(all, 0)
		n++
		return 0x100 + n - 1
	}
	add(0, le(byte(1), byte(2), uint16(0), byte(3), byte(0), uint64(8), byte(0), byte(0xd), byte(1), byte(0), byte(0xff), byte(0xff)),
		"fridolin-os", "1.0", time.Date(2026, 12, 30, 0, 0, 0, 0, time.UTC).Format("01/02/2006"))
	id := make([]byte, 16)
	copy(id, m.Serial)
	add(1, le(byte(1), byte(2), byte(3), byte(4), id, byte(6), byte(0), byte(0)), "fridolin-os", "Virtual PC", "1", cmpOr(m.Serial, "0"))
	add(3, le(byte(1), byte(3), byte(2), byte(3), byte(0), byte(3), byte(3), byte(3), byte(2), uint32(0), byte(0), byte(1), byte(0), byte(0)), "fridolin-os", "1", "0")
	add(4, le(byte(1), byte(3), byte(2), byte(2), uint64(0), byte(3), byte(0), uint16(0), uint16(2000), uint16(2000), byte(0x41), byte(1),
		uint16(0xffff), uint16(0xffff), uint16(0xffff), byte(0), byte(0), byte(0), byte(m.CPUs), byte(m.CPUs), byte(m.CPUs), uint16(4), uint16(2)), "CPU 0", "fridolin-os", "1")
	mb := m.Config.Memory >> 20
	array := add(16, le(byte(1), byte(3), byte(6), uint32(m.Config.Memory>>10&0x7fff_ffff), uint16(0xfffe), uint16(1)))
	size, large := uint16(mb), uint32(0)
	if mb >= 0x7fff {
		size, large = 0x7fff, uint32(mb)
	}
	add(17, le(array, uint16(0xfffe), uint16(64), uint16(64), size, byte(9), byte(0), byte(1), byte(0), byte(7), uint16(2), uint16(0), byte(2), byte(0), byte(0), byte(0), byte(0), large, uint16(0)), "DIMM 0", "fridolin-os")
	add(19, le(uint32(0), uint32(m.Config.Memory>>10-1), array, byte(1)))
	add(32, le(make([]byte, 6), byte(0)))
	add(127, nil)
	entry = le("_SM3_", byte(0), byte(24), byte(3), byte(0), byte(0), byte(1), byte(0), uint32(len(all)), uint64(0))
	var s byte
	for _, b := range entry {
		s += b
	}
	entry[5] = -s
	return entry, all
}
func cmpOr(a, b string) string {
	if strings.TrimSpace(a) != "" {
		return a
	}
	return b
}
