package main

import (
	"bufio"
	"bytes"
	"compress/flate"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha1"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	_ "embed"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"math/big"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"fridolin-os/pc"
)

// The page with the PCs' screens. It answers only to whoever came with a link from
// "pc open": the key in there works once, for ten minutes, and leaves a cookie. Without
// more it is there for this computer only; "pc open --network" shows it to the network
// too, encrypted.

//go:embed pcpage.html
var pcPageText []byte

const (
	pcsNetPort  = 17780
	pcsKeyLasts = 10 * time.Minute
	pcsStays    = 30 * 24 * time.Hour
)

type pcPage struct {
	k    *pcs
	over bool // the computer is being switched off

	mu    sync.Mutex
	keys  map[string]time.Time
	known map[string]time.Time // sessions, by their sums
	wide  net.Listener
}

func newPage(k *pcs) *pcPage {
	x := &pcPage{k: k, keys: map[string]time.Time{}, known: map[string]time.Time{}}
	b, _ := os.ReadFile(x.file("sessions"))
	json.Unmarshal(b, &x.known)
	return x
}
func (x *pcPage) file(name string) string { return filepath.Join(x.k.folder, name) }
func (x *pcPage) server() *http.Server {
	return &http.Server{Handler: http.HandlerFunc(x.answer), ReadHeaderTimeout: 20 * time.Second, IdleTimeout: 5 * time.Minute, MaxHeaderBytes: 32 << 10}
}
func (x *pcPage) serve() {
	if _, err := os.Stat(x.file("open")); err == nil {
		if err := x.widen(); err != nil {
			note("the page for the network: %v", err)
		}
	}
	for {
		l, err := net.Listen("tcp", "127.0.0.1:"+strconv.Itoa(pcsPort))
		if err == nil {
			err = x.server().Serve(l)
		}
		note("the page: %v", err)
		time.Sleep(5 * time.Second)
	}
}

// awaited: it is open to the network, somebody is let in, or has a link.
func (x *pcPage) awaited() bool {
	x.mu.Lock()
	defer x.mu.Unlock()
	for _, t := range x.keys {
		if time.Since(t) < pcsKeyLasts {
			return true
		}
	}
	for _, t := range x.known {
		if time.Since(t) < pcsStays {
			return true
		}
	}
	return x.wide != nil
}

// widen shows it to the network.
func (x *pcPage) widen() error {
	x.mu.Lock()
	defer x.mu.Unlock()
	if x.wide != nil {
		return nil
	}
	c, err := x.certificate()
	if err != nil {
		return err
	}
	l, err := tls.Listen("tcp", ":"+strconv.Itoa(pcsNetPort), &tls.Config{Certificates: []tls.Certificate{c}, MinVersion: tls.VersionTLS12, NextProtos: []string{"http/1.1"}})
	if err != nil {
		return err
	}
	x.wide = l
	go x.server().Serve(l)
	return nil
}
func (x *pcPage) certificate() (tls.Certificate, error) {
	name := x.file("page.pem")
	if c, err := tls.LoadX509KeyPair(name, name); err == nil {
		if y, err := x509.ParseCertificate(c.Certificate[0]); err == nil && time.Until(y.NotAfter) > 30*24*time.Hour {
			return c, nil
		}
	}
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return tls.Certificate{}, err
	}
	n, _ := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 100))
	host, _ := os.Hostname()
	t := &x509.Certificate{SerialNumber: n, Subject: pkix.Name{CommonName: "fridolin-os"}, DNSNames: []string{host}, NotBefore: time.Now().Add(-24 * time.Hour), NotAfter: time.Now().Add(800 * 24 * time.Hour),
		KeyUsage: x509.KeyUsageDigitalSignature, ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth}}
	der, err := x509.CreateCertificate(rand.Reader, t, t, &key.PublicKey, key)
	if err != nil {
		return tls.Certificate{}, err
	}
	raw, err := x509.MarshalECPrivateKey(key)
	if err != nil {
		return tls.Certificate{}, err
	}
	b := append(pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: raw}), pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})...)
	if err := os.WriteFile(name, b, 0o600); err != nil {
		return tls.Certificate{}, err
	}
	return tls.X509KeyPair(b, b)
}

