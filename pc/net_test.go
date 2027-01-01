package pc

import (
	"bytes"
	"errors"
	"io"
	"maps"
	"math/rand"
	"net/netip"
	"slices"
	"sync"
	"testing"
	"time"
)

// Two of our routers at one cable: each takes the other for the machine. Only the
// address of whom it is for has to be changed on the way.

type pipe struct {
	mu   sync.Mutex
	c    *sync.Cond
	data []byte
	over bool
}

func newPipe() *pipe { p := &pipe{}; p.c = sync.NewCond(&p.mu); return p }
func (p *pipe) Write(b []byte) (int, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.over {
		return 0, io.ErrClosedPipe
	}
	p.data = append(p.data, b...)
	p.c.Broadcast()
	return len(b), nil
}
func (p *pipe) Read(b []byte) (int, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	for len(p.data) == 0 && !p.over {
		p.c.Wait()
	}
	if len(p.data) == 0 {
		return 0, io.EOF
	}
	n := copy(b, p.data)
	p.data = p.data[n:]
	return n, nil
}
func (p *pipe) end() { p.mu.Lock(); p.over = true; p.c.Broadcast(); p.mu.Unlock() }

type side struct{ in, out *pipe }

func (s side) Read(b []byte) (int, error)  { return s.in.Read(b) }
func (s side) Write(b []byte) (int, error) { return s.out.Write(b) }
func (s side) CloseWrite() error           { s.out.end(); return nil }
func (s side) Close() error                { s.in.end(); s.out.end(); return nil }
func twoSides() (side, side)               { a, b := newPipe(), newPipe(); return side{a, b}, side{b, a} }

type world struct {
	dial  func(network string, to netip.AddrPort) (Stream, error)
	names func([]byte) ([]byte, error)
}

func (w world) Dial(n string, to netip.AddrPort) (Stream, error) { return w.dial(n, to) }
func (w world) Names(q []byte) ([]byte, error)                   { return w.names(q) }

// whole says whether the sums in a frame are right.
func whole(f []byte) bool {
	p := f[14:]
	if be.Uint16(f[12:]) != 0x0800 {
		return true
	}
	body := p[20:]
	s := pseudo(p[9], [4]byte(p[12:16]), len(body))
	return sum(0, p[:20]) == 0xffff && (p[9] == 1 || p[9] == 17 && be.Uint16(body[6:]) == 0 || sum(s, body) == 0xffff)
}

// cable joins two. lost: so many of a thousand frames get lost.
func cable(t *testing.T, lost int, out Outside) (*Net, *Net) {
	return cableTo(t, machineAt, lost, out)
}

// cableTo: at is whom the first one calls.
func cableTo(t *testing.T, at [4]byte, lost int, out Outside) (*Net, *Net) {
	var a, b *Net
	var mu sync.Mutex
	r := rand.New(rand.NewSource(1))
	to := func(n **Net, from [4]byte) func([]byte) bool {
		return func(f []byte) bool {
			if !whole(f) {
				t.Errorf("wrong sums: % x", f[:min(len(f), 60)])
			}
			mu.Lock()
			gone := r.Intn(1000) < lost
			mu.Unlock()
			if !gone && be.Uint16(f[12:]) == 0x0800 {
				copy(f[30:], from[:])
				(*n).Take(f, true)
			}
			return true
		}
	}
	a = NewNet(to(&b, at), world{}, t.Logf)
	b = NewNet(to(&a, routerAt), out, t.Logf)
	return a, b
}

func content(n int) []byte {
	b := make([]byte, n)
	rand.New(rand.NewSource(int64(n))).Read(b)
	return b
}

func within(t *testing.T, d time.Duration, what string, f func()) {
	t.Helper()
	done := make(chan struct{})
	go func() { f(); close(done) }()
	select {
	case <-done:
	case <-time.After(d):
		t.Fatal("too slow: ", what)
	}
}

