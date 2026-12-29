package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"math"
	"math/big"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"os/exec"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// A bucket has no network. What its programs want from there they ask of a
// proxy, as in many companies, and this is it. It runs outside, one for each
// bucket, and makes the connection itself if a rule of the bucket allows the
// name and the port.
//
// Where a login belongs to a host, the bucket holds only a stand-in for it. For
// those hosts, and no others, the proxy opens the encryption, puts the real one
// into the request, and encrypts anew. It can do that because the bucket trusts
// its certificate, which it made up when the bucket was switched on.

const (
	longestHead = 64 << 10 // of a request, all its lines
	mostLines   = 1 << 8   // of them, but for what comes with the last ones
	headWithin  = time.Minute
	headPart    = 1 << 9 // is read at once
)

type proxy struct {
	name string
	ca   *x509.Certificate
	key  *ecdsa.PrivateKey
	out  *http.Transport

	mu      sync.Mutex
	rules   []rule
	secrets []*known
	leafs   map[string]*tls.Certificate
	open    map[*link]bool
	refused map[string]bool // told about
}

// link is a connection that a rule allowed.
type link struct {
	host string
	port int
	end  func()
}

// known is a login, with the command that prints it.
type known struct {
	secret
	mu    sync.Mutex
	value string
	at    time.Time // when the command was asked for it
}

func newProxy(p bucketPlan) (*proxy, error) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return nil, err
	}
	t := &x509.Certificate{
		SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: "this bucket"},
		NotBefore: time.Now().Add(-48 * time.Hour), NotAfter: time.Now().AddDate(10, 0, 0),
		KeyUsage: x509.KeyUsageCertSign, BasicConstraintsValid: true, IsCA: true, MaxPathLenZero: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, t, t, key.Public(), key)
	if err != nil {
		return nil, err
	}
	ca, err := x509.ParseCertificate(der)
	if err != nil {
		return nil, err
	}
	x := &proxy{name: p.Name, ca: ca, key: key, leafs: map[string]*tls.Certificate{}, open: map[*link]bool{}, refused: map[string]bool{}}
	x.out = &http.Transport{
		DialContext: func(ctx context.Context, _, addr string) (net.Conn, error) {
			host, port, err := hostPort(addr, 0)
			if err != nil {
				return nil, err
			}
			// Asked once more, in case somebody spells a name in a way that the
			// library understands differently.
			x.mu.Lock()
			ok := x.allowed(host, port)
			x.mu.Unlock()
			if !ok {
				return nil, errors.New(no(host, port))
			}
			return x.dial(ctx, host, port)
		},
		TLSNextProto:        map[string]func(string, *tls.Conn) http.RoundTripper{}, // HTTP/1.1 only
		TLSHandshakeTimeout: 20 * time.Second,
		DisableCompression:  true,
		IdleConnTimeout:     30 * time.Second,
		MaxIdleConns:        32,
	}
	x.follow(p)
	return x, nil
}

func (x *proxy) certificate() string {
	return string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: x.ca.Raw}))
}

// follow takes over new rules and secrets. Connections that are no longer
// allowed end.
func (x *proxy) follow(p bucketPlan) {
	x.mu.Lock()
	x.rules = p.Rules
	had := x.secrets
	x.secrets = nil
	for _, s := range p.Secrets {
		k := &known{secret: s}
		for _, o := range had {
			if o.Placeholder == s.Placeholder && o.Command == s.Command {
				o.Hosts = s.Hosts
				k = o
			}
		}
		x.secrets = append(x.secrets, k)
	}
	var end []func()
	for l := range x.open {
		if !x.allowed(l.host, l.port) {
			end = append(end, l.end)
		}
	}
	x.mu.Unlock()
	for _, f := range end {
		go f() // it says so to the bucket, which may be deaf
	}
	x.out.CloseIdleConnections()
}

// ---- who may be reached ----

// goodRule brings "name", "name:port" or "*.name:port" into one form.
func goodRule(s string) (string, error) {
	host, port, err := hostPort(strings.TrimSpace(s), 443)
	if err != nil {
		return "", err
	}
	name := strings.TrimPrefix(strings.TrimLeft(host, "*"), ".")
	if name == "" && host != "**" || strings.ContainsAny(name, "* /@") {
		return "", fmt.Errorf("%q is no name of a machine", s)
	}
	return net.JoinHostPort(host, strconv.Itoa(port)), nil
}

