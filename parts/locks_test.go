package parts

import (
	"bytes"
	"errors"
	"testing"
)

type memory []byte

func (m memory) ReadAt(b []byte, at int64) (int, error)  { return copy(b, m[at:]), nil }
func (m memory) WriteAt(b []byte, at int64) (int, error) { return copy(m[at:], b), nil }

func TestLocks(t *testing.T) {
	disk := make(memory, LocksLength)
	if l, err := ReadLocks(disk); l != nil || err != nil {
		t.Fatal("locks on an empty disk", err)
	}
	l, key, err := NewLocks()
	if err != nil {
		t.Fatal(err)
	}
	safe := func() error { return nil }
	if err := errors.Join(l.Set(0, "one", key), l.Set(3, "drei €", key), l.Write(disk, safe)); err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(disk, key[:16]) || bytes.Contains(disk, key[48:]) {
		t.Fatal("the key can be read")
	}
	l, err = ReadLocks(disk)
	if err != nil || l.First() != LocksLength/Page {
		t.Fatal(err)
	}
	for _, x := range []struct {
		word string
		at   int
	}{{"one", 0}, {"drei €", 3}} {
		if k, i, err := l.Key(x.word); err != nil || i != x.at || !bytes.Equal(k, key) {
			t.Fatal(x, i, err)
		}
	}
	for _, w := range []string{"", "One", "one "} {
		if _, _, err := l.Key(w); err != ErrPassword {
			t.Fatal(w, err)
		}
	}
	// A new password in the place of the first. The power goes after each write, and
	// in the middle of it: always one of the two opens, never both.
	if err := l.Set(0, "two", key); err != nil {
		t.Fatal(err)
	}
	before := bytes.Clone(disk)
	for cut := range 4 {
		copy(disk, before)
		n, stop := 0, errors.New("the power is gone")
		w := writer(func(b []byte, at int64) (int, error) {
			if n++; n > (cut+1)/2 {
				if cut%2 == 0 {
					copy(disk[at:], b[:512]) // only its beginning got there
				}
				return 0, stop
			}
			return disk.WriteAt(b, at)
		})
		c := *l
		if err := c.Write(w, safe); err != nil && err != stop {
			t.Fatal(err)
		}
		r, err := ReadLocks(disk)
		if err != nil || r == nil {
			t.Fatal(cut, err)
		}
		_, _, one := r.Key("one")
		_, _, two := r.Key("two")
		if (one == nil) == (two == nil) || cut == 0 && one != nil || cut == 3 && two != nil {
			t.Fatal("after cut", cut, one, two)
		}
	}
	clear(disk[8:Page])
	clear(disk[secondLocks+8:][:Page-8])
	if _, err := ReadLocks(disk); err == nil {
		t.Fatal("damaged locks are not noticed: the disk would be formatted")
	}
}

type writer func([]byte, int64) (int, error)

func (w writer) WriteAt(b []byte, at int64) (int, error) { return w(b, at) }