// open makes a link.
func (x *pcPage) open(network, closed bool) ([]byte, error) {
	if closed {
		os.Remove(x.file("open"))
		x.mu.Lock()
		if x.wide != nil {
			x.wide.Close()
		}
		x.wide = nil
		x.known = map[string]time.Time{}
		os.Remove(x.file("sessions"))
		x.mu.Unlock()
		return []byte("the page is there for this computer only; all who were in are out\n"), nil
	}
	if network {
		if err := x.widen(); err != nil {
			return nil, err
		}
		os.WriteFile(x.file("open"), nil, 0o600)
	}
	key := pcSecret()
	x.mu.Lock()
	for k, t := range x.keys {
		if time.Since(t) > pcsKeyLasts {
			delete(x.keys, k)
		}
	}
	x.keys[key] = time.Now()
	wide := x.wide != nil
	x.mu.Unlock()
	var b bytes.Buffer
	b.WriteString("http://127.0.0.1:" + strconv.Itoa(pcsPort) + "/login?key=" + key + "\n")
	if wide {
		l, _ := net.InterfaceAddrs()
		for _, a := range l {
			if n, ok := a.(*net.IPNet); ok && n.IP.To4() != nil && !n.IP.IsLoopback() {
				b.WriteString("https://" + net.JoinHostPort(n.IP.String(), strconv.Itoa(pcsNetPort)) + "/login?key=" + key + "\n")
			}
		}
		c, err := x.certificate()
		if err == nil {
			s := sha256.Sum256(c.Certificate[0])
			b.WriteString("The browser will say that it does not know this computer. Its certificate is SHA-256 " + hex.EncodeToString(s[:]) + "\n")
		}
	}
	b.WriteString("The link works once, within ten minutes.\n")
	return b.Bytes(), nil
}
func pcSecret() string {
	b := make([]byte, 24)
	rand.Read(b)
	return base64.RawURLEncoding.EncodeToString(b)
}
func pcSum(s string) string {
	h := sha256.Sum256([]byte(s))
	return hex.EncodeToString(h[:])
}

func (x *pcPage) allowed(q *http.Request) bool {
	// Not a cookie: a browser sends those to every port of this computer, and at another
	// one may sit a program of the PC itself ("--publish"). The page keeps it and shows it.
	key, ok := strings.CutPrefix(q.Header.Get("Authorization"), "Bearer ")
	if !ok {
		if key, ok = strings.CutPrefix(q.Header.Get("Sec-WebSocket-Protocol"), "pc, "); !ok {
			return false
		}
	}
	x.mu.Lock()
	defer x.mu.Unlock()
	t, ok := x.known[pcSum(key)]
	return ok && time.Since(t) < pcsStays
}
func (x *pcPage) login(w http.ResponseWriter, q *http.Request) {
	key := q.URL.Query().Get("key")
	x.mu.Lock()
	defer x.mu.Unlock()
	t, ok := x.keys[key]
	delete(x.keys, key)
	if !ok || time.Since(t) > pcsKeyLasts {
		http.Error(w, "This link has been used, or is too old. A new one: pc open", http.StatusForbidden)
		return
	}
	s := pcSecret()
	for k, t := range x.known {
		if time.Since(t) > pcsStays {
			delete(x.known, k)
		}
	}
	x.known[pcSum(s)] = time.Now()
	b, _ := json.Marshal(x.known)
	os.WriteFile(x.file("sessions"), b, 0o600)
	w.Header().Set("Content-Type", "text/html")
	fmt.Fprintf(w, "<script>localStorage.setItem('pc', '%s'); location.replace('/')</script>", s)
}

