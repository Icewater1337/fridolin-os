package main

import (
	"bytes"
	"crypto/ed25519"
	"debug/elf"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"

	"fridolin-os/parts"
)

// replace writes a file anew, and leaves the old one alone if that fails.
func replace(name string, write func(*os.File) error) {
	f, err := os.Create(name + ".new")
	check(err)
	check(write(f))
	check(f.Close())
	check(os.Rename(name+".new", name))
}

// portable turns the loader into the kind of program that the firmware starts
// ("PE32+", from its public description). Its parts stay as and where they are;
// the list of addresses to correct changes its form.
func portable(name string) ([]byte, error) {
	f, err := elf.Open(name)
	if err != nil {
		return nil, err
	}
	const page = 4096
	up := func(n, to int) int { return (n + to - 1) &^ (to - 1) }
	le := binary.LittleEndian
	type section struct {
		name   string
		at, in int // address, length in memory
		b      []byte
		flags  uint32
	}
	var l []section
	for _, p := range f.Progs {
		if p.Type != elf.PT_LOAD || p.Memsz == 0 {
			continue
		}
		if p.Vaddr%page != 0 {
			return nil, errors.New("a part does not begin at a page")
		}
		b := make([]byte, p.Filesz)
		if _, err := p.ReadAt(b, 0); err != nil {
			return nil, err
		}
		s := section{at: int(p.Vaddr), in: int(p.Memsz), b: b}
		switch {
		case p.Flags&elf.PF_X != 0:
			s.name, s.flags = ".text", 0x60000020
		case p.Flags&elf.PF_W != 0:
			s.name, s.flags = ".data", 0xc0000040
		default:
			s.name, s.flags = ".rdata", 0x40000040
		}
		l = append(l, s)
	}
	// Each entry says: here is an address in the program, add where it was loaded.
	var fix []byte
	rel := f.Section(".rela.dyn")
	if rel == nil {
		return nil, errors.New("no list of addresses")
	}
	b, err := rel.Data()
	if err != nil {
		return nil, err
	}
	blocks := map[int][]uint16{}
	first, last := 1<<30, 0
	for ; len(b) >= 24; b = b[24:] {
		at, kind, value := int(le.Uint64(b)), le.Uint64(b[8:]), le.Uint64(b[16:])
		if kind != uint64(elf.R_X86_64_RELATIVE) && kind != uint64(elf.R_AARCH64_RELATIVE) {
			return nil, fmt.Errorf("an address of kind %d", kind)
		}
		done := false
		for _, s := range l {
			if at >= s.at && at+8 <= s.at+len(s.b) {
				le.PutUint64(s.b[at-s.at:], value)
				done = true
			}
		}
		if !done {
			return nil, errors.New("an address outside of the program")
		}
		blocks[at/page] = append(blocks[at/page], uint16(10<<12|at%page))
		first, last = min(first, at/page), max(last, at/page)
	}
	for p := first; p <= last; p++ {
		e := blocks[p]
		if len(e) == 0 {
			continue
		}
		if len(e)%2 != 0 {
			e = append(e, 0)
		}
		fix = le.AppendUint32(fix, uint32(p*page))
		fix = le.AppendUint32(fix, uint32(8+2*len(e)))
		for _, x := range e {
			fix = le.AppendUint16(fix, x)
		}
	}
	end := up(l[len(l)-1].at+l[len(l)-1].in, page)
	l = append(l, section{".reloc", end, len(fix), fix, 0x42000040})
	end += up(len(fix), page)

	machine := map[elf.Machine]uint16{elf.EM_X86_64: 0x8664, elf.EM_AARCH64: 0xaa64}[f.Machine]
	h := make([]byte, page)
	copy(h, "MZ")
	le.PutUint32(h[60:], 64)
	copy(h[64:], "PE\x00\x00")
	le.PutUint16(h[68:], machine)
	le.PutUint16(h[70:], uint16(len(l)))
	le.PutUint16(h[84:], 240)
	le.PutUint16(h[86:], 0x22)
	o := h[88:] // the "optional" header, which is not
	le.PutUint16(o, 0x20b)
	le.PutUint32(o[16:], uint32(f.Entry))
	le.PutUint32(o[20:], uint32(l[0].at))
	le.PutUint32(o[32:], page)
	le.PutUint32(o[36:], 512)
	le.PutUint16(o[48:], 2)
	le.PutUint32(o[56:], uint32(end))
	le.PutUint32(o[60:], page)
	le.PutUint16(o[68:], 10)    // for the firmware's own kind of program
	le.PutUint16(o[70:], 0x160) // may be anywhere, data is not run
	for i, n := range []uint64{1 << 20, 1 << 12, 1 << 20, 1 << 12} {
		le.PutUint64(o[72+8*i:], n)
	}
	le.PutUint32(o[108:], 16)
	le.PutUint32(o[112+5*8:], uint32(l[len(l)-1].at))
	le.PutUint32(o[116+5*8:], uint32(len(fix)))
	out := h
	for i, s := range l {
		e := h[88+240+40*i:]
		copy(e[:8], s.name)
		le.PutUint32(e[8:], uint32(s.in))
		le.PutUint32(e[12:], uint32(s.at))
		le.PutUint32(e[16:], uint32(up(len(s.b), 512)))
		le.PutUint32(e[20:], uint32(len(out)))
		le.PutUint32(e[36:], s.flags)
		out = append(out, s.b...)
		out = append(out, make([]byte, up(len(out), 512)-len(out))...)
	}
	copy(out, h)
	return out, nil
}

