package parts

import (
	"bytes"
	"crypto/ed25519"
	"encoding/binary"
	"maps"
	"math/rand"
	"slices"
	"testing"
)

// disk forgets, when its power is cut, any of the writes that were not made safe.
type disk struct {
	safe   []byte
	fresh  [][2]any // place, bytes
	writes *int     // of all disks together
	cut    int      // in this one
}

type cut struct{}

// step counts. With the power cut in a write, some of that may have arrived.
func (d *disk) step() bool { *d.writes++; return *d.writes == d.cut }
func (d *disk) now() []byte {
	b := bytes.Clone(d.safe)
	for _, w := range d.fresh {
		copy(b[w[0].(int64):], w[1].([]byte))
	}
	return b
}
func (d *disk) ReadAt(b []byte, at int64) (int, error) {
	n := copy(b, d.safe[at:])
	for _, w := range d.fresh {
		from, w := w[0].(int64), w[1].([]byte)
		for i := range w {
			if k := from + int64(i) - at; k >= 0 && k < int64(len(b)) {
				b[k] = w[i]
			}
		}
	}
	return n, nil
}
func (d *disk) WriteAt(b []byte, at int64) (int, error) {
	d.fresh = append(d.fresh, [2]any{at, bytes.Clone(b)})
	if d.step() {
		panic(cut{})
	}
	return len(b), nil
}
func (d *disk) Sync() error {
	if d.step() {
		panic(cut{})
	}
	d.safe, d.fresh = d.now(), nil
	return nil
}

// lose keeps some sectors of what was not safe yet, and of others only garbage.
func (d *disk) lose(r *rand.Rand) {
	b := bytes.Clone(d.safe)
	for _, w := range d.fresh {
		from, w := w[0].(int64), w[1].([]byte)
		for i := 0; i < len(w); i += 512 {
			switch r.Intn(5) {
			case 0, 1:
				copy(b[from+int64(i):], w[i:min(i+512, len(w))])
			case 2:
				r.Read(b[from+int64(i):][:min(512, len(w)-i)])
			}
		}
	}
	d.safe, d.fresh = b, nil
}

// choose does what the loader does (loader/src/main.rs), and says which version
// starts. It is an error if none does, and also if a slot looks as if it had a system
// and has none: the loader goes to the other slot when the first is damaged.
func choose(t *testing.T, state *disk, slots [2]Slot) string {
	version := func(i int) string {
		s, err := ReadSystem(slots[i])
		if err != nil {
			return ""
		}
		c := &Checker{}
		b := make([]byte, s.Length)
		slots[i].ReadAt(b, 0)
		c.Write(b)
		if c.Done() != nil {
			t.Fatalf("slot %d has a head but is damaged", i)
		}
		return s.Version
	}
	version(0)
	version(1)
	s, err := ReadState(state)
	if err != nil {
		t.Fatal(err)
	}
	if s.Trial >= 0 {
		if v := version(s.Trial); s.Tries > 0 && v != "" {
			return v
		}
	}
	if v := version(s.Current); v != "" {
		return v
	}
	t.Fatal("nothing starts")
	return ""
}

func image(pages int, r *rand.Rand) []byte {
	b := make([]byte, pages*Page)
	r.Read(b[Page:])
	copy(b, "FOSIMG1\x00")
	binary.LittleEndian.PutUint64(b[8:], 0)
	return b
}
func system(t testing.TB, version string, pages int, r *rand.Rand) []byte {
	var out bytes.Buffer
	i := image(pages, r)
	kernel := make([]byte, 10000)
	r.Read(kernel)
	if err := WriteSystem(&out, System{Arch: 62, Version: version}, kernel, bytes.NewReader(i), int64(len(i))); err != nil {
		t.Fatal(err)
	}
	return out.Bytes()
}

// The power goes at every single write of an update, and each time something may be
// lost: afterwards the old version starts, or all of the new one.
func TestCuts(t *testing.T) {
	r := rand.New(rand.NewSource(1))
	public, private, _ := ed25519.GenerateKey(nil)
	old, older, fresh := system(t, "old", 300, r), system(t, "older", 500, r), system(t, "new", 700, r)
	var update bytes.Buffer
	if err := WriteUpdate(&update, bytes.NewReader(fresh), private); err != nil {
		t.Fatal(err)
	}
	rules := Rules{Arch: 62, Room: 1 << 24, Keys: []ed25519.PublicKey{public}}
	seen := map[string]int{}
	for running := range 2 {
		for at := 1; ; at++ {
			done := false
			for try := range 20 {
				writes := 0
				state := &disk{safe: make([]byte, StateSize), writes: &writes}
				for i := range 3 { // so that both places have one
					WriteState(state, State{Number: uint64(i + try), Current: running, Trial: -1, Failed: -1})
				}
				state.Sync()
				a, b := &disk{safe: make([]byte, 1<<24), writes: &writes}, &disk{safe: make([]byte, 1<<24), writes: &writes}
				slots := [2]Slot{a, b}
				copy([]*disk{a, b}[running].safe, old)
				copy([]*disk{a, b}[1-running].safe, older)
				writes = 0
				state.cut, a.cut, b.cut = at, at, at
				whole := func() (whole bool) {
					defer func() {
						if e := recover(); e != nil {
							if e != (cut{}) {
								panic(e)
							}
							whole = false
						}
					}()
					if _, err := Update(state, slots, running, bytes.NewReader(update.Bytes()), rules, 2); err != nil {
						t.Fatal(err)
					}
					return true
				}()
				for _, d := range []*disk{state, a, b} {
					d.lose(r)
				}
				v := choose(t, state, slots)
				seen[v]++
				if whole && v != "new" || v == "older" {
					t.Fatalf("cut at %d: %q starts", at, v)
				}
				if done = whole; done {
					break
				}
			}
			if done {
				t.Logf("slot %d: %d places to cut", running, at-1)
				break
			}
		}
	}
	if seen["old"] == 0 || seen["new"] == 0 {
		t.Fatal(seen)
	}
}