func TestStreams(t *testing.T) {
	for _, lost := range []int{0, 5} {
		size := 8 << 20
		if lost > 0 {
			size = 1 << 20
		}
		far := make(chan Stream, 1)
		a, b := cable(t, lost, world{dial: func(string, netip.AddrPort) (Stream, error) {
			x, y := twoSides()
			far <- y
			return x, nil
		}})
		mine, theirs := twoSides()
		within(t, 10*time.Second, "to connect", func() {
			if err := a.Connect(80, theirs, func() {}); err != nil {
				t.Error(err)
			}
		})
		other := <-far
		there, back := content(size), content(size+1)
		start := time.Now()
		within(t, 50*time.Second, "to move bytes", func() {
			go func() { mine.Write(there); mine.CloseWrite() }()
			go func() { other.Write(back); other.CloseWrite() }()
			var wg sync.WaitGroup
			for _, x := range []struct {
				from Stream
				want []byte
			}{{other, there}, {mine, back}} {
				wg.Add(1)
				go func() {
					defer wg.Done()
					if got, _ := io.ReadAll(x.from); !bytes.Equal(got, x.want) {
						t.Errorf("%d bytes arrived instead of %d, or others", len(got), len(x.want))
					}
				}()
			}
			wg.Wait()
		})
		t.Logf("%d of 1000 lost: %d MB in both directions in %v", lost, size>>20, time.Since(start))
		time.Sleep(50 * time.Millisecond)
		if lost == 0 {
			for _, n := range []*Net{a, b} {
				n.mu.Lock()
				for _, c := range n.conns {
					if !c.ended.Load() {
						t.Error("a connection is left")
					}
				}
				n.mu.Unlock()
			}
		}
	}
}

// Who reads slowly gets everything too, also when the other side has closed long ago and
// knows the connection no more.
func TestSlowEnd(t *testing.T) {
	far := make(chan Stream, 1)
	a, _ := cable(t, 0, world{dial: func(string, netip.AddrPort) (Stream, error) {
		x, y := twoSides()
		far <- y
		return slowly{x}, nil
	}})
	mine, theirs := twoSides()
	within(t, 30*time.Second, "to move bytes", func() {
		if err := a.Connect(80, theirs, func() {}); err != nil {
			t.Error(err)
			return
		}
		other := <-far
		other.CloseWrite()
		want := content(900_000) // less than fits on the way
		mine.Write(want)
		mine.CloseWrite()
		if got, _ := io.ReadAll(other); !bytes.Equal(got, want) {
			t.Errorf("%d bytes arrived instead of %d, or others", len(got), len(want))
		}
	})
}

type slowly struct{ Stream }

func (s slowly) Write(b []byte) (int, error) {
	time.Sleep(100 * time.Microsecond)
	return s.Stream.Write(b)
}

func TestRefused(t *testing.T) {
	a, _ := cable(t, 0, world{dial: func(string, netip.AddrPort) (Stream, error) { return nil, errors.New("no") }})
	_, s := twoSides()
	within(t, 5*time.Second, "to be refused", func() {
		if a.Connect(80, s, func() {}) == nil {
			t.Error("connected with nobody")
		}
	})
}

// A slow reader must stop the writer and not fill the memory.
func TestSlowReader(t *testing.T) {
	far := make(chan Stream, 1)
	a, b := cable(t, 0, world{dial: func(string, netip.AddrPort) (Stream, error) {
		r, w := io.Pipe()
		far <- &halves{r: r}
		return &halves{w: w, r: hung{}}, nil
	}})
	mine, theirs := twoSides()
	if err := a.Connect(80, theirs, func() {}); err != nil {
		t.Fatal(err)
	}
	other := <-far
	want := content(6 << 20)
	mine.Write(want)
	mine.CloseWrite()
	time.Sleep(300 * time.Millisecond)
	b.mu.Lock()
	conns := slices.Collect(maps.Values(b.conns))
	b.mu.Unlock() // a connection's lock comes before this one
	for _, c := range conns {
		c.mu.Lock()
		if c.inside > netRoom {
			t.Errorf("%d bytes wait", c.inside)
		}
		c.mu.Unlock()
	}
	within(t, 20*time.Second, "to read all", func() {
		if got, _ := io.ReadAll(other); !bytes.Equal(got, want) {
			t.Errorf("%d bytes arrived instead of %d, or others", len(got), len(want))
		}
	})
}

