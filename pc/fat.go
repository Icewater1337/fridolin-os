package pc

import (
	"encoding/binary"
	"io"
	"strings"
	"sync"
	"unicode/utf16"
)

// SmallDrive is a drive with a single file on it, in memory (FAT16).
func SmallDrive(name string, text []byte) Storage {
	const sectors, cluster, table, roots = 32768, 4, 32, 512
	const root = 1 + 2*table
	const data = root + roots*32/512
	b := make([]byte, sectors*512)
	le := binary.LittleEndian
	copy(b, "\xeb\x3c\x90FRIDOLIN")
	le.PutUint16(b[11:], 512)
	b[13], b[14], b[16] = cluster, 1, 2
	le.PutUint16(b[17:], roots)
	le.PutUint16(b[19:], sectors)
	b[21] = 0xf8
	le.PutUint16(b[22:], table)
	le.PutUint16(b[24:], 32)
	le.PutUint16(b[26:], 64)
	b[36], b[38] = 0x80, 0x29
	copy(b[39:], "\x01\x02\x03\x04ANSWERS    FAT16   ")
	b[510], b[511] = 0x55, 0xaa
	n := (len(text) + cluster*512 - 1) / (cluster * 512)
	for i := range 2 {
		f := b[(1+i*table)*512:]
		le.PutUint16(f, 0xfff8)
		le.PutUint16(f[2:], 0xffff)
		for c := range n {
			next := uint16(c + 3)
			if c == n-1 {
				next = 0xffff
			}
			le.PutUint16(f[2*(c+2):], next)
		}
	}
	// The name as Windows writes it: a short one, and before it the long one in
	// pieces of 13 letters, the last piece first.
	stem, ext, _ := strings.Cut(strings.ToUpper(name), ".")
	short := []byte("           ")
	copy(short, stem[:min(6, len(stem))]+"~1")
	copy(short[8:], ext)
	var check byte
	for _, c := range short {
		check = check>>1 | check<<7
		check += c
	}
	long := append(utf16.Encode([]rune(name)), 0)
	for len(long)%13 != 0 {
		long = append(long, 0xffff)
	}
	e := b[root*512:]
	for i := len(long) / 13; i > 0; i-- {
		part := long[(i-1)*13 : i*13]
		e[0] = byte(i)
		if i == len(long)/13 {
			e[0] |= 0x40
		}
		e[11], e[13] = 0x0f, check
		for k, at := range []int{1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30} {
			le.PutUint16(e[at:], part[k])
		}
		e = e[32:]
	}
	copy(e, short)
	e[11] = 0x20
	le.PutUint16(e[24:], 46<<9|12<<5|30)
	le.PutUint16(e[26:], 2)
	le.PutUint32(e[28:], uint32(len(text)))
	copy(b[data*512:], text)
	return &inMemory{b: b}
}

type inMemory struct {
	mu sync.Mutex
	b  []byte
}

func (d *inMemory) Size() int64 { return int64(len(d.b)) }
func (d *inMemory) each(p [][]byte, at int64, do func(p, b []byte)) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	for _, p := range p {
		if at < 0 || at+int64(len(p)) > int64(len(d.b)) {
			return io.ErrUnexpectedEOF
		}
		do(p, d.b[at:])
		at += int64(len(p))
	}
	return nil
}
func (d *inMemory) Read(p [][]byte, at int64) error {
	return d.each(p, at, func(p, b []byte) { copy(p, b) })
}
func (d *inMemory) Write(p [][]byte, at int64) error {
	return d.each(p, at, func(p, b []byte) { copy(b, p) })
}
func (d *inMemory) Forget(int64, int64) error { return nil }
func (d *inMemory) Flush() error              { return nil }
