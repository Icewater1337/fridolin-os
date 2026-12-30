package main

import (
	"bufio"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"os"
	"sync"
	"time"
)

// Many streams over one line: that into a bucket. At one end sits the service
// that keeps the buckets, at the other a program nobody has to trust, so each
// side takes only what it has room for, and whoever breaks the rules loses the
// line.
//
// Everything travels in parts: 4 bytes the number of the stream, 1 byte what it
// is, 3 bytes how long the rest is.

const (
	muxOpen  = 1 // a new stream, with a request
	muxData  = 2
	muxEnd   = 3 // no more data from here
	muxReset = 4 // and none wanted from there
	muxMore  = 5 // there is room for so many bytes more

	muxPart = 32 << 10
	muxRoom = 256 << 10 // the usual room of a stream

	muxWithin = 30 * time.Second // a part has to get into the line, or it is dead
)

var errLine = errors.New("the line is gone")
var errDeaf = errors.New("nobody takes anything from the line")
var errReset = errors.New("the other end has closed the stream")

type mux struct {
	line   io.ReadWriteCloser
	opened func(s *stream, request []byte)
	most   int // streams that the other side may have open, or that still keep us busy
	room   int // so much may be under way in each direction of a stream; both ends agree

	out sync.Mutex

	mu      sync.Mutex
	streams map[uint32]*stream
	theirs  int
	next    uint32
	err     error
	over    chan struct{}
}

// newMux begins with one end of a line. Exactly one of the two is first.
func newMux(line io.ReadWriteCloser, first bool, most int, opened func(*stream, []byte)) *mux {
	return newMuxOf(muxRoom, line, first, most, opened)
}
func newMuxOf(room int, line io.ReadWriteCloser, first bool, most int, opened func(*stream, []byte)) *mux {
	m := &mux{line: line, opened: opened, most: most, room: room, streams: map[uint32]*stream{}, next: 2, over: make(chan struct{})}
	if first {
		m.next = 1
	}
	go m.listen()
	return m
}

func (m *mux) send(id uint32, kind byte, data []byte) error {
	b := make([]byte, 8, 8+len(data))
	binary.LittleEndian.PutUint32(b, id)
	binary.LittleEndian.PutUint32(b[4:], uint32(kind)|uint32(len(data))<<8)
	m.out.Lock()
	if l, ok := m.line.(interface{ SetWriteDeadline(time.Time) error }); ok {
		l.SetWriteDeadline(time.Now().Add(muxWithin)) // a device inside of a bucket has none
	}
	_, err := m.line.Write(append(b, data...))
	m.out.Unlock()
	if errors.Is(err, os.ErrDeadlineExceeded) {
		m.end(errDeaf)
	} else if err != nil {
		m.end(errLine)
	}
	return err
}

// open begins a stream.
func (m *mux) open(request []byte) (*stream, error) {
	if len(request) > muxPart {
		return nil, errors.New("the request is too long")
	}
	m.mu.Lock()
	if m.err != nil {
		m.mu.Unlock()
		return nil, m.err
	}
	s := newStream(m, m.next)
	m.streams[s.id] = s
	m.next += 2
	m.mu.Unlock()
	return s, m.send(s.id, muxOpen, request)
}

// end is the end of the line and of all that is on it.
func (m *mux) end(err error) {
	m.mu.Lock()
	first := m.err == nil
	if first {
		m.err = err
	}
	l := m.streams
	m.streams = map[uint32]*stream{}
	m.mu.Unlock()
	for _, s := range l {
		s.fail(errLine)
	}
	if first {
		m.line.Close()
		close(m.over)
	}
}

// why the line has ended.
func (m *mux) why() error {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.err
}

func (m *mux) listen() {
	r := bufio.NewReaderSize(m.line, 2*muxPart)
	var head [8]byte
	for {
		if _, err := io.ReadFull(r, head[:]); err != nil {
			m.end(errLine)
			return
		}
		id, w := binary.LittleEndian.Uint32(head[:]), binary.LittleEndian.Uint32(head[4:])
		kind, n := byte(w), int(w>>8)
		if n > muxPart {
			m.end(errors.New("a part that is too long"))
			return
		}
		data := make([]byte, n)
		if _, err := io.ReadFull(r, data); err != nil {
			m.end(errLine)
			return
		}
		if err := m.take(id, kind, data); err != nil {
			m.end(err)
			return
		}
	}
}

