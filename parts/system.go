// Package parts knows how the system lies on a disk: the table of partitions,
// the one that the firmware starts from, the two slots for a system, and the
// block that says which of them counts. The builder, the installer and the
// updater use it. The loader (loader/) and the kernel read the same.
package parts

import (
	"bytes"
	"encoding/binary"
	"errors"
	"fmt"
	"hash/crc32"
	"io"
	"strings"
	"unicode"
)

const Page = 4096

var (
	le  = binary.LittleEndian
	crc = crc32.MakeTable(crc32.Castagnoli)
)

// Sum is the checksum that everything here uses, CRC-32C.
func Sum(b []byte) uint32 { return crc32.Checksum(b, crc) }

// A System is one file: a page that says what is in it, then the kernel, a
// checksum for each page of the program image, and that image. The same bytes lie
// in a slot of a disk. All numbers are little-endian:
//
//	  0  "FOSSYS1\0"
//	  8  length of everything, a multiple of 4096
//	 16  kind of processor, as in program files (62 x86-64, 183 ARM)
//	 20  checksum of this page, with zeros here
//	 24  version, 64 bytes of text
//	 88  kernel: offset, length, length in memory, address to load it at, address
//	     to start it at (all 64 bits), checksum
//	136  checksums: offset, length, checksum
//	160  image: offset, length, length of its table of files
//	184  options for the kernel, 512 bytes of text
//	696  when its source was last changed, in seconds since 1970: what is newer
type System struct {
	Arch    uint32
	Version string
	Made    int64
	Options string
	Length  int64
	Kernel  Kernel
	Sums    struct{ Offset, Length int64 }
	Image   struct{ Offset, Length, Table int64 }
	kcrc    uint32
	scrc    uint32
}
type Kernel struct{ Offset, Length, Memory, Load, Entry int64 }

const systemMagic = "FOSSYS1\x00"

// up gives the next multiple of a page.
func up(n int64) int64 { return (n + Page - 1) &^ (Page - 1) }

// WriteSystem puts a system together. The image is read twice.
func WriteSystem(w io.Writer, s System, kernel []byte, image io.ReaderAt, length int64) error {
	head := make([]byte, 16)
	if _, err := image.ReadAt(head, 0); err != nil {
		return err
	}
	if string(head[:8]) != "FOSIMG1\x00" {
		return errors.New("that is no program image")
	}
	table, err := tableLength(image, int(le.Uint64(head[8:])))
	if err != nil {
		return err
	}
	pages := up(length) / Page
	sums := make([]byte, pages*4)
	buf := make([]byte, Page)
	r := io.NewSectionReader(image, 0, length)
	for i := range pages {
		clear(buf)
		if _, err := io.ReadFull(r, buf); err != nil && err != io.ErrUnexpectedEOF {
			return err
		}
		le.PutUint32(sums[4*i:], Sum(buf))
	}
	s.Kernel.Offset, s.Kernel.Length = Page, int64(len(kernel))
	s.Sums.Offset, s.Sums.Length = Page+up(int64(len(kernel))), int64(len(sums))
	s.Image.Offset, s.Image.Length, s.Image.Table = s.Sums.Offset+up(int64(len(sums))), up(length), table
	s.Length = s.Image.Offset + s.Image.Length
	s.kcrc, s.scrc = Sum(kernel), Sum(sums)
	for _, b := range [][]byte{s.head(), kernel, sums} {
		if _, err := w.Write(append(b, make([]byte, up(int64(len(b)))-int64(len(b)))...)); err != nil {
			return err
		}
	}
	if _, err := io.Copy(w, io.NewSectionReader(image, 0, length)); err != nil {
		return err
	}
	_, err = w.Write(make([]byte, up(length)-length))
	return err
}

// tableLength finds where the table of files in an image ends and the first page
// of their contents begins.
func tableLength(image io.ReaderAt, count int) (int64, error) {
	at, h := int64(16), make([]byte, 48)
	for range count {
		if _, err := image.ReadAt(h, at); err != nil {
			return 0, err
		}
		n := 48 + int64(le.Uint16(h[2:]))
		if h[0] == 'l' || h[0] == 'h' {
			n += int64(le.Uint64(h[24:]))
		}
		at += (n + 7) &^ 7
	}
	return up(at), nil
}