// wholeSystem puts a kernel and an image into one file.
func wholeSystem(w *os.File, kernel, image, version string, made int64, options string) error {
	b, err := os.ReadFile(kernel)
	if err != nil {
		return err
	}
	s := parts.System{Version: version, Made: made, Options: options}
	if bytes.HasPrefix(b, []byte(elf.ELFMAG)) {
		f, err := elf.NewFile(bytes.NewReader(b))
		if err != nil {
			return err
		}
		s.Arch = uint32(f.Machine)
		var flat []byte
		var base, end uint64
		for _, p := range f.Progs {
			if p.Type != elf.PT_LOAD || p.Memsz == 0 {
				continue
			}
			if base == 0 {
				base = p.Paddr
			}
			end = p.Paddr + p.Memsz
			if p.Filesz > 0 {
				flat = append(flat, make([]byte, int(p.Paddr-base)-len(flat)+int(p.Filesz))...)
				if _, err := p.ReadAt(flat[p.Paddr-base:], 0); err != nil {
					return err
				}
			}
		}
		l, err := f.Symbols()
		if err != nil {
			return err
		}
		for _, x := range l {
			if x.Name == "uefi_start" {
				s.Kernel.Entry = int64(x.Value)
			}
		}
		if s.Kernel.Entry == 0 {
			return errors.New("this kernel cannot be started by our loader")
		}
		s.Kernel.Load, s.Kernel.Memory = int64(base), int64(end-base)
		b = flat
	} else {
		// A flat kernel for ARM: any border of 2 MB, start at its first byte.
		s.Arch = uint32(elf.EM_AARCH64)
		s.Kernel.Memory = int64(binary.LittleEndian.Uint64(b[16:]))
	}
	f, err := os.Open(image)
	if err != nil {
		return err
	}
	i, err := f.Stat()
	if err != nil {
		return err
	}
	return parts.WriteSystem(w, s, b, f, i.Size())
}

// makeStick writes what a stick has: the table, the loader and one system.
func makeStick(w *os.File, loader, system string) error {
	b, f, s, err := both(loader, system)
	if err != nil {
		return err
	}
	l, size := parts.ForStick(s.Length)
	return lay(w, size, 512, l, b, s, f)
}

// makeDisk writes a disk as the installer leaves it.
func makeDisk(w *os.File, loader, system string, size, sector int64) error {
	b, f, s, err := both(loader, system)
	if err != nil {
		return err
	}
	l, err := parts.ForDisk(size, s.Length)
	if err != nil {
		return err
	}
	if err := parts.WriteState(io.NewOffsetWriter(w, l[1].Start), parts.State{Trial: -1, Failed: -1}); err != nil {
		return err
	}
	return lay(w, size, sector, l, b, s, f)
}
func both(loader, system string) ([]byte, *os.File, *parts.System, error) {
	b, err := os.ReadFile(loader)
	if err != nil {
		return nil, nil, nil, err
	}
	f, err := os.Open(system)
	if err != nil {
		return nil, nil, nil, err
	}
	s, err := parts.ReadSystem(f)
	return b, f, s, err
}
func lay(w *os.File, size, sector int64, l []parts.Part, loader []byte, s *parts.System, system *os.File) error {
	if err := w.Truncate(size); err != nil {
		return err
	}
	if err := parts.WriteTable(w, size, sector, l); err != nil {
		return err
	}
	if err := parts.WriteESP(w, l[0], sector, parts.LoaderName(s.Arch), loader); err != nil {
		return err
	}
	for _, p := range l {
		if p.Kind == parts.KindSystem {
			_, err := io.Copy(io.NewOffsetWriter(w, p.Start), system)
			return err
		}
	}
	return nil
}

// makeKey never writes over an old one: what is signed with that could not be
// followed by anything any more.
func makeKey(name string) error {
	public, private, err := ed25519.GenerateKey(nil)
	if err != nil {
		return err
	}
	f, err := os.OpenFile(name, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	if _, err := fmt.Fprintln(f, base64.StdEncoding.EncodeToString(private.Seed())); err != nil {
		return err
	}
	fmt.Println(base64.StdEncoding.EncodeToString(public))
	return f.Close()
}
func makeUpdate(w *os.File, key, system string) error {
	b, err := os.ReadFile(key)
	if err != nil {
		return err
	}
	seed, err := base64.StdEncoding.DecodeString(strings.TrimSpace(string(b)))
	if err != nil || len(seed) != ed25519.SeedSize {
		return errors.New("that is no key")
	}
	f, err := os.Open(system)
	if err != nil {
		return err
	}
	if _, err := parts.ReadSystem(f); err != nil {
		return err
	}
	return parts.WriteUpdate(w, f, ed25519.NewKeyFromSeed(seed))
}