func (x *pcPage) answer(w http.ResponseWriter, q *http.Request) {
	h := w.Header()
	h.Set("Content-Security-Policy", "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
	h.Set("X-Content-Type-Options", "nosniff")
	h.Set("Referrer-Policy", "no-referrer")
	h.Set("Cache-Control", "no-store")
	if q.URL.Path == "/login" {
		x.login(w, q)
		return
	}
	if q.Method == "GET" && (q.URL.Path == "/" || strings.HasPrefix(q.URL.Path, "/pc/")) { // it holds no secret
		h.Set("Content-Type", "text/html; charset=utf-8")
		w.Write(pcPageText)
		return
	}
	if !x.allowed(q) {
		http.Error(w, "To get in, ask this computer for a link: pc open", http.StatusForbidden)
		return
	}
	// Only our own page may ask for something.
	if o := q.Header.Get("Origin"); o != "" {
		if u, err := url.Parse(o); err != nil || u.Host != q.Host {
			http.Error(w, "from another page", http.StatusForbidden)
			return
		}
	} else if q.Method != "GET" {
		http.Error(w, "from no page", http.StatusForbidden)
		return
	}
	bad := func(err error) { http.Error(w, err.Error(), http.StatusBadRequest) }
	switch p := q.URL.Path; {
	case q.Method == "GET" && strings.HasPrefix(p, "/screen/"):
		x.screen(w, q, p[len("/screen/"):])
	case q.Method == "GET" && p == "/list":
		b, err := x.k.table(true)
		l, err2 := x.k.files()
		if err := errors.Join(err, err2); err != nil {
			bad(err)
			return
		}
		h.Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(map[string]any{"pcs": json.RawMessage(b), "files": l, "room": x.k.room()})
	case q.Method == "POST" && p == "/do":
		var args []string
		if json.NewDecoder(io.LimitReader(q.Body, 1<<20)).Decode(&args) != nil || len(args) == 0 || !slices.Contains([]string{"new", "set", "start", "stop", "rm", "drop", "get"}, args[0]) {
			bad(errors.New("what?"))
			return
		}
		out, err := x.k.do(args, nil, func(string) {})
		if err != nil {
			bad(err)
			return
		}
		w.Write(out)
	case q.Method == "PUT" && strings.HasPrefix(p, "/files/"):
		if err := x.k.get("-", []string{p[len("/files/"):]}, q.Body, func(string) {}); err != nil {
			bad(err)
		}
	default:
		http.NotFound(w, q)
	}
}

// screen joins a browser with the keeper of a PC. The keeper is not trusted: its
// pictures are passed on as they are, and the page looks at each number.
func (x *pcPage) screen(w http.ResponseWriter, q *http.Request, name string) {
	x.k.mu.Lock()
	p := x.k.all[name]
	x.k.mu.Unlock()
	if p == nil {
		http.NotFound(w, q)
		return
	}
	r, err := p.now()
	if err != nil {
		http.Error(w, err.Error(), http.StatusConflict)
		return
	}
	c, err := openSocket(w, q)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	defer c.Close()
	s, err := r.ask(pcWish{Do: "screen"})
	if err != nil {
		return
	}
	defer s.Close()
	go func() {
		defer s.Close()
		for {
			b, err := c.next()
			if err != nil || putMessage(s, b) != nil {
				return
			}
		}
	}()
	for {
		b, err := getMessage(s, longestMessage)
		if err != nil || c.put(2, b) != nil {
			return
		}
	}
}

// unpack reads a picture as watch has made it.
func unpack(b []byte) (w, h int, tiles []pc.Tile, err error) {
	if len(b) < 6 {
		return 0, 0, nil, io.ErrUnexpectedEOF
	}
	two := func(b []byte) int { return int(binary.LittleEndian.Uint16(b)) }
	w, h = two(b), two(b[2:])
	r := flate.NewReader(bytes.NewReader(b[6:]))
	if w*h > 4096*4096 {
		return 0, 0, nil, errors.New("a screen that is too large")
	}
	left := w * h // no place comes twice
	for range two(b[4:]) {
		var g [6]byte
		if _, err := io.ReadFull(r, g[:]); err != nil {
			return 0, 0, nil, err
		}
		t := pc.Tile{X: two(g[:]), Y: two(g[2:]), W: int(g[4]), H: int(g[5])}
		if left -= t.W * t.H; left < 0 || t.X+t.W > w || t.Y+t.H > h {
			return 0, 0, nil, errors.New("a piece that is outside of its screen")
		}
		t.RGB = make([]byte, 3*t.W*t.H)
		if _, err := io.ReadFull(r, t.RGB); err != nil {
			return 0, 0, nil, err
		}
		tiles = append(tiles, t)
	}
	return w, h, tiles, nil
}

// ---- WebSocket (RFC 6455), as far as our own page uses it ----

type webSocket struct {
	net.Conn
	r  *bufio.Reader
	mu sync.Mutex
}

func openSocket(w http.ResponseWriter, q *http.Request) (*webSocket, error) {
	key := q.Header.Get("Sec-WebSocket-Key")
	if !strings.EqualFold(q.Header.Get("Upgrade"), "websocket") || key == "" || q.Header.Get("Origin") == "" {
		return nil, errors.New("this is for a page")
	}
	j, ok := w.(http.Hijacker)
	if !ok {
		return nil, errors.New("not here")
	}
	c, rw, err := j.Hijack()
	if err != nil {
		return nil, err
	}
	c.SetDeadline(time.Time{})
	s := sha1.Sum([]byte(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"))
	_, err = c.Write([]byte("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Protocol: pc\r\nSec-WebSocket-Accept: " + base64.StdEncoding.EncodeToString(s[:]) + "\r\n\r\n"))
	return &webSocket{Conn: c, r: rw.Reader}, err
}
func (s *webSocket) put(kind byte, b []byte) error {
	h := []byte{0x80 | kind, 0}
	switch {
	case len(b) < 126:
		h[1] = byte(len(b))
	case len(b) < 1<<16:
		h[1] = 126
		h = binary.BigEndian.AppendUint16(h, uint16(len(b)))
	default:
		h[1] = 127
		h = binary.BigEndian.AppendUint64(h, uint64(len(b)))
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.SetWriteDeadline(time.Now().Add(time.Minute))
	_, err := (&net.Buffers{h, b}).WriteTo(s.Conn)
	return err
}

// next is the next message: short ones, each in one piece.
func (s *webSocket) next() ([]byte, error) {
	for {
		var h [6]byte
		if _, err := io.ReadFull(s.r, h[:]); err != nil {
			return nil, err
		}
		n := int(h[1] & 0x7f)
		if h[0]&0x80 == 0 || h[1]&0x80 == 0 || n > 125 {
			return nil, errors.New("not what our page says")
		}
		b := make([]byte, n)
		if _, err := io.ReadFull(s.r, b); err != nil {
			return nil, err
		}
		for i := range b {
			b[i] ^= h[2+i%4]
		}
		switch h[0] & 15 {
		case 2:
			return b, nil
		case 9:
			s.put(10, b)
		case 10:
		default:
			return nil, io.EOF
		}
	}
}