type hung struct{}

func (hung) Read([]byte) (int, error) { select {} }

type halves struct {
	r io.Reader
	w *io.PipeWriter
}

func (h *halves) Read(b []byte) (int, error)  { return h.r.Read(b) }
func (h *halves) Write(b []byte) (int, error) { return h.w.Write(b) }
func (h *halves) CloseWrite() error           { return h.w.Close() }
func (h *halves) Close() error {
	if h.w != nil {
		h.w.Close()
	}
	return nil
}

// ask sends one frame and returns the next that comes.
func ask(t *testing.T, out Outside, f []byte) []byte {
	t.Helper()
	got := make(chan []byte, 10)
	n := NewNet(func(f []byte) bool { got <- f; return true }, out, t.Logf)
	n.Take(f, true)
	select {
	case a := <-got:
		if !whole(a) {
			t.Error("wrong sums")
		}
		return a
	case <-time.After(3 * time.Second):
		t.Fatal("no answer")
		return nil
	}
}

var myMAC = []byte{0x52, 0x54, 0, 1, 2, 3}

func frame(kind uint16, p ...[]byte) []byte {
	return bytes.Join(append([][]byte{routerMAC[:], myMAC, {byte(kind >> 8), byte(kind)}}, p...), nil)
}
func packet(kind byte, to [4]byte, body []byte) []byte {
	h := make([]byte, 20)
	h[0], h[8], h[9] = 0x45, 64, kind
	be.PutUint16(h[2:], uint16(20+len(body)))
	copy(h[12:], machineAt[:])
	copy(h[16:], to[:])
	return frame(0x0800, h, body)
}
func dgram(from, to uint16, data []byte) []byte {
	h := make([]byte, 8)
	be.PutUint16(h, from)
	be.PutUint16(h[2:], to)
	be.PutUint16(h[4:], uint16(8+len(data)))
	return append(h, data...)
}

func TestWhoIs(t *testing.T) {
	q := append([]byte{0, 1, 8, 0, 6, 4, 0, 1}, myMAC...)
	q = append(append(append(q, machineAt[:]...), make([]byte, 6)...), routerAt[:]...)
	a := ask(t, world{}, frame(0x0806, q))
	if !bytes.Equal(a[:6], myMAC) || a[21] != 2 || !bytes.Equal(a[22:28], routerMAC[:]) || !bytes.Equal(a[28:32], routerAt[:]) {
		t.Errorf("% x", a)
	}
}

func TestAddress(t *testing.T) {
	for kind, want := range map[byte]byte{1: 2, 3: 5} {
		q := make([]byte, 240)
		q[0], q[1], q[2] = 1, 1, 6
		copy(q[4:], "abcd")
		copy(q[28:], myMAC)
		be.PutUint32(q[236:], 0x63825363)
		q = append(q, 53, 1, kind, 255)
		a := ask(t, world{}, packet(17, [4]byte{255, 255, 255, 255}, dgram(68, 67, q)))[42:]
		if a[0] != 2 || string(a[4:8]) != "abcd" || !bytes.Equal(a[16:20], machineAt[:]) || a[242] != want {
			t.Errorf("kind %d: % x", kind, a)
		}
	}
}