// What is not whole, not for us or not signed changes nothing that starts.
func TestRefused(t *testing.T) {
	r := rand.New(rand.NewSource(2))
	public, private, _ := ed25519.GenerateKey(nil)
	_, other, _ := ed25519.GenerateKey(nil)
	old, fresh := system(t, "old", 30, r), system(t, "new", 70, r)
	pack := func(b []byte, k ed25519.PrivateKey) []byte {
		var u bytes.Buffer
		if err := WriteUpdate(&u, bytes.NewReader(b), k); err != nil {
			t.Fatal(err)
		}
		return u.Bytes()
	}
	good := pack(fresh, private)
	flip := func(b []byte, at int) []byte { b = bytes.Clone(b); b[at] ^= 1; return b }
	arm := bytes.Clone(fresh)
	arm[16] = 183
	binary.LittleEndian.PutUint32(arm[20:], 0)
	binary.LittleEndian.PutUint32(arm[20:], Sum(arm[:Page]))
	rules := Rules{Arch: 62, Room: 1 << 20, Keys: []ed25519.PublicKey{public}, Since: 1000}
	made := func(when uint64) []byte {
		b := bytes.Clone(fresh)
		binary.LittleEndian.PutUint64(b[696:], when)
		binary.LittleEndian.PutUint32(b[20:], 0)
		binary.LittleEndian.PutUint32(b[20:], Sum(b[:Page]))
		return b
	}
	before := pack(made(999), private)
	fresh = made(1000)
	good = pack(fresh, private)
	bad := map[string][]byte{
		"from before": before, "somebody else's": pack(fresh, other), "not signed": fresh, "nothing": nil, "short": good[:len(good)/2], "for ARM": pack(arm, private),
		"signature": flip(good, 20), "head": pack(flip(fresh, 30), private), "kernel": pack(flip(fresh, 5000), private), "last page": pack(flip(fresh, len(fresh)-5), private),
		"too much": pack(append(bytes.Clone(fresh), make([]byte, Page)...), private), "too little": pack(fresh[:len(fresh)-Page], private),
	}
	for i := range 200 { // damaged on its way
		bad["bit "+string(rune('a'+i))] = flip(good, 8+r.Intn(len(good)-8))
	}
	for name, u := range bad {
		writes := 0
		state, a, b := &disk{safe: make([]byte, StateSize), writes: &writes}, &disk{safe: make([]byte, 1<<20), writes: &writes}, &disk{safe: make([]byte, 1<<20), writes: &writes}
		WriteState(state, State{Current: 0, Trial: -1, Failed: -1})
		copy(a.safe, old)
		if s, err := Update(state, [2]Slot{a, b}, 0, bytes.NewReader(u), rules, 2); err == nil {
			// A bit that gzip does not use may change nothing.
			if name[:3] != "bit" || s.Version != "new" || !bytes.Equal(b.now()[:len(fresh)], fresh) {
				t.Errorf("%s: taken", name)
			}
		} else if v := choose(t, state, [2]Slot{a, b}); v != "old" {
			t.Errorf("%s: %s starts", name, v)
		}
	}
}

// A table is read as it was written, on disks of both kinds.
func TestTable(t *testing.T) {
	for _, sector := range []int64{512, 4096} {
		size := int64(4 << 30)
		l, err := ForDisk(size, 800<<20)
		if err != nil {
			t.Fatal(err)
		}
		d := sparse{}
		if err := WriteTable(d, size, sector, l); err != nil {
			t.Fatal(err)
		}
		if err := WriteESP(d, l[0], sector, LoaderName(62), []byte("hello")); err != nil {
			t.Fatal(err)
		}
		// Whole, and with one of its two copies damaged.
		for _, at := range []int64{-1, sector + 60, 2*sector + 40, size - sector + 60} {
			x := maps.Clone(d)
			if at >= 0 {
				b := make([]byte, 1)
				x.ReadAt(b, at)
				x.WriteAt([]byte{b[0] ^ 1}, at)
			}
			got, err := ReadTable(x, size)
			if err != nil || !slices.Equal(got, l) {
				t.Error(at, err, got)
			}
		}
	}
	if _, err := ForDisk(2<<30, 800<<20); err == nil {
		t.Error("too small a disk is taken")
	}
}

type sparse map[int64]byte

func (d sparse) WriteAt(b []byte, at int64) (int, error) {
	for i, x := range b {
		if x != 0 {
			d[at+int64(i)] = x
		} else {
			delete(d, at+int64(i))
		}
	}
	return len(b), nil
}
func (d sparse) ReadAt(b []byte, at int64) (int, error) {
	for i := range b {
		b[i] = d[at+int64(i)]
	}
	return len(b), nil
}
