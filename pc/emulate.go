package pc

import (
	"errors"
	"math/bits"
)

// An instruction of the machine touched a device. Which one, and what it wanted,
// only the instruction says: it is read from the machine's memory, through its own
// page tables, and done in its place. Compilers and people use few kinds of them for
// devices. One that is not here ends the machine with a line that shows it.

var errUnknown = errors.New("an instruction that is not known here")
var errGone = errors.New("the instruction is not there any more")

type code struct {
	r      *Registers
	m      *Machine
	b      [15]byte
	have   int
	at     int
	wide   bool // 64 bits
	op     int  // bytes of an operand
	addr   int  // bytes of an address
	rex    byte
	repeat byte // f2, f3 or 0
	seg    int  // -1: the usual one
}

const (
	inES = iota
	inCS
	inSS
	inDS
	inFS
	inGS
)

func (c *code) next() byte {
	c.at++
	if c.at > c.have {
		panic(errGone)
	}
	return c.b[c.at-1]
}
func (c *code) number(size int) uint64 {
	var v uint64
	for i := range size {
		v |= uint64(c.next()) << (8 * i)
	}
	return v
}
func signed(v uint64, size int) uint64 {
	s := 64 - 8*uint(size)
	return uint64(int64(v<<s) >> s)
}

// base of a segment. With 64 bits only two of them have one.
func (c *code) base(usual int) uint64 {
	s := usual
	if c.seg >= 0 && usual != inES {
		s = c.seg
	}
	if c.wide && s != inFS && s != inGS {
		return 0
	}
	return c.r[atBases+s]
}

// physical finds an address through the machine's page tables. False: nothing there.
func (m *Machine) physical(r *Registers, va uint64) (uint64, bool) {
	entry := func(at uint64, size int) uint64 {
		if b := m.At(at, uint64(size)); b != nil {
			return take(b, size)
		}
		return 0
	}
	const frame = 0x000f_ffff_ffff_f000
	switch {
	case r[atCR0]>>31&1 == 0:
		return va, true
	case r[atCR4]>>5&1 == 0:
		e := entry(r[atCR3]&0xffff_f000+va>>22&0x3ff*4, 4)
		if e&1 == 0 {
			return 0, false
		}
		if e&0x80 != 0 && r[atCR4]>>4&1 != 0 {
			return e&0xffc0_0000 | e>>13&0xff<<32 | va&0x3f_ffff, true
		}
		if e = entry(e&0xffff_f000+va>>12&0x3ff*4, 4); e&1 == 0 {
			return 0, false
		}
		return e&0xffff_f000 | va&0xfff, true
	}
	table, level := r[atCR3]&frame, 3
	if r[atEFER]>>10&1 == 0 {
		e := entry(r[atCR3]&0xffff_ffe0+va>>30&3*8, 8)
		if e&1 == 0 {
			return 0, false
		}
		table, level = e&frame, 1
	} else if r[atCR4]>>12&1 != 0 {
		level = 4
	}
	for ; ; level-- {
		shift := 12 + 9*uint(level)
		e := entry(table+va>>shift&0x1ff*8, 8)
		if e&1 == 0 {
			return 0, false
		}
		if level == 0 || level < 3 && e&0x80 != 0 {
			in := uint64(1)<<shift - 1
			return e&frame&^in | va&in, true
		}
		table = e & frame
	}
}

// fetch reads the instruction, which may lie on two pages.
func (c *code) fetch() {
	ip := c.r[atIP]
	if !c.wide {
		ip = (ip + c.r[atBases+inCS]) & 0xffff_ffff
	}
	for c.have < len(c.b) {
		va := ip + uint64(c.have)
		pa, ok := c.m.physical(c.r, va)
		if !ok {
			return
		}
		n := min(uint64(len(c.b)-c.have), 0x1000-va&0xfff)
		b := c.m.At(pa, n)
		if b == nil {
			// The firmware's code is no ordinary memory.
			if b = c.m.board.code(pa, n); b == nil {
				return
			}
		}
		c.have += copy(c.b[c.have:], b)
	}
}

func (c *code) prefixes() {
	kind := c.r[atKind]
	long := c.r[atEFER]>>10&1 != 0
	c.wide = long && kind>>9&1 != 0
	c.op, c.addr, c.seg = 4, 4, -1
	switch {
	case c.wide:
		c.addr = 8
	case kind>>10&1 == 0:
		c.op, c.addr = 2, 2
	}
	c.fetch()
	op, addr := c.op, c.addr
	for {
		switch b := c.next(); b {
		case 0x66:
			c.op = 6 - op
		case 0x67:
			c.addr = map[int]int{8: 4, 4: 2, 2: 4}[addr]
		case 0xf2, 0xf3:
			c.repeat = b
		case 0xf0:
		case 0x26, 0x2e, 0x36, 0x3e:
			c.seg = int(b>>3) & 3
		case 0x64, 0x65:
			c.seg = int(b - 0x60)
		default:
			if c.wide && b&0xf0 == 0x40 {
				c.rex = b
				if b&8 != 0 {
					c.op = 8
				}
				return
			}
			c.at--
			return
		}
	}
}

