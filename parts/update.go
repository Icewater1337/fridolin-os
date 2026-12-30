package parts

import (
	"bufio"
	"bytes"
	"compress/gzip"
	"crypto/ed25519"
	"crypto/sha512"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
	"runtime"
	"strings"
	"sync"
)

// An update is a system, compressed, with a signature before it:
//
//	 0  "FOSUPD1\0"
//	 8  signature (Ed25519) of "fridolin-os system\n" and the SHA-512 of the system
//	72  the system, as gzip has it
const updateMagic = "FOSUPD1\x00"

func signed(sum []byte) []byte { return append([]byte("fridolin-os system\n"), sum...) }

// WriteUpdate makes an update from a system. The pieces are compressed at once.
func WriteUpdate(w io.Writer, system io.ReadSeeker, key ed25519.PrivateKey) error {
	h := sha512.New()
	if _, err := io.Copy(h, system); err != nil {
		return err
	}
	if _, err := system.Seek(0, io.SeekStart); err != nil {
		return err
	}
	if _, err := w.Write(append([]byte(updateMagic), ed25519.Sign(key, signed(h.Sum(nil)))...)); err != nil {
		return err
	}
	for many := max(1, runtime.NumCPU()/2); ; {
		out := make([]bytes.Buffer, many)
		var all sync.WaitGroup
		var end error
		for i := range out {
			b := make([]byte, 8<<20)
			n, err := io.ReadFull(system, b)
			if n > 0 {
				all.Add(1)
				go func() {
					defer all.Done()
					z, _ := gzip.NewWriterLevel(&out[i], 6)
					z.Write(b[:n])
					z.Close()
				}()
			}
			if err != nil {
				end = err
				break
			}
		}
		all.Wait()
		for i := range out {
			if _, err := w.Write(out[i].Bytes()); err != nil {
				return err
			}
		}
		if end == io.EOF || end == io.ErrUnexpectedEOF {
			return nil
		} else if end != nil {
			return end
		}
	}
}

// Keys reads public keys, one in base64 on each line.
func Keys(text string) (l []ed25519.PublicKey) {
	for _, s := range strings.Fields(text) {
		if b, err := base64.StdEncoding.DecodeString(s); err == nil && len(b) == ed25519.PublicKeySize {
			l = append(l, b)
		}
	}
	return l
}

// Slot is where a system can be written.
type Slot interface {
	io.ReaderAt
	io.WriterAt
	Sync() error
}

// What an update may be.
type Rules struct {
	Arch     uint32
	Room     int64 // the length of the slot
	Keys     []ed25519.PublicKey
	Unsigned bool  // or without a signature
	Since    int64 // not made before this, see System
	Tell     func(s *System, done int64)
}

// Check reads an update, or a bare system, to its end and says whether PutSystem
// would take it.
func Check(from io.Reader, r Rules) (*System, error) {
	s, _, err := through(nil, from, r)
	return s, err
}

// PutSystem writes an update, or a bare system, into a slot that is not in use.
// The slot has a system only when all of it is there and right: its first page is
// cleared before anything else, and written after everything else is safe.
func PutSystem(to Slot, from io.Reader, r Rules) (*System, error) {
	s, first, err := through(to, from, r)
	if err != nil {
		return nil, err
	}
	if err := to.Sync(); err != nil {
		return nil, err
	}
	// Read again what the disk has made of it, before it counts.
	c := &Checker{}
	c.Write(first)
	if _, err := io.Copy(c, io.NewSectionReader(to, Page, s.Length-Page)); err != nil {
		return nil, fmt.Errorf("the disk did not keep it: %w", err)
	}
	if err := c.Done(); err != nil {
		return nil, err
	}
	if _, err := to.WriteAt(first, 0); err != nil {
		return nil, err
	}
	return s, to.Sync()
}

// through looks at all of an update and gives its first page. If there is a slot,
// the rest is in it then, not yet safe.
func through(to Slot, from io.Reader, r Rules) (*System, []byte, error) {
	fail := func(err error) (*System, []byte, error) { return nil, nil, err }
	in := bufio.NewReaderSize(from, 1<<20)
	head, err := in.Peek(72)
	if err != nil {
		return fail(errors.New("that is no update"))
	}
	var signature []byte
	var body io.Reader = in
	switch string(head[:8]) {
	case updateMagic:
		signature = bytes.Clone(head[8:72])
		in.Discard(72)
		if body, err = gzip.NewReader(in); err != nil {
			return fail(err)
		}
	case systemMagic:
	default:
		return fail(errors.New("that is no update"))
	}
	if signature == nil && !r.Unsigned {
		return fail(errors.New("it is not signed"))
	}
	if len(r.Keys) == 0 && !r.Unsigned {
		return fail(errors.New("this system knows no key, so it cannot tell who made the update"))
	}
	first := make([]byte, Page)
	if _, err := io.ReadFull(body, first); err != nil {
		return fail(err)
	}
	s, err := ReadSystem(bytes.NewReader(first))
	switch {
	case err != nil:
		return fail(err)
	case s.Arch != r.Arch:
		return fail(errors.New("it is for another kind of processor"))
	case s.Made < r.Since:
		return fail(fmt.Errorf("version %s is older than what runs. To take it anyway: older", s.Version))
	case s.Length > r.Room:
		return fail(fmt.Errorf("it has %d MB, but there is only room for %d MB", s.Length>>20, r.Room>>20))
	}
	if to != nil {
		if _, err := to.WriteAt(make([]byte, Page), 0); err != nil {
			return fail(err)
		}
		if err := to.Sync(); err != nil {
			return fail(err)
		}
	}
	h, c := sha512.New(), &Checker{}
	h.Write(first)
	c.Write(first)
	b := make([]byte, 1<<20)
	for at := int64(Page); ; {
		n, err := io.ReadFull(body, b)
		if n > 0 {
			h.Write(b[:n])
			if _, err := c.Write(b[:n]); err != nil {
				return fail(err)
			}
			if to != nil {
				if _, err := to.WriteAt(b[:n], at); err != nil {
					return fail(err)
				}
			}
			at += int64(n)
			if r.Tell != nil {
				r.Tell(s, at)
			}
		}
		if err == io.EOF || err == io.ErrUnexpectedEOF {
			break
		} else if err != nil {
			return fail(err)
		}
	}
	if err := c.Done(); err != nil {
		return fail(err)
	}
	good := r.Unsigned
	for _, k := range r.Keys {
		good = good || signature != nil && ed25519.Verify(k, signed(h.Sum(nil)), signature)
	}
	if !good {
		return fail(errors.New("nobody whom this system trusts has signed it"))
	}
	return s, first, nil
}

// Update puts a system into the slot that is not in use and has the loader try it
// at the next start. How often it may, says tries.
func Update(state Slot, slots [2]Slot, running int, from io.Reader, r Rules, tries int) (*System, error) {
	st, err := ReadState(state)
	if err != nil {
		return nil, err
	}
	if st.Trial >= 0 || st.Current != running {
		return nil, errors.New("the running version is still on trial itself")
	}
	other := 1 - running
	s, err := PutSystem(slots[other], from, r)
	if err != nil {
		return nil, err
	}
	st.Trial, st.Tries, st.Failed = other, tries, -1
	if err := WriteState(state, st); err != nil {
		return nil, err
	}
	return s, state.Sync()
}
