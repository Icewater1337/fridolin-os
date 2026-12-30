package parts

import (
	"errors"
	"io"
)

// State says which slot counts. It is one sector, written in turn at the first and
// at the second page of its partition, so that the one before is whole while
// it is written. The newest whole one counts.
//
//	  0  "FOSBOOT1"
//	  8  number of this state, always one more
//	 16  the slot that counts, 0 or 1
//	 17  the slot on trial plus 1, 0 for none
//	 18  how often the loader may still start that one
//	 19  starts since the system last said that it is well
//	 20  the slot whose trial failed last plus 1, 0 for none
//	508  checksum of the bytes before
//
// The third page holds options for the kernel, added to those of the system:
// "FOSOPT1\0", a checksum of the rest, the text.
type State struct {
	Number  uint64
	Current int
	Trial   int // -1 for none
	Tries   int
	Starts  int
	Failed  int // -1 for none
}

const (
	stateMagic   = "FOSBOOT1"
	optionsMagic = "FOSOPT1\x00"
	optionsAt    = 2 * Page
	RecordAt     = 16 * Page // the last words of a kernel that broke
	StateSize    = 1 << 20
)

func ReadState(r io.ReaderAt) (State, error) {
	s, found := State{Trial: -1, Failed: -1}, false
	for i := range int64(2) {
		b := make([]byte, 512)
		if _, err := r.ReadAt(b, i*Page); err != nil {
			return s, err
		}
		if string(b[:8]) != stateMagic || Sum(b[:508]) != le.Uint32(b[508:]) || found && le.Uint64(b[8:]) < s.Number {
			continue
		}
		s = State{le.Uint64(b[8:]), int(b[16] & 1), int(b[17]) - 1, int(b[18]), int(b[19]), int(b[20]) - 1}
		found = true
	}
	if !found {
		return s, errors.New("there is no state on this disk")
	}
	return s, nil
}

// WriteState writes the state that follows s. The caller has to make it safe.
func WriteState(w io.WriterAt, s State) error {
	s.Number++
	b := make([]byte, Page)
	copy(b, stateMagic)
	le.PutUint64(b[8:], s.Number)
	b[16], b[17], b[18], b[19], b[20] = byte(s.Current), byte(s.Trial+1), byte(s.Tries), byte(s.Starts), byte(s.Failed+1)
	le.PutUint32(b[508:], Sum(b[:508]))
	_, err := w.WriteAt(b, int64(s.Number%2)*Page)
	return err
}

func ReadOptions(r io.ReaderAt) string {
	b := make([]byte, Page)
	if _, err := r.ReadAt(b, optionsAt); err != nil || string(b[:8]) != optionsMagic || Sum(b[12:]) != le.Uint32(b[8:]) {
		return ""
	}
	return text(b[12:])
}
func WriteOptions(w io.WriterAt, s string) error {
	if len(s) > 1500 {
		return errors.New("too many options")
	}
	b := make([]byte, Page)
	copy(b, optionsMagic)
	copy(b[12:], s)
	le.PutUint32(b[8:], Sum(b[12:]))
	_, err := w.WriteAt(b, optionsAt)
	return err
}
