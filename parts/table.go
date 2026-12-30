package parts

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"hash/crc32"
	"io"
	"strings"
	"unicode/utf16"
)

// The kinds of partition, by the numbers that the UEFI specification gives them or
// that we made up.
const (
	KindESP    = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"
	KindState  = "343960c9-3335-40e9-8967-21ad7685d7b8"
	KindSystem = "6ad27269-9b7c-4dc2-9b11-8713658a58f0"
	KindData   = "b80353f5-ed15-4de3-b442-29017d689c28"
)

type Part struct {
	Kind, Name    string
	Start, Length int64 // in bytes
}

const mega = 1 << 20

// ForDisk divides a disk among the loader, the state, two slots and the data.
// The slots leave room for a system to grow.
func ForDisk(size, system int64) ([]Part, error) {
	slot := max(int64(4<<30), (2*system+mega-1)&^(mega-1))
	if size < 32<<30 {
		slot = (system + system/4 + 64*mega) &^ (mega - 1)
	}
	const esp = 272 * mega // see esp.go
	data := int64(mega + esp + StateSize + 2*slot)
	end := size&^(mega-1) - mega // the second copy of the table is at the end
	if end-data < 1<<30 {
		return nil, fmt.Errorf("the disk is too small: it takes at least %d GB", (data+mega+(1<<30))>>30+1)
	}
	return []Part{
		{KindESP, "fridolin loader", mega, esp},
		{KindState, "fridolin state", mega + esp, StateSize},
		{KindSystem, "fridolin system a", mega + esp + StateSize, slot},
		{KindSystem, "fridolin system b", mega + esp + StateSize + slot, slot},
		{KindData, "fridolin data", data, end - data},
	}, nil
}

// ForStick is for a medium that only starts a system.
func ForStick(system int64) (l []Part, size int64) {
	const esp = 64 * mega
	n := (system + mega - 1) &^ (mega - 1)
	return []Part{{KindESP, "fridolin loader", mega, esp}, {KindSystem, "fridolin system", mega + esp, n}}, mega + esp + n + mega
}

// guid gives the bytes of a number written in the usual way: the first three
// groups are little-endian.
func guid(s string) []byte {
	b, err := hex.DecodeString(strings.ReplaceAll(s, "-", ""))
	if err != nil || len(b) != 16 {
		panic("not a number for a partition: " + s)
	}
	return []byte{b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]}
}
func guidText(b []byte) string {
	return fmt.Sprintf("%02x%02x%02x%02x-%02x%02x-%02x%02x-%02x%02x-%x", b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10:16])
}

// Chance gives a new number for a disk or a partition.
func chance() []byte {
	b := make([]byte, 16)
	rand.Read(b)
	b[7], b[8] = b[7]&0x0f|0x40, b[8]&0x3f|0x80
	return b
}

const entries = 128 // of 128 bytes each

// WriteTable writes the table of partitions (GPT) at both ends of a disk.
// sector is 512 or 4096. The old table is gone after the first write.
func WriteTable(w io.WriterAt, size int64, sector int64, l []Part) error {
	if sector < 512 || sector > Page {
		return errors.New("a disk with such sectors is not supported")
	}
	last := size/sector - 1
	list := make([]byte, entries*128)
	for i, p := range l {
		e := list[128*i:]
		copy(e, guid(p.Kind))
		copy(e[16:], chance())
		le.PutUint64(e[32:], uint64(p.Start/sector))
		le.PutUint64(e[40:], uint64((p.Start+p.Length)/sector-1))
		for j, c := range utf16.Encode([]rune(p.Name)) {
			le.PutUint16(e[56+2*j:], c)
		}
	}
	n := (int64(len(list)) + sector - 1) / sector // sectors for that list
	disk := chance()
	head := func(at, other, list0 int64) []byte {
		b := make([]byte, sector)
		copy(b, "EFI PART")
		le.PutUint32(b[8:], 0x10000)
		le.PutUint32(b[12:], 92)
		le.PutUint64(b[24:], uint64(at))
		le.PutUint64(b[32:], uint64(other))
		le.PutUint64(b[40:], uint64(2+n))
		le.PutUint64(b[48:], uint64(last-n-1))
		copy(b[56:], disk)
		le.PutUint64(b[72:], uint64(list0))
		le.PutUint32(b[80:], entries)
		le.PutUint32(b[84:], 128)
		le.PutUint32(b[88:], crc32.ChecksumIEEE(list))
		le.PutUint32(b[16:], crc32.ChecksumIEEE(b[:92]))
		return b
	}
	// For old programs: one partition of an unknown kind over the whole disk.
	old := make([]byte, sector)
	copy(old[446:], []byte{0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff, 1, 0, 0, 0})
	le.PutUint32(old[458:], uint32(min(last, 0xffffffff)))
	old[510], old[511] = 0x55, 0xaa
	for _, p := range []struct {
		at int64
		b  []byte
	}{{last - n, list}, {last, head(last, 1, last-n)}, {2, list}, {1, head(1, last, 2)}, {0, old}} {
		if _, err := w.WriteAt(p.b, p.at*sector); err != nil {
			return err
		}
	}
	return nil
}

// ReadTable gives the partitions of a disk, by the first whole one of its two tables.
func ReadTable(r io.ReaderAt, size int64) ([]Part, error) {
	for _, x := range [][2]int64{{512, 512}, {Page, Page}, {512, size - 512}, {Page, size - Page}} {
		sector, at := x[0], x[1]
		b := make([]byte, sector)
		if _, err := r.ReadAt(b, at); err != nil || string(b[:8]) != "EFI PART" {
			continue
		}
		want := le.Uint32(b[16:])
		le.PutUint32(b[16:], 0)
		if le.Uint32(b[12:]) != 92 || crc32.ChecksumIEEE(b[:92]) != want || le.Uint32(b[80:]) > 1024 || le.Uint32(b[84:]) != 128 {
			continue
		}
		list := make([]byte, le.Uint32(b[80:])*128)
		if _, err := r.ReadAt(list, int64(le.Uint64(b[72:]))*sector); err != nil || crc32.ChecksumIEEE(list) != le.Uint32(b[88:]) {
			continue
		}
		var l []Part
		for ; len(list) > 0; list = list[128:] {
			kind := guidText(list)
			if strings.Trim(kind, "0-") == "" {
				continue
			}
			var name []uint16
			for i := 56; i < 128 && le.Uint16(list[i:]) != 0; i += 2 {
				name = append(name, le.Uint16(list[i:]))
			}
			from, to := int64(le.Uint64(list[32:])), int64(le.Uint64(list[40:]))
			l = append(l, Part{kind, string(utf16.Decode(name)), from * sector, (to + 1 - from) * sector})
		}
		return l, nil
	}
	return nil, errors.New("there is no table of partitions")
}