var oneName = regexp.MustCompile(`^[a-z0-9_*.:-]+$`)

func hostPort(s string, usual int) (string, int, error) {
	host, p := s, ""
	if h, q, err := net.SplitHostPort(s); err == nil {
		host, p = h, q
	} else if usual == 0 {
		return "", 0, err
	}
	port := usual
	if p != "" {
		n, err := strconv.Atoi(p)
		if err != nil || n < 1 || n > 65535 {
			return "", 0, fmt.Errorf("%q has no port", s)
		}
		port = n
	}
	if strings.HasPrefix(host, "[") && strings.HasSuffix(host, "]") {
		host = host[1 : len(host)-1]
	}
	host = strings.TrimSuffix(strings.ToLower(host), ".")
	// One name has one spelling, also for whoever reads it after us.
	if !oneName.MatchString(host) || strings.Contains(host, "..") || strings.HasPrefix(host, ".") || strings.HasSuffix(host, ".") || len(host) > 253 {
		return "", 0, fmt.Errorf("%q has no name", s)
	}
	if host == theHost {
		host = "localhost"
	}
	return host, port, nil
}

// covers: does a pattern mean this name? *.a.b is one level, **.a.b any.
func covers(pattern, host string) bool {
	tail, many := strings.CutPrefix(pattern, "**")
	if !many {
		var one bool
		if tail, one = strings.CutPrefix(pattern, "*"); !one {
			return pattern == host
		}
	}
	if tail == "" {
		return host != "localhost"
	}
	head, ok := strings.CutSuffix(host, tail)
	return ok && head != "" && (many || !strings.Contains(head, "."))
}

// allowed: with x.mu held.
func (x *proxy) allowed(host string, port int) bool {
	for _, r := range x.rules {
		if h, p, err := net.SplitHostPort(r.Host); err == nil && p == strconv.Itoa(port) && covers(h, host) {
			return true
		}
	}
	return false
}

// named: does a rule name it exactly, not only with a star?
func (x *proxy) named(host string, port int) bool {
	x.mu.Lock()
	defer x.mu.Unlock()
	return slices.ContainsFunc(x.rules, func(r rule) bool { return r.Host == net.JoinHostPort(host, strconv.Itoa(port)) })
}

// may asks for a connection. The link is to be given back with drop.
func (x *proxy) may(host string, port int, end func()) *link {
	x.mu.Lock()
	defer x.mu.Unlock()
	if !x.allowed(host, port) {
		if what := net.JoinHostPort(host, strconv.Itoa(port)); !x.refused[what] && len(x.refused) < 1000 {
			x.refused[what] = true
			note("%s may not reach %q", x.name, what)
		}
		return nil
	}
	l := &link{host, port, end}
	x.open[l] = true
	return l
}
func (x *proxy) drop(l *link) {
	x.mu.Lock()
	delete(x.open, l)
	x.mu.Unlock()
}

// dial connects to a machine by its name. A name can point anywhere, also at
// this computer, which a bucket reaches only where a rule says "localhost", and at
// the local network, which it reaches only where a rule has the whole name.
func (x *proxy) dial(ctx context.Context, host string, port int) (net.Conn, error) {
	d := net.Dialer{Timeout: 15 * time.Second}
	p := strconv.Itoa(port)
	if host == "localhost" {
		return d.DialContext(ctx, "tcp", net.JoinHostPort("127.0.0.1", p))
	}
	short, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	l, err := net.DefaultResolver.LookupNetIP(short, "ip", host)
	if err != nil {
		return nil, err
	}
	near := x.named(host, port)
	err = fmt.Errorf("%s is nowhere", host)
	for _, a := range l {
		if thisComputer(a.Unmap()) {
			err = fmt.Errorf("%s is this computer", host)
			continue
		}
		if !near && localNetwork(a.Unmap()) {
			err = fmt.Errorf("%s is in the local network, for which a rule has to have the whole name", host)
			continue
		}
		var c net.Conn
		if c, err = d.DialContext(ctx, "tcp", net.JoinHostPort(a.Unmap().String(), p)); err == nil {
			return c, nil
		}
	}
	return nil, err
}

