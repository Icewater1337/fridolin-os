package main

// A disk whose power can be cut. The virtual machine sees two disks: the first
// is that disk, writing to the second gives it orders:
//
//	cut N SEED   cut the power at the Nth request from now
//	on           switch it on again
//	flip N SEED  change N single bits somewhere in what was written so far
//	half 0 SEED  damage one of the two of each block of the trees
//	keep         remember what is on the disk
//	back         and put that back
//
// When the power goes, all that a finished flush covered is kept. Of each later
// write everything, nothing, or some sectors of 512 bytes may be there. From
// then on every request fails until the power is back.
//
// QEMU talks to it over a Unix socket with the NBD protocol (its description is
// in the NBD project, doc/proto.md).

import (
	"bufio"
	"encoding/binary"
	"fmt"
	"io"
	"math/rand"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"
)

const sector = 512

type write struct {
	off      uint64
	data     []byte
	answered bool
}
type cutDisk struct {
	mu      sync.Mutex
	now     []byte   // what reads see
	safe    []byte   // what a finished flush covered
	pending []*write // everything since
	top     uint64   // end of what was ever written
	off     bool
	kept    []byte
	left    int // requests until the cut, 0 for none
	seed    int64
	lies    int // every how manieth flush does nothing: a test must notice
	flushes int
	cuts    int
	delay   time.Duration // each request takes up to this long
	status  string
}

// cut decides what survives. The lock is held.
func (d *cutDisk) cut() {
	r := rand.New(rand.NewSource(d.seed))
	keep := []float64{0, 1, 0.5, 0.1, 0.9}[r.Intn(5)]
	torn := r.Intn(2) == 0
	first := 0
	if r.Intn(4) == 0 && len(d.pending) > 0 {
		first = r.Intn(len(d.pending)) // the early ones got lost, the late ones not
	}
	kept := 0
	for i, w := range d.pending {
		if torn {
			for o := 0; o < len(w.data); o += sector {
				if i >= first && r.Float64() < keep {
					copy(d.safe[w.off+uint64(o):], w.data[o:min(o+sector, len(w.data))])
					kept++
				}
			}
		} else if i >= first && r.Float64() < keep {
			copy(d.safe[w.off:], w.data)
			kept++
		}
	}
	d.status = fmt.Sprintf("off, %d writes were not safe, kept %d parts", len(d.pending), kept)
	d.pending = nil
	copy(d.now[:d.top], d.safe[:d.top])
	d.off, d.left = true, 0
	d.cuts++
}

// request does what one request for the disk itself wants: false is an I/O
// error. `known` are the writes a flush has to make safe: those that were
// answered before it came.
func (d *cutDisk) request(kind uint16, off uint64, data []byte, known []*write) (*write, bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.off || off+uint64(len(data)) > uint64(len(d.now)) {
		return nil, false
	}
	w := &write{off: off, data: data}
	if kind != 0 && d.left > 0 {
		if d.left--; d.left == 0 {
			if kind == 1 {
				d.pending = append(d.pending, w)
				d.top = max(d.top, off+uint64(len(data)))
			}
			d.cut()
			return nil, false
		}
	}
	switch kind {
	case 0:
		copy(data, d.now[off:])
	case 1:
		copy(d.now[off:], data)
		d.pending = append(d.pending, w)
		d.top = max(d.top, off+uint64(len(data)))
	case 3:
		if d.flushes++; d.lies > 0 && d.flushes%d.lies == 0 {
			break
		}
		for _, w := range known {
			copy(d.safe[w.off:], w.data)
		}
		d.pending = slices.DeleteFunc(d.pending, func(w *write) bool { return slices.Contains(known, w) })
	}
	return w, true
}

// answered lists the writes a flush that comes now has to cover.
func (d *cutDisk) answered() (l []*write) {
	d.mu.Lock()
	defer d.mu.Unlock()
	for _, w := range d.pending {
		if w.answered {
			l = append(l, w)
		}
	}
	return l
}
func (d *cutDisk) order(s string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	var n int
	var seed int64
	switch word, rest, _ := strings.Cut(strings.TrimSpace(s), " "); word {
	case "on":
		d.off, d.status = false, "on"
	case "cut":
		fmt.Sscan(rest, &n, &seed)
		d.left, d.seed = n, seed
		if n == 0 {
			d.cut()
		}
	case "keep":
		d.kept = slices.Clone(d.safe[:d.top])
	case "back":
		clear(d.safe[:d.top])
		copy(d.safe, d.kept)
		copy(d.now[:d.top], d.safe[:d.top])
		d.top, d.pending = uint64(len(d.kept)), nil
	case "half":
		fmt.Sscan(rest, &n, &seed)
		for at := uint64(0); at < d.top; at += 4096 {
			b := d.now[at : at+4096]
			if string(b[:4]) != "FNOD" {
				continue
			}
			// Both name the first one's place and when they were made.
			first, made := binary.LittleEndian.Uint64(b[24:]), binary.LittleEndian.Uint64(b[16:])
			r := rand.New(rand.NewSource(seed ^ int64(first*1000003+made)))
			if (r.Intn(2) == 0) == (first*4096 == at) {
				o := at + uint64(r.Intn(4096))
				d.now[o] ^= 1
				d.safe[o] ^= 1
			}
		}
	case "flip":
		fmt.Sscan(rest, &n, &seed)
		r := rand.New(rand.NewSource(seed))
		for range n {
			o := r.Int63n(int64(d.top))
			b := byte(1) << r.Intn(8)
			d.now[o] ^= b
			d.safe[o] ^= b
		}
	}
}

