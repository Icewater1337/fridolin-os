package parts

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/pbkdf2"
	"crypto/rand"
	"crypto/sha256"
	"errors"
	"io"
	"time"
)

// Locks is what stands before encrypted data: its key, itself encrypted, once for
// each password that opens it. So a password can change without writing the data
// anew. There are two of it, and each is written alone: one of them is always whole.
//
//	0    "FOSLOCK1"
//	8    number, higher with each change
//	16   the page where the data begins, counted from here
//	64   eight locks of 160 bytes:
//	     0   kind: 0 none, 1 a password
//	     4   rounds of PBKDF2 with SHA-256
//	     8   salt, 32 bytes
//	     40  the key, 64 bytes, encrypted with AES-256-GCM, 12 bytes nonce before and 16 after
//	4092 checksum
type Locks struct {
	page   [Page]byte
	number uint64
}

const (
	locksMagic  = "FOSLOCK1"
	LocksLength = 1 << 20 // before the data
	secondLocks = LocksLength / 2
	lockSize    = 160
	KeyLength   = 64
	fewest      = 600_000 // rounds, on any computer
	most        = 1 << 30
)

var ErrPassword = errors.New("that is not the password")

// NewLocks makes a new key, and locks without any password.
func NewLocks() (*Locks, []byte, error) {
	l, key := new(Locks), make([]byte, KeyLength)
	_, err := rand.Read(key)
	copy(l.page[:], locksMagic)
	le.PutUint64(l.page[16:], LocksLength/Page)
	return l, key, err
}

// ReadLocks gives nil if there are none.
func ReadLocks(r io.ReaderAt) (*Locks, error) {
	// A file system that is not encrypted: whatever lies in it is not ours.
	b := make([]byte, 16*Page)
	if _, err := r.ReadAt(b, 0); err != nil {
		return nil, err
	}
	if string(b[8*Page:][:8]) == "FOSDISK1" || string(b[9*Page:][:8]) == "FOSDISK1" {
		return nil, nil
	}
	var found *Locks
	broken := false
	for _, at := range []int64{0, secondLocks} {
		l := new(Locks)
		if _, err := r.ReadAt(l.page[:], at); err != nil {
			return nil, err
		}
		if string(l.page[:8]) != locksMagic {
			continue
		}
		l.number = le.Uint64(l.page[8:])
		if Sum(l.page[:Page-4]) != le.Uint32(l.page[Page-4:]) {
			broken = true
		} else if found == nil || l.number > found.number {
			found = l
		}
	}
	if found == nil && broken {
		return nil, errors.New("what the key is locked with is damaged")
	}
	return found, nil
}

// First is the page where the data begins.
func (l *Locks) First() int64 { return int64(le.Uint64(l.page[16:])) }

func (l *Locks) lock(i int) []byte { return l.page[64+i*lockSize:][:lockSize] }

func open(b []byte, password string) (cipher.AEAD, error) {
	k, err := pbkdf2.Key(sha256.New, password, b[8:40], int(le.Uint32(b[4:])), 32)
	if err != nil {
		return nil, err
	}
	c, err := aes.NewCipher(k)
	if err != nil {
		return nil, err
	}
	return cipher.NewGCM(c)
}

// Key gives the key if a lock takes this password, and which lock did.
func (l *Locks) Key(password string) ([]byte, int, error) {
	for i := range 8 {
		b := l.lock(i)
		if le.Uint32(b) != 1 || le.Uint32(b[4:]) > most {
			continue
		}
		c, err := open(b, password)
		if err != nil {
			return nil, 0, err
		}
		if key, err := c.Open(nil, b[40:52], b[52:132], b[:40]); err == nil {
			return key, i, nil
		}
	}
	return nil, 0, ErrPassword
}

// Free is a place for a further lock, or -1.
func (l *Locks) Free() int {
	for i := range 8 {
		if le.Uint32(l.lock(i)) == 0 {
			return i
		}
	}
	return -1
}

// Set puts a lock with this password in place i.
func (l *Locks) Set(i int, password string, key []byte) error {
	b := l.lock(i)
	clear(b)
	le.PutUint32(b, 1)
	le.PutUint32(b[4:], uint32(rounds()))
	if _, err := rand.Read(b[8:52]); err != nil {
		return err
	}
	c, err := open(b, password)
	if err != nil {
		return err
	}
	c.Seal(b[52:52], b[40:52], key, b[:40])
	return nil
}

// Write replaces both, one after the other; safe makes the disk keep what it has.
func (l *Locks) Write(w io.WriterAt, safe func() error) error {
	l.number++
	le.PutUint64(l.page[8:], l.number)
	le.PutUint32(l.page[Page-4:], Sum(l.page[:Page-4]))
	for _, at := range []int64{secondLocks, 0} {
		if _, err := w.WriteAt(l.page[:], at); err != nil {
			return err
		}
		if err := safe(); err != nil {
			return err
		}
	}
	return nil
}

// rounds makes a guess take most of a second here: slow for who tries many, and not
// for who types one.
func rounds() int {
	const some = 200_000
	t := time.Now()
	pbkdf2.Key(sha256.New, "how long?", make([]byte, 32), some, 32)
	took := time.Since(t)
	return min(max(fewest, int(float64(some)*0.7/max(took.Seconds(), 1e-6))), most)
}