var sharedNet = netip.MustParsePrefix("100.64.0.0/10") // Tailscale's, too

func localNetwork(a netip.Addr) bool { return a.IsPrivate() || sharedNet.Contains(a) }
func thisComputer(a netip.Addr) bool {
	if a.IsLoopback() || a.IsUnspecified() || a.IsLinkLocalUnicast() || a.IsMulticast() || a.IsInterfaceLocalMulticast() {
		return true
	}
	l, err := net.InterfaceAddrs()
	if err != nil {
		return true
	}
	for _, i := range l {
		if n, ok := i.(*net.IPNet); ok {
			if b, ok := netip.AddrFromSlice(n.IP); ok && b.Unmap() == a {
				return true
			}
		}
	}
	return false
}

// ---- one connection of a program in the bucket ----

// bounded is a connection whose requests cannot have an endless head.
type bounded struct {
	net.Conn
	left, lines int64
}

func (b *bounded) Read(p []byte) (int, error) {
	if b.left <= 0 || b.lines <= 0 {
		return 0, errors.New("the head of the request is too long")
	}
	n, err := b.Conn.Read(p[:min(int64(len(p)), b.left)])
	b.left -= int64(n)
	if b.lines != math.MaxInt64 {
		b.lines -= int64(bytes.Count(p[:n], []byte("\n")))
	}
	return n, err
}

// client is somebody who sends requests, in the clear or not.
type client struct {
	b   *bounded
	r   *bufio.Reader
	cut func() // ends the connection to the bucket
}

func newClient(c net.Conn, cut func()) *client {
	b := &bounded{Conn: c}
	return &client{b, bufio.NewReaderSize(b, headPart), cut}
}
func (c *client) next() (*http.Request, error) {
	// What comes with the head's last lines may already be data, with lines too.
	c.b.left, c.b.lines = longestHead, mostLines+headPart
	defer func() { c.b.left, c.b.lines = math.MaxInt64, math.MaxInt64 }()
	if _, err := c.r.Peek(1); err != nil { // may take as long as it likes
		return nil, err
	}
	late := time.AfterFunc(headWithin, c.cut)
	defer late.Stop()
	return http.ReadRequest(c.r)
}
func (c *client) say(code int, text string) {
	fmt.Fprintf(c.b, "HTTP/1.1 %d %s\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: %d\r\nConnection: close\r\n\r\n%s\n", code, http.StatusText(code), len(text)+1, text)
}

// Read and CloseWrite make it a connection again, with what was read too early.
type rest struct{ *client }

func (r rest) Read(p []byte) (int, error)         { return r.r.Read(p) }
func (r rest) Write(p []byte) (int, error)        { return r.b.Write(p) }
func (r rest) Close() error                       { return r.b.Close() }
func (r rest) LocalAddr() net.Addr                { return r.b.LocalAddr() }
func (r rest) RemoteAddr() net.Addr               { return r.b.RemoteAddr() }
func (r rest) SetDeadline(t time.Time) error      { return r.b.SetDeadline(t) }
func (r rest) SetReadDeadline(t time.Time) error  { return r.b.SetReadDeadline(t) }
func (r rest) SetWriteDeadline(t time.Time) error { return r.b.SetWriteDeadline(t) }
func (r rest) CloseWrite() error {
	if c, ok := r.b.Conn.(interface{ CloseWrite() error }); ok {
		return c.CloseWrite()
	}
	return r.Close()
}

// watched is one whose first byte somebody still waits for.
type watched struct {
	rest
	looked <-chan struct{}
}

func (w watched) Read(p []byte) (int, error) {
	<-w.looked
	return w.rest.Read(p)
}

func (x *proxy) serve(c net.Conn) {
	defer c.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	if s, ok := c.(*stream); ok {
		s.whenOver(cancel) // nobody waits any more
	}
	in := newClient(c, func() { c.Close() })
	for {
		q, err := in.next()
		if err != nil {
			return
		}
		if q.Method == http.MethodConnect {
			x.tunnel(ctx, in, q)
			return
		}
		host, port, err := hostPort(q.URL.Host, 80)
		if err != nil || q.URL.Scheme != "http" {
			in.say(http.StatusBadRequest, "this is the way out of a bucket: a proxy")
			return
		}
		l := x.may(host, port, func() { c.Close() })
		if l == nil {
			in.say(http.StatusForbidden, no(host, port))
			return
		}
		again := x.pass(ctx, in, q, "http", host, port)
		x.drop(l)
		if !again {
			return
		}
	}
}
func no(host string, port int) string {
	return fmt.Sprintf("this bucket may not reach %s:%d", host, port)
}