// take does what a part says. An error is a rule broken.
func (m *mux) take(id uint32, kind byte, data []byte) error {
	m.mu.Lock()
	s := m.streams[id]
	if kind == muxOpen {
		if s != nil || id%2 == m.next%2 {
			m.mu.Unlock()
			return errors.New("a stream that is there already")
		}
		if m.theirs >= m.most || m.err != nil {
			m.mu.Unlock()
			m.send(id, muxReset, nil)
			return nil
		}
		s = newStream(m, id)
		m.streams[id] = s
		m.theirs++
		m.mu.Unlock()
		go func() {
			m.opened(s, data)
			// Only now: who opens and resets would keep us busy without end.
			m.mu.Lock()
			m.theirs--
			m.mu.Unlock()
		}()
		return nil
	}
	m.mu.Unlock()
	if s == nil {
		return nil // closed here a moment ago
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	switch kind {
	case muxData:
		if s.ended || len(s.in)+s.owed+len(data) > m.room {
			return errors.New("more data than there is room for")
		}
		if s.closed {
			return nil
		}
		s.in = append(s.in, data...)
	case muxEnd:
		s.ended = true
		s.finished()
	case muxReset:
		s.err = errReset
		s.gone()
	case muxMore:
		if len(data) != 4 {
			return errors.New("no number")
		}
		s.room = min(s.room+int(min(binary.LittleEndian.Uint32(data), 1<<30)), m.room)
	default:
		return errors.New("an unknown kind of part")
	}
	s.news.Broadcast()
	return nil
}

// stream is one of them. For Go's libraries it is a connection.
type stream struct {
	m  *mux
	id uint32

	mu     sync.Mutex
	news   *sync.Cond
	in     []byte
	owed   int  // read here, and not yet said to the other side
	room   int  // what the other side has room for
	ended  bool // nothing more comes
	sent   bool // nothing more goes
	closed bool // nobody here wants it any more
	left   bool // out of the list
	err    error
	over   func() // called when it is reset or closed

	turn sync.Mutex // of those who write
}

func newStream(m *mux, id uint32) *stream {
	s := &stream{m: m, id: id, room: m.room}
	s.news = sync.NewCond(&s.mu)
	return s
}

// whenOver has f called when the other side resets the stream or the line ends.
func (s *stream) whenOver(f func()) {
	s.mu.Lock()
	s.over = f
	if s.err != nil {
		f()
	}
	s.mu.Unlock()
}

// gone takes it off the list. With s.mu held.
func (s *stream) gone() {
	if s.over != nil && s.err != nil {
		s.over()
	}
	if s.left {
		return
	}
	s.left = true
	go func() { // the two locks are taken in the other order elsewhere
		s.m.mu.Lock()
		defer s.m.mu.Unlock()
		if s.m.streams[s.id] == s {
			delete(s.m.streams, s.id)
		}
	}()
}
func (s *stream) finished() {
	if s.ended && s.sent {
		s.gone()
	}
}
func (s *stream) fail(err error) {
	s.mu.Lock()
	if s.err == nil {
		s.err = err
	}
	if s.over != nil {
		s.over()
	}
	s.news.Broadcast()
	s.mu.Unlock()
}

func (s *stream) Read(p []byte) (int, error) {
	if len(p) == 0 {
		return 0, nil
	}
	s.mu.Lock()
	for len(s.in) == 0 && !s.ended && s.err == nil && !s.closed {
		s.news.Wait()
	}
	if len(s.in) == 0 || s.closed {
		defer s.mu.Unlock()
		switch {
		case s.closed:
			return 0, net.ErrClosed
		case s.ended:
			return 0, io.EOF
		}
		return 0, s.err
	}
	n := copy(p, s.in)
	s.in = s.in[n:]
	if len(s.in) == 0 {
		s.in = nil
	}
	s.owed += n
	more := 0
	if s.owed >= s.m.room/4 && !s.ended && s.err == nil {
		more, s.owed = s.owed, 0
	}
	s.mu.Unlock()
	if more > 0 {
		s.m.send(s.id, muxMore, binary.LittleEndian.AppendUint32(nil, uint32(more)))
	}
	return n, nil
}
func (s *stream) Write(p []byte) (done int, err error) {
	s.turn.Lock()
	defer s.turn.Unlock()
	for len(p) > 0 {
		s.mu.Lock()
		for s.room == 0 && s.err == nil && !s.closed && !s.sent {
			s.news.Wait()
		}
		switch {
		case s.err != nil:
			err = s.err
		case s.closed || s.sent:
			err = net.ErrClosed
		}
		n := min(len(p), s.room, muxPart)
		s.room -= n
		s.mu.Unlock()
		if err != nil {
			return done, err
		}
		if err := s.m.send(s.id, muxData, p[:n]); err != nil {
			return done, err
		}
		done += n
		p = p[n:]
	}
	return done, nil
}

// CloseWrite says that nothing more comes from here.
func (s *stream) CloseWrite() error {
	s.turn.Lock()
	defer s.turn.Unlock()
	s.mu.Lock()
	again := s.sent || s.err != nil || s.closed
	s.sent = true
	s.finished()
	s.mu.Unlock()
	if again {
		return nil
	}
	return s.m.send(s.id, muxEnd, nil)
}
func (s *stream) Close() error {
	s.mu.Lock()
	again, done := s.closed, s.ended && s.sent || s.err != nil
	s.closed, s.in = true, nil
	s.gone()
	s.news.Broadcast()
	s.mu.Unlock()
	if again || done {
		return nil
	}
	return s.m.send(s.id, muxReset, nil)
}

type muxAddress struct{}

func (muxAddress) Network() string                 { return "bucket" }
func (muxAddress) String() string                  { return "bucket" }
func (s *stream) LocalAddr() net.Addr              { return muxAddress{} }
func (s *stream) RemoteAddr() net.Addr             { return muxAddress{} }
func (s *stream) SetDeadline(time.Time) error      { return nil } // whoever wants one closes it
func (s *stream) SetReadDeadline(time.Time) error  { return nil }
func (s *stream) SetWriteDeadline(time.Time) error { return nil }

// splice passes data on in both directions, until both are at their end.
func splice(a, b net.Conn) {
	var both sync.WaitGroup
	one := func(to, from net.Conn) {
		defer both.Done()
		if _, err := io.Copy(to, from); err != nil {
			to.Close()
			from.Close()
			return
		}
		if c, ok := to.(interface{ CloseWrite() error }); ok {
			c.CloseWrite()
		} else {
			to.Close()
		}
	}
	both.Add(2)
	go one(a, b)
	one(b, a)
	both.Wait()
	a.Close()
	b.Close()
}
