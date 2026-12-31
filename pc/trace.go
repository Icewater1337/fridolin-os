package pc

import (
	"bytes"
	"fmt"
	"strings"
)

// For whoever looks for a mistake: where a processor of a machine is, by the names that
// the machine's own programs carry. Windows' files name the functions that others may
// call; the nearest one before a place says a lot. Nothing here changes the machine, and
// nothing in it is believed: whatever does not fit ends the search.

// see reads memory by the machine's own addresses.
func (m *Machine) see(r *Registers, at uint64, n int) []byte {
	b := make([]byte, 0, n)
	for len(b) < n {
		p, ok := m.physical(r, at+uint64(len(b)))
		if !ok {
			return nil
		}
		k := min(n-len(b), int(4096-p&4095))
		part := m.At(p, uint64(k))
		if part == nil {
			return nil
		}
		b = append(b, part...)
	}
	return b
}

type program struct {
	from, size uint64
	name       string
	places     map[uint32]string
}

// programAt finds the file that an address belongs to.
func (m *Machine) programAt(r *Registers, at uint64) *program {
	for page := at &^ 4095; at-page < 32<<20 && page != 0; page -= 4096 {
		h := m.see(r, page, 1024)
		if h == nil || h[0] != 'M' || h[1] != 'Z' {
			continue
		}
		e := take(h[0x3c:], 4)
		if e > 700 || !bytes.Equal(h[e:e+4], []byte("PE\x00\x00")) || take(h[e+24:], 2) != 0x20b {
			continue
		}
		p := &program{from: page, size: take(h[e+24+56:], 4), name: "?", places: map[uint32]string{}}
		if at-page >= p.size {
			return nil
		}
		text := func(at uint64) string {
			b := m.see(r, page+at, 64)
			n := bytes.IndexByte(b, 0)
			if n < 0 {
				return "?"
			}
			for _, c := range b[:n] {
				if c < ' ' || c > '~' {
					return "?"
				}
			}
			return string(b[:n])
		}
		// Every file also says how the file with its symbols is called: a driver has no
		// functions for others, and its list may be out of memory.
		if d := m.see(r, page+take(h[e+24+160:], 4), 28); d != nil && take(d[12:], 4) == 2 {
			if n := text(take(d[20:], 4) + 24); n != "?" {
				p.name = n[strings.LastIndexByte(n, '\\')+1:]
			}
		}
		d := m.see(r, page+take(h[e+24+112:], 4), 40)
		if d == nil || take(h[e+24+112:], 4) == 0 {
			return p
		}
		if n := text(take(d[12:], 4)); n != "?" {
			p.name = n
		}
		n, funcs, names, numbers := take(d[24:], 4), page+take(d[28:], 4), page+take(d[32:], 4), page+take(d[36:], 4)
		for i := range min(n, 20000) {
			a, o := m.see(r, names+4*i, 4), m.see(r, numbers+2*i, 2)
			if a == nil || o == nil {
				continue
			}
			if f := m.see(r, funcs+4*take(o, 2), 4); f != nil {
				p.places[uint32(take(f, 4))] = text(take(a, 4))
			}
		}
		return p
	}
	return nil
}

// Trace names where a processor is, and what on its stack looks like the way there.
func (m *Machine) Trace(r *Registers) (l []string) {
	if r[atEFER]>>10&1 == 0 || r[atCR0]>>31&1 == 0 {
		return nil
	}
	var known []*program
	name := func(at uint64) string {
		if at>>47 != 1<<17-1 {
			return ""
		}
		var p *program
		for _, k := range known {
			if at-k.from < k.size {
				p = k
			}
		}
		if p == nil {
			if p = m.programAt(r, at); p == nil || len(known) > 30 {
				return ""
			}
			known = append(known, p)
		}
		near, best := "", uint32(0)
		for a, n := range p.places {
			if a <= uint32(at-p.from) && a >= best {
				near, best = n, a
			}
		}
		return fmt.Sprintf("%s+%x %s+%x", p.name, at-p.from, near, uint32(at-p.from)-best)
	}
	if n := name(r[atIP]); n != "" {
		l = append(l, "at "+n)
	}
	if code := m.see(r, r[atIP]-16, 40); code != nil {
		l = append(l, fmt.Sprintf("code % x | % x", code[:16], code[16:]))
	}
	for i := range uint64(400) {
		b := m.see(r, r[atRegs+rsp]+8*i, 8)
		if b == nil || len(l) > 40 {
			break
		}
		// What a call has left behind has a call before it.
		at := take(b, 8)
		if at>>47 != 1<<17-1 {
			continue
		}
		c := m.see(r, at-7, 7)
		if c == nil || c[2] != 0xe8 && c[0] != 0xff && c[1] != 0xff && c[4] != 0xff && c[5] != 0xff && c[0] != 0x48 {
			continue
		}
		if n := name(at); n != "" {
			l = append(l, fmt.Sprintf("+%03x %s", 8*i, n))
		}
	}
	return l
}