func (s *System) head() []byte {
	b := make([]byte, Page)
	copy(b, systemMagic)
	le.PutUint64(b[8:], uint64(s.Length))
	le.PutUint32(b[16:], s.Arch)
	copy(b[24:87], s.Version)
	for i, n := range []int64{s.Kernel.Offset, s.Kernel.Length, s.Kernel.Memory, s.Kernel.Load, s.Kernel.Entry} {
		le.PutUint64(b[88+8*i:], uint64(n))
	}
	le.PutUint32(b[128:], s.kcrc)
	le.PutUint64(b[136:], uint64(s.Sums.Offset))
	le.PutUint64(b[144:], uint64(s.Sums.Length))
	le.PutUint32(b[152:], s.scrc)
	le.PutUint64(b[160:], uint64(s.Image.Offset))
	le.PutUint64(b[168:], uint64(s.Image.Length))
	le.PutUint64(b[176:], uint64(s.Image.Table))
	copy(b[184:695], s.Options)
	le.PutUint64(b[696:], uint64(s.Made))
	le.PutUint32(b[20:], Sum(b))
	return b
}

var ErrNoSystem = errors.New("there is no whole system")

// ReadSystem looks at the first page of a system.
func ReadSystem(r io.ReaderAt) (*System, error) {
	b := make([]byte, Page)
	if _, err := r.ReadAt(b, 0); err != nil {
		return nil, err
	}
	want := le.Uint32(b[20:])
	le.PutUint32(b[20:], 0)
	if string(b[:8]) != systemMagic || Sum(b) != want {
		return nil, ErrNoSystem
	}
	n := func(at int) int64 { return int64(le.Uint64(b[at:])) }
	s := &System{Arch: le.Uint32(b[16:]), Version: plain(text(b[24:88])), Made: n(696), Options: text(b[184:696]), Length: n(8), kcrc: le.Uint32(b[128:]), scrc: le.Uint32(b[152:])}
	s.Kernel = Kernel{n(88), n(96), n(104), n(112), n(120)}
	s.Sums.Offset, s.Sums.Length = n(136), n(144)
	s.Image.Offset, s.Image.Length, s.Image.Table = n(160), n(168), n(176)
	// In this order, without holes: whoever goes on may rely on it.
	if s.Length < 0 || s.Length > 1<<40 || s.Kernel.Offset != Page || s.Kernel.Length < 0 || s.Kernel.Length > 1<<30 || s.Image.Length < 0 || s.Image.Length%Page != 0 ||
		s.Sums.Offset != Page+up(s.Kernel.Length) || s.Sums.Length != s.Image.Length/Page*4 || s.Image.Offset != s.Sums.Offset+up(s.Sums.Length) ||
		s.Image.Table < 0 || s.Image.Table > s.Image.Length || s.Length != s.Image.Offset+s.Image.Length {
		return nil, ErrNoSystem
	}
	return s, nil
}

// plain leaves only what does nothing to a terminal.
func plain(s string) string {
	return strings.Map(func(c rune) rune {
		if unicode.IsPrint(c) {
			return c
		}
		return '?'
	}, s)
}
func text(b []byte) string {
	b, _, _ = bytes.Cut(b, []byte{0})
	return string(b)
}

// A Checker looks at a system as it passes by, from its first byte to its last.
type Checker struct {
	s    *System
	buf  []byte
	at   int64
	sums []byte
	err  error
}

func (c *Checker) Write(b []byte) (int, error) {
	n := len(b)
	for len(b) > 0 && c.err == nil {
		k := min(Page-len(c.buf), len(b))
		c.buf, b = append(c.buf, b[:k]...), b[k:]
		if len(c.buf) == Page {
			c.err = c.page()
			c.buf, c.at = c.buf[:0], c.at+Page
		}
	}
	if c.err != nil {
		return 0, c.err
	}
	return n, nil
}

// System is what the first page said, once that has passed.
func (c *Checker) System() *System { return c.s }

// The kernel and the checksums are kept until they are complete.
func (c *Checker) page() error {
	if c.at == 0 {
		var err error
		c.s, err = ReadSystem(bytes.NewReader(c.buf))
		return err
	}
	s := c.s
	if c.at >= s.Length {
		return errors.New("the system is longer than it says")
	}
	if c.at < s.Image.Offset {
		c.sums = append(c.sums, c.buf...)
		if c.at+Page == s.Sums.Offset {
			if Sum(c.sums[:s.Kernel.Length]) != s.kcrc {
				return errors.New("the system's kernel is damaged")
			}
			c.sums = nil
		}
		if c.at+Page == s.Image.Offset && Sum(c.sums[:s.Sums.Length]) != s.scrc {
			return errors.New("the system's checksums are damaged")
		}
		return nil
	}
	if i := (c.at - s.Image.Offset) / Page; Sum(c.buf) != le.Uint32(c.sums[4*i:]) {
		return fmt.Errorf("page %d of the system is damaged", i)
	}
	return nil
}

// Done says whether a whole system has passed.
func (c *Checker) Done() error {
	switch {
	case c.err != nil:
		return c.err
	case c.s == nil || c.at != c.s.Length || len(c.buf) > 0:
		return errors.New("the system is not complete")
	}
	return nil
}