func (x *proxy) tunnel(ctx context.Context, in *client, q *http.Request) {
	host, port, err := hostPort(q.Host, 443)
	if err != nil {
		in.say(http.StatusBadRequest, err.Error())
		return
	}
	l := x.may(host, port, func() { in.b.Close() })
	if l == nil {
		in.say(http.StatusForbidden, no(host, port))
		return
	}
	defer x.drop(l)
	const yes = "HTTP/1.1 200 Connection established\r\n\r\n"
	if !x.guarded(host) {
		up, err := x.dial(ctx, host, port)
		if err != nil {
			in.say(http.StatusBadGateway, err.Error())
			return
		}
		io.WriteString(in.b, yes)
		splice(rest{in}, up)
		return
	}
	leaf, err := x.leaf(host)
	if err != nil {
		in.say(http.StatusInternalServerError, err.Error())
		return
	}
	io.WriteString(in.b, yes)
	if port != 443 {
		// It may be something else than HTTPS, where the other side speaks first.
		looked, answer, secret := make(chan struct{}), make(chan bool, 1), false
		go func() {
			b, err := in.r.Peek(1)
			answer <- err == nil && b[0] == 0x16 // as each TLS connection begins
			close(looked)
		}()
		select {
		case secret = <-answer:
		case <-time.After(time.Second):
		}
		if !secret {
			if up, err := x.dial(ctx, host, port); err == nil {
				splice(watched{rest{in}, looked}, up)
			}
			return
		}
	}
	t := tls.Server(rest{in}, &tls.Config{Certificates: []tls.Certificate{*leaf}, NextProtos: []string{"http/1.1"}, MinVersion: tls.VersionTLS12})
	late := time.AfterFunc(30*time.Second, func() { in.b.Close() })
	err = t.Handshake()
	late.Stop()
	if err != nil {
		return
	}
	defer t.Close()
	for inner := newClient(t, in.cut); ; {
		q, err := inner.next()
		if err != nil {
			return
		}
		// The login goes to the host that shows its certificate, whatever the
		// request calls it. Different names are somebody's trick.
		if h, p, err := hostPort(q.Host, 443); err != nil || h != host || p != port {
			inner.say(http.StatusMisdirectedRequest, "this connection is to "+host)
			return
		}
		if !x.pass(ctx, inner, q, "https", host, port) {
			return
		}
	}
}

// seen says whether a body was read to its end.
type seen struct {
	io.ReadCloser
	end atomic.Bool
}

func (s *seen) Read(p []byte) (int, error) {
	n, err := s.ReadCloser.Read(p)
	if err == io.EOF {
		s.end.Store(true)
	}
	return n, err
}

// flushing sends what is there before it waits for more.
type flushing struct {
	io.ReadCloser
	w *bufio.Writer
}

func (f flushing) Read(p []byte) (int, error) {
	if err := f.w.Flush(); err != nil {
		return 0, err
	}
	return f.ReadCloser.Read(p)
}