func (c *code) reg(n, size int) uint64 {
	if size == 1 && c.rex == 0 && n >= 4 && n < 8 {
		return c.r[atRegs+n-4] >> 8 & 0xff
	}
	return c.r[atRegs+n] & ones(size)
}
func (c *code) setReg(n, size int, v uint64) {
	p := &c.r[atRegs+n]
	switch {
	case size == 1 && c.rex == 0 && n >= 4 && n < 8:
		p = &c.r[atRegs+n-4]
		*p = *p&^0xff00 | v&0xff<<8
	case size == 4:
		*p = v & 0xffff_ffff
	default:
		*p = *p&^ones(size) | v&ones(size)
	}
}

// operand passes over what names the place in memory; the place itself is known,
// it was touched. It returns the number of the register beside it.
func (c *code) operand() (reg int) {
	b := c.next()
	mod, rm := b>>6, b&7
	reg = int(b>>3&7) | int(c.rex&4)<<1
	if mod == 3 {
		panic(errGone) // no place in memory at all: somebody changed it meanwhile
	}
	if c.addr == 2 {
		switch {
		case mod == 1:
			c.next()
		case mod == 2 || rm == 6:
			c.number(2)
		}
		return
	}
	if rm == 4 {
		rm = c.next() & 7
	}
	switch {
	case mod == 1:
		c.next()
	case mod == 2 || rm == 5 && mod == 0:
		c.number(4)
	}
	return
}

const (
	flagC = 1 << 0
	flagP = 1 << 2
	flagA = 1 << 4
	flagZ = 1 << 6
	flagS = 1 << 7
	flagD = 1 << 10
	flagO = 1 << 11
)

func (c *code) flags(set, of uint64) {
	c.r[atFlags] = c.r[atFlags]&^of | set&of
}

// result sets the flags that say what a number is like.
func (c *code) result(v uint64, size int, more uint64) {
	v &= ones(size)
	f := more
	if v == 0 {
		f |= flagZ
	}
	if v>>(8*size-1)&1 != 0 {
		f |= flagS
	}
	if bits.OnesCount8(uint8(v))%2 == 0 {
		f |= flagP
	}
	c.flags(f, flagC|flagP|flagA|flagZ|flagS|flagO)
}

// calculate does one of the eight basic operations, in the order of their numbers.
func (c *code) calculate(kind int, a, b uint64, size int) uint64 {
	a, b = a&ones(size), b&ones(size)
	top := uint(8*size - 1)
	carry := c.r[atFlags] & flagC
	var v, f uint64
	switch kind {
	case 0, 2: // add, with carry
		if kind == 0 {
			carry = 0
		}
		var over uint64
		v, over = bits.Add64(a, b, carry)
		if size < 8 {
			over = v >> (top + 1) & 1
		}
		f = over*flagC | (a^b^v)&flagA | (a^v)&(b^v)>>top&1*flagO
	case 1, 4, 6: // or, and, xor
		v = map[int]uint64{1: a | b, 4: a & b, 6: a ^ b}[kind]
	default: // subtract with borrow, subtract, compare
		if kind != 3 {
			carry = 0
		}
		var under uint64
		v, under = bits.Sub64(a, b, carry)
		f = under*flagC | (a^b^v)&flagA | (a^b)&(a^v)>>top&1*flagO
	}
	c.result(v, size, f)
	return v & ones(size)
}