// startCutDisk returns the two disks as QEMU wants them named, and what ends
// them.
func startCutDisk(mb, lies int, delay time.Duration) ([]string, func() error, error) {
	d := &cutDisk{now: make([]byte, mb<<20), safe: make([]byte, mb<<20), lies: lies, delay: delay, status: "on"}
	path := filepath.Join(os.TempDir(), fmt.Sprintf("fridolin-os-%d.sock", os.Getpid()))
	l, err := net.Listen("unix", path)
	if err != nil {
		return nil, nil, err
	}
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			go func() {
				defer c.Close()
				if err := d.serve(c); err != nil && err != io.EOF {
					fmt.Println("cut disk:", err)
				}
			}()
		}
	}()
	return []string{"nbd:unix:" + path + ":exportname=disk", "nbd:unix:" + path + ":exportname=orders"}, l.Close, nil
}

const ordersSize = 1 << 20

func (d *cutDisk) serve(c net.Conn) error {
	r := bufio.NewReaderSize(c, 1<<20)
	be := binary.BigEndian
	var out sync.Mutex
	put := func(v ...any) error {
		var b []byte
		for _, x := range v {
			b, _ = binary.Append(b, be, x)
		}
		out.Lock()
		defer out.Unlock()
		_, err := c.Write(b)
		return err
	}
	const haveOpt = uint64(0x49484156454F5054)
	const flags = uint16(1 | 1<<2 | 1<<5) // has flags, takes flushes and is told what is free
	put(uint64(0x4e42444d41474943), haveOpt, uint16(3))
	var clientFlags uint32
	if err := binary.Read(r, be, &clientFlags); err != nil {
		return err
	}
	orders := false
	size := func(name string) uint64 {
		if orders = name == "orders"; orders {
			return ordersSize
		}
		return uint64(len(d.now))
	}
	for ready := false; !ready; {
		var h struct {
			Magic    uint64
			Opt, Len uint32
		}
		if err := binary.Read(r, be, &h); err != nil {
			return err
		}
		if h.Magic != haveOpt || h.Len > 1<<16 {
			return fmt.Errorf("bad option %x", h)
		}
		data := make([]byte, h.Len)
		if _, err := io.ReadFull(r, data); err != nil {
			return err
		}
		reply := func(kind uint32, v ...any) {
			var b []byte
			for _, x := range v {
				b, _ = binary.Append(b, be, x)
			}
			put(uint64(0x3e889045565a9), h.Opt, kind, uint32(len(b)), b)
		}
		switch h.Opt {
		case 1: // export name: straight to work
			put(size(string(data)), flags)
			if clientFlags&2 == 0 {
				put(make([]byte, 124))
			}
			ready = true
		case 2:
			reply(1)
			return nil
		case 6, 7: // info, go
			if len(data) < 4 || int(be.Uint32(data)) > len(data)-4 {
				return fmt.Errorf("bad request")
			}
			reply(3, uint16(0), size(string(data[4:4+be.Uint32(data)])), flags)
			reply(3, uint16(3), uint32(sector), uint32(4096), uint32(32<<20))
			reply(1)
			ready = h.Opt == 7
		default:
			reply(1<<31 + 1) // not known here
		}
	}
	for {
		var h struct {
			Magic       uint32
			Flags, Kind uint16
			Handle, Off uint64
			Len         uint32
		}
		if err := binary.Read(r, be, &h); err != nil {
			return err
		}
		if h.Magic != 0x25609513 || h.Len > 64<<20 {
			return fmt.Errorf("bad request %x", h)
		}
		data := make([]byte, h.Len)
		if h.Kind == 1 {
			if _, err := io.ReadFull(r, data); err != nil {
				return err
			}
		}
		if h.Kind == 4 {
			// What is free may contain anything afterwards.
			h.Kind = 1
			for i := range data {
				data[i] = 0xdb
			}
		}
		ok := h.Kind == 0 || h.Kind == 1 || h.Kind == 3
		switch {
		case h.Kind == 2:
			return nil
		case ok && orders && h.Kind == 1:
			s, _, _ := strings.Cut(string(data), "\x00")
			d.order(s)
		case ok && orders:
			d.mu.Lock()
			copy(data, fmt.Sprintf("%s, %d cuts\n", d.status, d.cuts))
			d.mu.Unlock()
		case ok:
			// Each takes its own time, and the answers come in any order.
			var known []*write
			if h.Kind == 3 {
				known, h.Off, data = d.answered(), 0, nil
			}
			go func() {
				if d.delay > 0 {
					time.Sleep(time.Duration(rand.Int63n(int64(d.delay))))
				}
				w, ok := d.request(h.Kind, h.Off, data, known)
				d.mu.Lock()
				if ok {
					w.answered = true
				}
				d.mu.Unlock()
				answer(put, h.Handle, h.Kind, ok, data)
			}()
			continue
		}
		if err := answer(put, h.Handle, h.Kind, ok, data); err != nil {
			return err
		}
	}
}

func answer(put func(...any) error, handle uint64, kind uint16, ok bool, data []byte) error {
	code := uint32(0)
	if !ok {
		code = 5
	}
	if kind != 0 || !ok {
		data = nil
	}
	return put(uint32(0x67446698), code, handle, data)
}
