package main

import (
	"bytes"
	"compress/flate"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/netip"
	"sync"
	"time"

	"fridolin-os/pc"
)

// The line between a PC's keeper and the service outside (pcs.go), with many streams
// (mux.go). From outside come: somebody who looks and types, a press on the power
// button, a connection to a port of the machine. From inside: connections that the
// machine makes. Whoever opened the stream says first what it is for; the other one
// answers with one byte, 0 if that goes well.

type pcWish struct {
	Do   string `json:"do"`
	To   string `json:"to,omitempty"`
	Port int    `json:"port,omitempty"` // or how much is left in the battery
}

const longestMessage = 32 << 20 // more than a whole screen

// Messages in a stream: 4 bytes how long, then that.
func putMessage(w io.Writer, b []byte) error {
	_, err := w.Write(append(binary.LittleEndian.AppendUint32(make([]byte, 0, 4+len(b)), uint32(len(b))), b...))
	return err
}
func getMessage(r io.Reader, most int) ([]byte, error) {
	var h [4]byte
	if _, err := io.ReadFull(r, h[:]); err != nil {
		return nil, err
	}
	n := int(binary.LittleEndian.Uint32(h[:]))
	if n < 0 || n > most {
		return nil, errors.New("a message that is too long")
	}
	b := make([]byte, n)
	_, err := io.ReadFull(r, b)
	return b, err
}

// ---- inside: the keeper ----

func (k *pcKeeper) listen(line io.ReadWriteCloser) *mux {
	m := newMuxOf(pcRoom, line, false, 256, func(s *stream, text []byte) {
		var w pcWish
		json.Unmarshal(text, &w)
		if w.Do != "connect" {
			defer s.Close()
		}
		switch w.Do {
		case "screen":
			s.Write([]byte{0})
			k.watch(s)
		case "button":
			if k.machine.PressPower() {
				s.Write([]byte{0})
			}
		case "battery":
			k.machine.Battery(byte(min(max(w.Port, 0), 100)))
			s.Write([]byte{0})
		case "connect":
			if k.net.Connect(uint16(w.Port), s, func() { s.Write([]byte{0}) }) != nil {
				s.Close()
			}
		}
	})
	go func() { // without the service nobody can use it
		<-m.over
		k.finish(0)
	}()
	return m
}

// What somebody at the screen does: the first byte says what it is.
const (
	handKey   = 1 // [key, down]
	handPoint = 2 // [x, y, buttons, wheel], the first two of 16 bits
	handSeen  = 3 // the last picture is there: another one, please
	handGone  = 4 // let go of all keys
	handAgain = 5 // the whole picture
)

// watch shows the screen to somebody, and does what they do. A picture is sent only
// when the last one has arrived, so none waits in line behind others.
func (k *pcKeeper) watch(s io.ReadWriter) {
	var mu sync.Mutex
	change := sync.NewCond(&mu)
	ready, over, whole := true, false, false
	touched := time.Now()
	defer k.machine.Keyboard.Release()
	go func() {
		for {
			b, err := getMessage(s, 64)
			mu.Lock()
			if err != nil {
				over = true
				change.Broadcast()
				mu.Unlock()
				return
			}
			switch {
			case len(b) == 3 && b[0] == handKey:
				k.machine.Keyboard.Key(b[1], b[2] != 0)
			case len(b) == 7 && b[0] == handPoint:
				k.machine.Pointer.Move(int(binary.LittleEndian.Uint16(b[1:])), int(binary.LittleEndian.Uint16(b[3:])), b[5], int(int8(b[6])))
			case len(b) == 1 && b[0] == handSeen:
				ready = true
			case len(b) == 1 && b[0] == handGone:
				k.machine.Keyboard.Release()
			case len(b) == 1 && b[0] == handAgain:
				whole, ready = true, true
			}
			touched = time.Now()
			change.Broadcast()
			mu.Unlock()
		}
	}()
	v := k.machine.Screen.View()
	last := [2]int{-1, 0}
	var pack bytes.Buffer
	press, _ := flate.NewWriter(&pack, flate.BestSpeed)
	for {
		mu.Lock()
		for !ready && !over {
			change.Wait()
		}
		if over {
			mu.Unlock()
			return
		}
		if whole {
			v, last, whole = k.machine.Screen.View(), [2]int{-1, 0}, false
		}
		still := time.Since(touched)
		mu.Unlock()
		w, h, news := v.Look()
		if len(news) == 0 && last == [2]int{w, h} {
			// Quickly after somebody has done something, else not so often.
			time.Sleep(min(max(still/16, 15*time.Millisecond), 100*time.Millisecond))
			continue
		}
		last = [2]int{w, h}
		pack.Reset()
		for _, n := range []int{w, h, len(news)} {
			pack.Write([]byte{byte(n), byte(n >> 8)})
		}
		press.Reset(&pack)
		for _, t := range news {
			press.Write([]byte{byte(t.X), byte(t.X >> 8), byte(t.Y), byte(t.Y >> 8), byte(t.W), byte(t.H)})
			press.Write(t.RGB)
		}
		press.Close()
		mu.Lock()
		ready = false
		mu.Unlock()
		if putMessage(s, pack.Bytes()) != nil {
			return
		}
		time.Sleep(15 * time.Millisecond)
	}
}

// outside is the way out of the machine's network: through the service.
type outside struct {
	line *mux
	log  func(string, ...any)
	mu   sync.Mutex
	told map[string]bool
}

// tell writes into the PC's log, once, what is not allowed: whoever wants to allow it
// needs to know. What it does reach stays out of the log; that is nobody's business.
func (o *outside) tell(f string, a ...any) {
	s := fmt.Sprintf(f, a...)
	o.mu.Lock()
	defer o.mu.Unlock()
	if !o.told[s] && len(o.told) < 200 {
		if o.told == nil {
			o.told = map[string]bool{}
		}
		o.told[s] = true
		o.log("%s", s)
	}
}

func (o *outside) ask(w pcWish) (*stream, error) {
	b, _ := json.Marshal(w)
	s, err := o.line.open(b)
	if err != nil {
		return nil, err
	}
	var ok [1]byte
	if _, err := io.ReadFull(s, ok[:]); err != nil || ok[0] != 0 {
		s.Close()
		if ok[0] == 1 && w.To != "" {
			o.tell("it wanted to reach %s %s, which is not allowed", w.Do, w.To)
		}
		return nil, errors.New("refused")
	}
	return s, nil
}
func (o *outside) Dial(network string, to netip.AddrPort) (pc.Stream, error) {
	s, err := o.ask(pcWish{Do: network, To: to.String()})
	if err != nil {
		return nil, err
	}
	if network == "udp" {
		return packets{s}, nil
	}
	return s, nil
}
func (o *outside) Names(q []byte) ([]byte, error) {
	s, err := o.ask(pcWish{Do: "names"})
	if err != nil {
		return nil, err
	}
	defer s.Close()
	if err := putMessage(s, q); err != nil {
		return nil, err
	}
	return getMessage(s, 1<<16)
}

// packets keeps the pieces apart that a stream would run together.
type packets struct{ s *stream }

func (p packets) Read(b []byte) (int, error) {
	m, err := getMessage(p.s, 1<<16)
	return copy(b, m), err
}
func (p packets) Write(b []byte) (int, error) { return len(b), putMessage(p.s, b) }
func (p packets) Close() error                { return p.s.Close() }
func (p packets) CloseWrite() error           { return p.s.CloseWrite() }