// touch does the instruction that touched this address.
func (m *Machine) touch(r *Registers, at uint64) (err error) {
	c := &code{r: r, m: m}
	keep := *r
	defer func() {
		if p := recover(); p != nil {
			e, ok := p.(error)
			if !ok || e != errGone && e != errUnknown {
				panic(p)
			}
			*r = keep
			if e == errGone {
				return // it starts again and finds what is there now
			}
			m.Log("the instruction % x", c.b[:c.have])
			err = e
		}
	}()
	c.prefixes()
	cpu := int(r[atCPU])
	load := func(size int) uint64 { return m.load(cpu, at, size) }
	store := func(size int, v uint64) { m.store(cpu, at, size, v) }
	op := int(c.next())
	size := c.op
	if op&1 == 0 {
		size = 1
	}
	// The newer spellings of instructions for wide registers.
	lead := map[int]int{0xc5: 1, 0xc4: 2, 0x62: 3}[op]
	if op == 0x0f || c.wide && lead > 0 {
		for range lead {
			c.next()
		}
		op = 0x0f00 | int(c.next())
	}
	// How much of a number beside the instruction there is.
	short := min(size, 4)
	switch {
	case op == 0x88 || op == 0x89:
		store(size, c.reg(c.operand(), size))
	case op == 0x8a || op == 0x8b:
		reg := c.operand()
		c.setReg(reg, size, load(size))
	case op == 0xa0 || op == 0xa1:
		c.number(c.addr)
		c.setReg(rax, size, load(size))
	case op == 0xa2 || op == 0xa3:
		c.number(c.addr)
		store(size, c.reg(rax, size))
	case op == 0xc6 || op == 0xc7:
		c.operand()
		store(size, signed(c.number(short), short))
	case op == 0x0fb6 || op == 0x0fb7 || op == 0x0fbe || op == 0x0fbf || op == 0x63 && c.wide:
		reg, from := c.operand(), 1+op&1
		if op == 0x63 {
			from = 4
		}
		v := load(from)
		if op != 0x0fb6 && op != 0x0fb7 {
			v = signed(v, from)
		}
		c.setReg(reg, c.op, v)
	case op == 0x0fc3:
		store(c.op, c.reg(c.operand(), c.op))
	case op < 0x40 && op&7 < 4:
		reg := c.operand()
		kind, a, b := op>>3, load(size), c.reg(reg, size)
		if op&2 != 0 {
			if v := c.calculate(kind, b, a, size); kind != 7 {
				c.setReg(reg, size, v)
			}
		} else if v := c.calculate(kind, a, b, size); kind != 7 {
			store(size, v)
		}
	case op >= 0x80 && op <= 0x83 && op != 0x82:
		kind := c.operand() & 7
		var b uint64
		if op == 0x81 {
			b = signed(c.number(short), short)
		} else {
			b = signed(c.number(1), 1)
		}
		if v := c.calculate(kind, load(size), b, size); kind != 7 {
			store(size, v)
		}
	case op == 0x84 || op == 0x85:
		c.calculate(4, load(size), c.reg(c.operand(), size), size)
	case op == 0x86 || op == 0x87:
		reg := c.operand()
		v := load(size)
		store(size, c.reg(reg, size))
		c.setReg(reg, size, v)
	case op == 0xf6 || op == 0xf7:
		switch kind := c.operand() & 7; kind {
		case 0, 1:
			c.calculate(4, load(size), signed(c.number(short), short), size)
		case 2:
			store(size, ^load(size))
		case 3:
			store(size, c.calculate(5, 0, load(size), size))
		default:
			panic(errUnknown)
		}
	case op == 0xfe || op == 0xff:
		kind := c.operand() & 7
		if kind > 1 {
			panic(errUnknown)
		}
		carry := r[atFlags] & flagC
		store(size, c.calculate([]int{0, 5}[kind], load(size), 1, size))
		c.flags(carry, flagC)
	case op == 0x0fa3 || op == 0x0fab || op == 0x0fb3 || op == 0x0fbb || op == 0x0fba:
		reg := c.operand()
		kind, n := op>>3&3, uint64(0)
		if op == 0x0fba {
			if reg&4 == 0 {
				panic(errUnknown)
			}
			kind, n = reg&3, c.number(1)
		} else {
			n = c.reg(reg, c.op)
		}
		n %= uint64(8 * c.op)
		v := load(c.op)
		c.flags(v>>n&1, flagC)
		switch kind {
		case 1:
			store(c.op, v|1<<n)
		case 2:
			store(c.op, v&^(1<<n))
		case 3:
			store(c.op, v^1<<n)
		}
	case op == 0x0fb0 || op == 0x0fb1:
		reg := c.operand()
		v := load(size)
		if c.calculate(7, c.reg(rax, size), v, size); r[atFlags]&flagZ != 0 {
			store(size, c.reg(reg, size))
		} else {
			c.setReg(rax, size, v)
		}
	case op == 0x0fc0 || op == 0x0fc1:
		reg := c.operand()
		v := load(size)
		store(size, c.calculate(0, v, c.reg(reg, size), size))
		c.setReg(reg, size, v)
	case op >= 0xa4 && op <= 0xa5 || op >= 0xaa && op <= 0xad:
		if !c.many(size, func(from, to uint64) bool {
			switch op &^ 1 {
			case 0xa4:
				a, ok := m.physical(r, from)
				b, ok2 := m.physical(r, to)
				if !ok || !ok2 {
					return false
				}
				m.store(cpu, b, size, m.load(cpu, a, size))
			case 0xaa:
				b, ok := m.physical(r, to)
				if !ok {
					return false
				}
				m.store(cpu, b, size, c.reg(rax, size))
			default:
				a, ok := m.physical(r, from)
				if !ok {
					return false
				}
				c.setReg(rax, size, m.load(cpu, a, size))
			}
			return true
		}, op&^1 != 0xaa, op&^1 != 0xac) {
			r[atChange] = 1
			return nil
		}
	case widest[op]:
		// 16 bytes and more at once, which our devices do not know. But the screen is
		// drawn with them, by one processor, while another one has switched the screen's
		// memory off for a moment: then they go nowhere, as in a real PC.
		if m.Screen != nil && m.Screen.covers(at) {
			return nil // it is on again
		}
		if m.At(at, 1) != nil || m.memory.find(at) != nil {
			panic(errUnknown)
		}
		c.operand()
	default:
		panic(errUnknown)
	}
	c.leave()
	return nil
}