func TestNamesAndEcho(t *testing.T) {
	q := append([]byte("id\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00"), "\x01a\x00\x00\x01\x00\x01"...)
	w := world{names: func(b []byte) ([]byte, error) { return append(append([]byte(nil), b...), "answer"...), nil }}
	if a := ask(t, w, packet(17, routerAt, dgram(5000, 53, q))); string(a[42:]) != string(q)+"answer" {
		t.Errorf("%q", a[42:])
	}
	// One that is too long says "ask by TCP".
	w.names = func(b []byte) ([]byte, error) { return append(append([]byte(nil), b...), make([]byte, 3000)...), nil }
	if a := ask(t, w, packet(17, routerAt, dgram(5000, 53, q)))[42:]; len(a) != len(q) || a[2]&2 == 0 {
		t.Errorf("%q", a)
	}
	if a := ask(t, w, packet(1, routerAt, []byte{8, 0, 0, 0, 1, 2, 3, 4, 'h', 'i'})); a[34] != 0 || string(a[42:]) != "hi" || sum(0, a[34:]) != 0xffff {
		t.Errorf("% x", a)
	}
}

// By TCP too, and with an answer that is too long for a packet.
func TestLongNames(t *testing.T) {
	q := append([]byte("id\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00"), "\x01a\x00\x00\x01\x00\x01"...)
	long := append(append([]byte(nil), q...), make([]byte, 3000)...)
	a, _ := cableTo(t, routerAt, 0, world{names: func(b []byte) ([]byte, error) { return long, nil }})
	mine, theirs := twoSides()
	within(t, 10*time.Second, "to get an answer", func() {
		if err := a.Connect(53, theirs, func() {}); err != nil {
			t.Error(err)
			return
		}
		for range 2 {
			mine.Write(append([]byte{0, byte(len(q))}, q...))
			got := make([]byte, 2+len(long))
			if _, err := io.ReadFull(mine, got); err != nil || !bytes.Equal(got[2:], long) || int(be.Uint16(got)) != len(long) {
				t.Errorf("%v %q", err, got[:20])
			}
		}
		mine.CloseWrite()
		if b, _ := io.ReadAll(mine); len(b) != 0 {
			t.Errorf("%q", b)
		}
	})
}

func TestDatagrams(t *testing.T) {
	mine, theirs := twoSides()
	got := make(chan []byte, 1)
	n := NewNet(func(f []byte) bool { got <- f; return true }, world{dial: func(network string, to netip.AddrPort) (Stream, error) {
		if network != "udp" || to.String() != "9.8.7.6:123" {
			t.Errorf("%s %v", network, to)
		}
		return theirs, nil
	}}, t.Logf)
	n.Take(packet(17, [4]byte{9, 8, 7, 6}, dgram(5000, 123, []byte("what time?"))), true)
	b := make([]byte, 100)
	k, _ := mine.Read(b)
	if string(b[:k]) != "what time?" {
		t.Errorf("%q", b[:k])
	}
	mine.Write([]byte("late"))
	if a := <-got; string(a[42:]) != "late" || !whole(a) || !bytes.Equal(a[26:30], []byte{9, 8, 7, 6}) {
		t.Errorf("% x", a)
	}
}

// Whatever a machine sends, we go on.
func TestNonsense(t *testing.T) {
	n := NewNet(func([]byte) bool { return true }, world{
		dial:  func(string, netip.AddrPort) (Stream, error) { return nil, errors.New("no") },
		names: func([]byte) ([]byte, error) { return nil, errors.New("no") },
	}, t.Logf)
	r := rand.New(rand.NewSource(7))
	for range 200_000 {
		f := make([]byte, r.Intn(120))
		r.Read(f)
		if len(f) > 38 && r.Intn(10) > 0 {
			f[12], f[13], f[14] = 8, byte(r.Intn(2)*6), 0x40|byte(r.Intn(8))
			f[16], f[17], f[20], f[21] = 0, byte(len(f)-14), 0, 0
			f[23] = []byte{1, 6, 17}[r.Intn(3)]
			if r.Intn(2) == 0 {
				copy(f[30:], routerAt[:])
			}
			if len(f) > 48 {
				f[46] = byte(r.Intn(16)) << 4
				if r.Intn(3) == 0 {
					f[36], f[37] = 0, []byte{67, 53}[r.Intn(2)]
				}
			}
		}
		n.Take(f, true)
	}
}