// pass sends one request on and its answer back. True if another may follow.
func (x *proxy) pass(ctx context.Context, in *client, q *http.Request, scheme, host string, port int) bool {
	at := host
	if scheme == "http" && port != 80 || scheme == "https" && port != 443 {
		at = net.JoinHostPort(host, strconv.Itoa(port))
	} else if strings.Contains(host, ":") {
		at = "[" + host + "]"
	}
	if q.Method == http.MethodTrace {
		in.say(http.StatusMethodNotAllowed, "no TRACE: it would show the login that was filled in")
		return false
	}
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	out := q.Clone(ctx)
	out.RequestURI = ""
	out.URL = &url.URL{Scheme: scheme, Host: at, Path: q.URL.Path, RawPath: q.URL.RawPath, RawQuery: q.URL.RawQuery, ForceQuery: q.URL.ForceQuery}
	out.Header.Del("Proxy-Connection")
	out.Header.Del("Proxy-Authorization")
	// A login never crosses a network in the clear. To this computer it crosses none.
	var filled [][]byte
	if scheme == "https" || host == "localhost" {
		var err error
		if filled, err = x.fill(out.Header, host); err != nil {
			note("%s: a login for %s could not be fetched: %v", x.name, host, err)
			in.say(http.StatusBadGateway, "the login for "+host+" could not be fetched")
			return false
		}
	}
	var body *seen
	if q.ContentLength != 0 && q.Body != nil {
		body = &seen{ReadCloser: q.Body}
		out.Body = body
		if strings.EqualFold(q.Header.Get("Expect"), "100-continue") {
			out.Header.Del("Expect")
			io.WriteString(in.b, "HTTP/1.1 100 Continue\r\n\r\n")
		}
	} else {
		out.Body = nil
	}
	a, err := x.out.RoundTrip(out)
	if err != nil {
		in.say(http.StatusBadGateway, err.Error())
		return false
	}
	defer a.Body.Close()
	if len(filled) > 0 {
		hide(a, filled)
	}
	if a.StatusCode == http.StatusSwitchingProtocols {
		up, ok := a.Body.(io.ReadWriteCloser)
		if !ok {
			return false
		}
		var h bytes.Buffer
		fmt.Fprintf(&h, "HTTP/1.1 %s\r\n", a.Status)
		a.Header.Write(&h)
		h.WriteString("\r\n")
		if _, err := in.b.Write(h.Bytes()); err == nil {
			splice(rest{in}, halfConn{up})
		}
		return false
	}
	again := !q.Close && !a.Close && (a.ContentLength >= 0 || len(a.TransferEncoding) > 0)
	w := bufio.NewWriterSize(in.b, 32<<10)
	a.Body = flushing{a.Body, w}
	// Only its Write: a buffer that reads by itself must not be emptied meanwhile.
	if a.Write(struct{ io.Writer }{w}) != nil || w.Flush() != nil {
		return false
	}
	return again && (body == nil || body.end.Load())
}

// halfConn is what a websocket and its like become.
type halfConn struct{ io.ReadWriteCloser }

func (halfConn) LocalAddr() net.Addr              { return muxAddress{} }
func (halfConn) RemoteAddr() net.Addr             { return muxAddress{} }
func (halfConn) SetDeadline(time.Time) error      { return nil }
func (halfConn) SetReadDeadline(time.Time) error  { return nil }
func (halfConn) SetWriteDeadline(time.Time) error { return nil }

// ---- logins ----

func (x *proxy) forHost(host string) (l []*known) {
	x.mu.Lock()
	defer x.mu.Unlock()
	for _, k := range x.secrets {
		for _, h := range k.Hosts {
			if covers(h, host) {
				l = append(l, k)
				break
			}
		}
	}
	return l
}
func (x *proxy) guarded(host string) bool { return len(x.forHost(host)) > 0 }

// carriesLogin: is this a header for logins? Others a host may quote in its answer,
// say in "unknown value x", and so tell the bucket what it is not to know.
func carriesLogin(name string) bool {
	name = strings.ToLower(name)
	if name == "idempotency-key" || strings.HasPrefix(name, "sec-") || strings.HasPrefix(name, "access-control-") {
		return false
	}
	return slices.ContainsFunc([]string{"auth", "token", "key", "secret", "password", "cookie"}, func(s string) bool { return strings.Contains(name, s) })
}