// widest are the moves between memory and the wide registers, without a number behind.
var widest = map[int]bool{0x0f10: true, 0x0f11: true, 0x0f12: true, 0x0f13: true, 0x0f16: true, 0x0f17: true, 0x0f28: true, 0x0f29: true, 0x0f2b: true,
	0x0f6e: true, 0x0f6f: true, 0x0f7e: true, 0x0f7f: true, 0x0fd6: true, 0x0fe7: true}

// leave goes on behind the instruction.
func (c *code) leave() {
	ip := c.r[atIP] + uint64(c.at)
	if !c.wide {
		ip &= 0xffff_ffff
	}
	c.r[atIP], c.r[atChange] = ip, 1
}

// many does an instruction that repeats itself, and moves its registers on. Not all at
// once: the machine wants its interrupts meanwhile. False: there is more to do, or a
// page is missing; then it starts again and the processor sees what is wrong.
func (c *code) many(size int, one func(from, to uint64) bool, useFrom, useTo bool) bool {
	step := uint64(size)
	if c.r[atFlags]&flagD != 0 {
		step = -step
	}
	for range 4096 {
		if c.repeat != 0 && c.reg(rcx, c.addr) == 0 {
			return true
		}
		if !one(c.reg(rsi, c.addr)+c.base(inDS), c.reg(rdi, c.addr)+c.base(inES)) {
			return false
		}
		if useFrom {
			c.setReg(rsi, c.addr, c.reg(rsi, c.addr)+step)
		}
		if useTo {
			c.setReg(rdi, c.addr, c.reg(rdi, c.addr)+step)
		}
		if c.repeat == 0 {
			return true
		}
		c.setReg(rcx, c.addr, c.reg(rcx, c.addr)-1)
	}
	return c.reg(rcx, c.addr) == 0
}

// port does an instruction for a port. The processor has told all about it, but for
// the ones that repeat themselves.
func (m *Machine) port(r *Registers) error {
	n, kind := r[atWhat]&0xffff, r[atA]
	in, size := kind&1 != 0, int(kind>>4&7)
	if size != 1 && size != 2 && size != 4 {
		return errUnknown
	}
	one := func(v uint64) uint64 {
		p := m.ports.find(n)
		if p == nil || n-p.from+uint64(size) > p.size {
			return ones(size)
		}
		if in {
			return p.get(n-p.from, size) & ones(size)
		}
		p.set(n-p.from, size, v&ones(size))
		return 0
	}
	if kind&4 == 0 {
		if in {
			c := code{r: r, rex: 1}
			c.setReg(rax, size, one(0))
		} else {
			one(r[atRegs+rax])
		}
		r[atIP], r[atChange] = r[atB], 1
		return nil
	}
	c := &code{r: r, m: m, seg: -1}
	var err error
	func() {
		defer func() {
			if p := recover(); p != nil {
				if e, ok := p.(error); !ok || e != errGone {
					panic(p)
				}
				err = errGone
			}
		}()
		c.prefixes()
	}()
	if err != nil {
		return nil
	}
	if done := c.many(size, func(from, to uint64) bool {
		va := from
		if in {
			va = to
		}
		pa, ok := m.physical(r, va)
		if !ok {
			return false
		}
		if in {
			m.store(int(r[atCPU]), pa, size, one(0))
		} else {
			one(m.load(int(r[atCPU]), pa, size))
		}
		return true
	}, !in, in); done {
		r[atIP] = r[atB]
	}
	r[atChange] = 1
	return nil
}
