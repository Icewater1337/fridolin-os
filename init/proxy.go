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
	longestHead = 1 << 20 // of a request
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
		DialContext: func(_ context.Context, _, addr string) (net.Conn, error) {
			host, port, err := hostPort(addr, 0)
			if err != nil {
				return nil, err
			}
			return dial(host, port)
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
		f()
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
	host = strings.TrimSuffix(strings.ToLower(strings.Trim(host, "[]")), ".")
	if host == "" || len(host) > 253 {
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
// this computer, which a bucket reaches only where a rule says "localhost".
func dial(host string, port int) (net.Conn, error) {
	d := net.Dialer{Timeout: 15 * time.Second}
	p := strconv.Itoa(port)
	if host == "localhost" {
		return d.Dial("tcp", net.JoinHostPort("127.0.0.1", p))
	}
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	l, err := net.DefaultResolver.LookupNetIP(ctx, "ip", host)
	if err != nil {
		return nil, err
	}
	err = fmt.Errorf("%s is this computer", host)
	for _, a := range l {
		if thisComputer(a.Unmap()) {
			continue
		}
		var c net.Conn
		if c, err = d.Dial("tcp", net.JoinHostPort(a.Unmap().String(), p)); err == nil {
			return c, nil
		}
	}
	return nil, err
}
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
	left int64
}

func (b *bounded) Read(p []byte) (int, error) {
	if b.left <= 0 {
		return 0, errors.New("the head of the request is too long")
	}
	n, err := b.Conn.Read(p[:min(int64(len(p)), b.left)])
	b.left -= int64(n)
	return n, err
}

// client is somebody who sends requests, in the clear or not.
type client struct {
	b *bounded
	r *bufio.Reader
}

func newClient(c net.Conn) *client {
	b := &bounded{Conn: c}
	return &client{b, bufio.NewReader(b)}
}
func (c *client) next() (*http.Request, error) {
	c.b.left = longestHead
	q, err := http.ReadRequest(c.r)
	c.b.left = math.MaxInt64
	return q, err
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
	in := newClient(c)
	for {
		q, err := in.next()
		if err != nil {
			return
		}
		if q.Method == http.MethodConnect {
			x.tunnel(in, q)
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
		again := x.pass(in, q, "http", host, port)
		x.drop(l)
		if !again {
			return
		}
	}
}
func no(host string, port int) string {
	return fmt.Sprintf("this bucket may not reach %s:%d", host, port)
}

func (x *proxy) tunnel(in *client, q *http.Request) {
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
		up, err := dial(host, port)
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
			if up, err := dial(host, port); err == nil {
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
	for inner := newClient(t); ; {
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
		if !x.pass(inner, q, "https", host, port) {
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
func (x *proxy) pass(in *client, q *http.Request, scheme, host string, port int) bool {
	at := host
	if scheme == "http" && port != 80 || scheme == "https" && port != 443 {
		at = net.JoinHostPort(host, strconv.Itoa(port))
	} else if strings.Contains(host, ":") {
		at = "[" + host + "]"
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	out := q.Clone(ctx)
	out.RequestURI = ""
	out.URL = &url.URL{Scheme: scheme, Host: at, Path: q.URL.Path, RawPath: q.URL.RawPath, RawQuery: q.URL.RawQuery, ForceQuery: q.URL.ForceQuery}
	out.Header.Del("Proxy-Connection")
	out.Header.Del("Proxy-Authorization")
	// A login never crosses a network in the clear. To this computer it crosses none.
	if scheme == "https" || host == "localhost" {
		if err := x.fill(out.Header, host); err != nil {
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

// fill puts the real logins of a host in place of their stand-ins.
func (x *proxy) fill(h http.Header, host string) error {
	for _, k := range x.forHost(host) {
		for name, l := range h {
			for i, v := range l {
				if strings.Contains(v, k.Placeholder) {
					real, err := k.get()
					if err != nil {
						return err
					}
					l[i] = strings.ReplaceAll(v, k.Placeholder, real)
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
					return err
				}
				l[i] = kind + " " + base64.StdEncoding.EncodeToString(bytes.ReplaceAll(b, []byte(k.Placeholder), []byte(real)))
			}
		}
	}
	return nil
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
