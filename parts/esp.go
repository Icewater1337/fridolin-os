package parts

import (
	"errors"
	"io"
)

// WriteESP makes the small file system that the firmware reads, with nothing in it
// but the loader, under the name that every firmware looks for. The layout is the
// one of the public FAT32 specification. sector is that of the disk.
func WriteESP(w io.WriterAt, p Part, sector int64, name string, loader []byte) error {
	const reserved, fats = 32, 2
	total := p.Length / sector
	// One sector for each cluster. FAT32 needs at least 65525 of them, or the firmware
	// takes it for something else: 256 MB on a disk with large sectors.
	size := (total*4 + sector - 1) / sector // of one table: a little too large
	first := reserved + fats*size           // where the clusters start, with number 2
	count := (int64(len(loader)) + sector - 1) / sector
	if len(name) != 11 || first+3+count > total || total-first < 65525 {
		return errors.New("the partition for the loader is too small")
	}
	b := make([]byte, sector)
	copy(b, "\xeb\x58\x90FRIDOLIN")
	le.PutUint16(b[11:], uint16(sector))
	b[13] = 1
	le.PutUint16(b[14:], reserved)
	b[16], b[21] = fats, 0xf8
	le.PutUint16(b[24:], 63)
	le.PutUint16(b[26:], 255)
	le.PutUint32(b[28:], uint32(p.Start/sector))
	le.PutUint32(b[32:], uint32(total))
	le.PutUint32(b[36:], uint32(size))
	le.PutUint32(b[44:], 2) // the first folder
	le.PutUint16(b[48:], 1)
	le.PutUint16(b[50:], 6)
	b[64], b[66] = 0x80, 0x29
	copy(b[67:], chance()[:4])
	copy(b[71:], "FRIDOLIN   FAT32   ")
	b[510], b[511] = 0x55, 0xaa
	info := make([]byte, sector)
	copy(info, "RRaA")
	copy(info[484:], "rrAa")
	le.PutUint32(info[488:], uint32(total-first-3-count))
	le.PutUint32(info[492:], uint32(5+count))
	info[510], info[511] = 0x55, 0xaa

	// Three folders of one cluster each, then the loader in a row.
	table := make([]byte, size*sector)
	next := func(c, n int64) { le.PutUint32(table[4*c:], uint32(n)) }
	const end = 0x0fffffff
	next(0, 0x0ffffff8)
	next(1, end)
	next(2, end)
	next(3, end)
	next(4, end)
	for i := range count {
		next(5+i, 6+i)
	}
	next(4+count, end)
	entry := func(name string, kind byte, cluster, length int64) []byte {
		e := make([]byte, 32)
		copy(e, name)
		e[11] = kind
		const day = 47<<9 | 1<<5 | 1 // some day: nobody looks at it
		for _, at := range []int{16, 18, 24} {
			le.PutUint16(e[at:], day)
		}
		le.PutUint16(e[20:], uint16(cluster>>16))
		le.PutUint16(e[26:], uint16(cluster))
		le.PutUint32(e[28:], uint32(length))
		return e
	}
	folder := func(l ...[]byte) []byte {
		b := make([]byte, 0, sector)
		for _, e := range l {
			b = append(b, e...)
		}
		return b[:sector]
	}
	body := make([]byte, count*sector)
	copy(body, loader)
	put := []struct {
		at int64
		b  []byte
	}{
		{1, info}, {6, b}, {7, info},
		{reserved, table}, {reserved + size, table},
		{first, folder(entry("FRIDOLIN   ", 8, 0, 0), entry("EFI        ", 16, 3, 0))},
		{first + 1, folder(entry(".          ", 16, 3, 0), entry("..         ", 16, 0, 0), entry("BOOT       ", 16, 4, 0))},
		{first + 2, folder(entry(".          ", 16, 4, 0), entry("..         ", 16, 3, 0), entry(name, 32, 5, int64(len(loader))))},
		{first + 3, body}, {0, b},
	}
	for _, x := range put {
		if _, err := w.WriteAt(x.b, p.Start+x.at*sector); err != nil {
			return err
		}
	}
	return nil
}

// LoaderName is the name of the loader's file, for a kind of processor.
func LoaderName(arch uint32) string {
	if arch == 183 {
		return "BOOTAA64EFI"
	}
	return "BOOTX64 EFI"
}