// fill puts the real logins of a host in place of their stand-ins, and says what
// it put in.
func (x *proxy) fill(h http.Header, host string) (filled [][]byte, err error) {
	for _, k := range x.forHost(host) {
		for name, l := range h {
			if !carriesLogin(name) {
				continue
			}
			for i, v := range l {
				if strings.Contains(v, k.Placeholder) {
					real, err := k.get()
					if err != nil {
						return nil, err
					}
					l[i] = strings.ReplaceAll(v, k.Placeholder, real)
					filled = append(filled, []byte(real))
				}
				if name != "Authorization" {
					continue
				}
				// Name and password travel as one word in another spelling.
				kind, word, _ := strings.Cut(v, " ")
				b, err := base64.StdEncoding.DecodeString(strings.TrimSpace(word))
				if !strings.EqualFold(kind, "basic") || err != nil || !bytes.Contains(b, []byte(k.Placeholder)) {
					continue
				}
				real, err := k.get()
				if err != nil {
					return nil, err
				}
				word = base64.StdEncoding.EncodeToString(bytes.ReplaceAll(b, []byte(k.Placeholder), []byte(real)))
				l[i] = kind + " " + word
				filled = append(filled, []byte(real), []byte(word))
			}
		}
	}
	if filled != nil {
		h.Set("Accept-Encoding", "identity") // so that hide can read the answer
	}
	return filled, nil
}

// hide makes stars of a login that a host sends back. The second line only: a host
// could spell it in another way. The first is carriesLogin.
func hide(a *http.Response, logins [][]byte) {
	for _, l := range a.Header {
		for i := range l {
			for _, s := range logins {
				l[i] = strings.ReplaceAll(l[i], string(s), strings.Repeat("*", len(s)))
			}
		}
	}
	if a.StatusCode != http.StatusSwitchingProtocols {
		a.Body = &hiding{ReadCloser: a.Body, logins: logins}
	}
}

type hiding struct {
	io.ReadCloser
	logins [][]byte
	had    []byte
	ready  int // so much of it can go
	err    error
}

func (h *hiding) Read(p []byte) (int, error) {
	for h.ready == 0 && h.err == nil {
		b := make([]byte, 32<<10)
		n, err := h.ReadCloser.Read(b)
		h.had, h.err = append(h.had, b[:n]...), err
		h.ready = len(h.had)
		for _, s := range h.logins {
			for from := 0; ; {
				i := bytes.Index(h.had[from:], s)
				if i < 0 {
					break
				}
				from += i + len(s)
				copy(h.had[from-len(s):from], bytes.Repeat([]byte("*"), len(s)))
			}
			// Its beginning may be the end of what is there: that waits for more.
			for n := min(len(s)-1, len(h.had)); n > 0 && h.err == nil; n-- {
				if bytes.HasSuffix(h.had, s[:n]) {
					h.ready = min(h.ready, len(h.had)-n)
					break
				}
			}
		}
	}
	if h.ready == 0 {
		return 0, h.err
	}
	n := copy(p, h.had[:h.ready])
	h.had, h.ready = h.had[n:], h.ready-n
	return n, nil
}

// get asks the command. It is asked again and again, so a login that was renewed
// or taken away counts at once; only who waited while it was asked shares an answer.
func (k *known) get() (string, error) {
	came := time.Now()
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.value != "" && k.at.After(came) {
		return k.value, nil
	}
	k.value, k.at = "", time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	c := exec.CommandContext(ctx, "/bin/sh", "-c", k.Command)
	c.WaitDelay = time.Second
	b, err := c.Output()
	if err != nil {
		return "", err // says how it ended, not what it printed
	}
	v := strings.TrimSpace(string(b))
	if v == "" || strings.ContainsAny(v, "\r\n") {
		return "", errors.New("the command printed no login")
	}
	k.value = v
	return v, nil
}

func (x *proxy) leaf(host string) (*tls.Certificate, error) {
	x.mu.Lock()
	defer x.mu.Unlock()
	if c := x.leafs[host]; c != nil {
		return c, nil
	}
	n, err := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 120))
	if err != nil {
		return nil, err
	}
	t := &x509.Certificate{
		SerialNumber: n, Subject: pkix.Name{CommonName: host}, NotBefore: x.ca.NotBefore, NotAfter: x.ca.NotAfter,
		KeyUsage: x509.KeyUsageDigitalSignature, ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	if a := net.ParseIP(host); a != nil {
		t.IPAddresses = []net.IP{a}
	} else {
		t.DNSNames = []string{host}
	}
	der, err := x509.CreateCertificate(rand.Reader, t, x.ca, x.key.Public(), x.key)
	if err != nil {
		return nil, err
	}
	c := &tls.Certificate{Certificate: [][]byte{der}, PrivateKey: x.key}
	if len(x.leafs) > 1000 {
		clear(x.leafs)
	}
	x.leafs[host] = c
	return c, nil
}
