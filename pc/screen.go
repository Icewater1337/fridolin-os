package pc

import (
	"bytes"
	"encoding/binary"
	"sync"
)

// The screen: memory in which each point has four bytes. The firmware sets it up once,
// in the size that the monitor asks for, and Windows goes on with that. It is the
// plain one that Bochs invented and many emulators have.
//
// Whoever looks at it asks for what is new. There is no work while nobody looks.

const (
	pointsW = 1 // the numbers of its settings
	pointsH = 2
	depth   = 3
	enabled = 4
	stride  = 6
	offsetY = 9
)

type Screen struct {
	m     *Machine
	f     *function
	block *Block

	mu   sync.Mutex
	set  [11]uint16
	edid [256]byte
}

// View is somebody who looks at it, with what they have seen last.
type View struct {
	s             *Screen
	seen          []byte
	width, height int
}

func (s *Screen) View() *View { return &View{s: s} }

// Tile is a rectangle that has changed.
type Tile struct {
	X, Y, W, H int
	RGB        []byte
}

const TileSize = 64

func (m *Machine) addScreen() error {
	w, h := m.Width, m.Height
	if w < 640 || h < 480 || w > 2560 || h > 1600 {
		w, h = 1280, 800
	}
	w &^= 7
	b, err := m.Kernel.Memory(16 << 20)
	if err != nil {
		return err
	}
	s := &Screen{m: m, block: b}
	m.Screen = s
	s.edid = monitor(w, h)
	// It calls itself a VGA card, which it is not: Windows' driver for any screen wants that.
	// Neither the firmware nor Windows uses what such a card would have besides.
	f := m.addFunction(1<<3, 0x1234, 0x1111, 0x030000, 0x1af4, 0x1100)
	s.f = f
	f.space[8] = 2
	f.withBar(0, bar{size: 16 << 20, block: s.block})
	f.space[0x10] |= 8
	f.withBar(2, bar{size: 4096, get: s.get, set: s.write})
	f.onReset = func() {
		s.mu.Lock()
		s.set = [11]uint16{0: 0xb0c5, 5: 0, 10: uint16(len(s.block.Bytes) >> 16)}
		s.mu.Unlock()
	}
	return nil
}

// covers says whether its memory is at this address now.
func (s *Screen) covers(at uint64) bool {
	s.f.mu.Lock()
	defer s.f.mu.Unlock()
	b := &s.f.bars[0]
	return b.on && at-b.at < b.size
}
func (s *Screen) get(at uint64, size int) uint64 {
	s.mu.Lock()
	defer s.mu.Unlock()
	switch {
	case at < 256 && at+uint64(size) <= 256:
		return take(s.edid[at:], size)
	case at >= 0x500 && at < 0x516 && size == 2:
		return uint64(s.set[(at-0x500)/2])
	}
	return 0
}
func (s *Screen) write(at uint64, size int, v uint64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if at >= 0x502 && at < 0x514 && size == 2 {
		n := (at - 0x500) / 2
		s.set[n] = uint16(v)
		if n == pointsW {
			s.set[stride] = uint16(v)
		}
	}
}

// Look gives the size, and all that has changed since the last time. The size is 0 as
// long as there is no picture.
func (v *View) Look() (w, h int, news []Tile) {
	s := v.s
	s.mu.Lock()
	set := s.set
	s.mu.Unlock()
	w, h = int(set[pointsW]), int(set[pointsH])
	line := int(set[stride]) * 4
	from := int(set[offsetY]) * line
	if set[enabled]&1 == 0 || set[depth] != 32 || w == 0 || h == 0 || line < 4*w || from+line*h > len(s.block.Bytes) {
		return 0, 0, nil
	}
	whole := v.width != w || v.height != h
	if whole {
		v.seen, v.width, v.height = make([]byte, 4*w*h), w, h
	}
	all := s.block.Bytes[from:]
	for y := 0; y < h; y += TileSize {
		th := min(TileSize, h-y)
		for x := 0; x < w; x += TileSize {
			tw := min(TileSize, w-x)
			changed := whole
			for r := range th {
				a := all[(y+r)*line+4*x:][:4*tw]
				b := v.seen[4*((y+r)*w+x):][:4*tw]
				if !bytes.Equal(a, b) {
					copy(b, a)
					changed = true
				}
			}
			if !changed {
				continue
			}
			t := Tile{X: x, Y: y, W: tw, H: th, RGB: make([]byte, 0, 3*tw*th)}
			for r := range th {
				b := v.seen[4*((y+r)*w+x):][:4*tw]
				for i := 0; i < len(b); i += 4 {
					t.RGB = append(t.RGB, b[i+2], b[i+1], b[i])
				}
			}
			news = append(news, t)
		}
	}
	return w, h, news
}

// monitor is what a monitor says about itself (EDID 1.4): it wants this size.
func monitor(w, h int) (b [256]byte) {
	copy(b[:], []byte{0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0x1a, 0x44, 1, 0, 1, 0, 0, 0, 1, 36, 1, 4, 0xa5, 48, 27, 0x78, 0x06,
		0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54, 0, 0, 0})
	for i := 38; i < 54; i += 2 {
		b[i], b[i+1] = 1, 1
	}
	bw, bh := 160, 40 // the dark edges that nobody has any more
	clock := (w + bw) * (h + bh) * 60 / 10000
	d := b[54:72]
	binary.LittleEndian.PutUint16(d, uint16(clock))
	copy(d[2:], []byte{byte(w), byte(bw), byte(w>>8<<4 | bw>>8), byte(h), byte(bh), byte(h>>8<<4 | bh>>8), 48, 32, 0x35, 0, 0xe0, 0x0e, 0x11, 0, 0, 0x1e})
	copy(b[72:], append([]byte{0, 0, 0, 0xfc, 0}, "fridolin-os\n "...))
	copy(b[90:], []byte{0, 0, 0, 0xfd, 0, 50, 75, 30, 120, 40, 0, 10, 32, 32, 32, 32, 32, 32})
	copy(b[108:], []byte{0, 0, 0, 0x10})
	var s byte
	for _, x := range b[:127] {
		s += x
	}
	b[127] = -s
	return b
}
