package main

import (
	"bufio"
	"bytes"
	"cmp"
	"context"
	"crypto/rand"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"io"
	"maps"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"fridolin-os/pc"
)

// pcs is the service that keeps ordinary PCs, for Windows for example (docs/WINDOWS.md).
// Each is a virtual machine in a cell of its own (pckeeper.go). All that it says to the
// world goes through here, and what it may reach is decided here. The command "pc"
// passes on what it was asked; the page for the browser (pcpage.go) does the same.

const (
	pcsFolder   = "/data/pc"
	pcsRest     = 20 * time.Second // after so long with nothing to do it goes
	pcsSocket   = "socket"
	pcsPort     = 17779 // the page, for this computer only
	pcStreams   = 1024
	pcRoom      = 64 << 10         // of each, in each direction: 64 MB for all of them
	pcAnswers   = 10 * time.Second // so long a keeper has to say yes
	pcMostFiles = 1 << 40
	pcTight     = 10              // gigabytes: from here on the free room is mentioned
	pcOffWithin = 5 * time.Minute // so long somebody who asked waits for an answer
	// A Windows with updates at its end takes minutes, and it must not lose its power then.
	// With this whole computer: "grace" in image/system/etc/system/services/pc is a bit longer.
	pcOffAtLast = 15 * time.Minute
	pcAgain     = 150 * time.Second
	pcListens   = 2 * time.Minute // one that starts does not hear the power button yet
	pcIgnores   = time.Minute     // and one that is locked shows by then that it does not listen
)

// pcPlan is what stays of a PC.
type pcPlan struct {
	Name      string   `json:"name"`
	Memory    int      `json:"memory"` // megabytes
	CPUs      int      `json:"cpus"`
	Disk      int      `json:"disk"`      // gigabytes that it believes to have
	Installer string   `json:"installer"` // one of our files, as its USB drive
	Screen    string   `json:"screen"`
	Network   string   `json:"network"` // "internet" or "none"
	Allow     []string `json:"allow"`   // what else it reaches: ADDRESS[/BITS][:PORT]
	Publish   []string `json:"publish"` // [ADDRESS:]PORT:PORT, here and there
	Address   string   `json:"address"`
	Number    string   `json:"number"`
	Answers   string   `json:"answers"` // for the installer: "usual", "none", or a text
	On        bool     `json:"on"`      // it was on when this computer was switched off
}
type pcOne struct {
	k      *pcs
	folder string
	turn   sync.Mutex
	mu     sync.Mutex
	plan   pcPlan
	runs   *pcRuns
}
type pcRuns struct {
	proc   *os.Process
	line   *mux
	doors  []net.Listener
	since  time.Time
	ended  chan struct{}
	result string
}
type pcs struct {
	folder string
	mu     sync.Mutex
	all    map[string]*pcOne
	page   *pcPage
	busy   atomic.Int32 // commands at work
}

func pcsMain(args []string) int {
	k := &pcs{folder: pcsFolder, all: map[string]*pcOne{}}
	if len(args) == 2 && args[0] == "-folder" {
		k.folder = args[1]
	}
	if err := k.serve(); err != nil {
		fmt.Fprintln(os.Stderr, "pc:", err)
		return 1
	}
	return 0
}

func (k *pcs) serve() error {
	for _, d := range []string{k.folder, k.file(""), filepath.Join(k.folder, "machines")} {
		if err := os.MkdirAll(d, 0o700); err != nil {
			return err
		}
	}
	os.Chmod(k.folder, 0o700)
	l, err := os.ReadDir(filepath.Join(k.folder, "machines"))
	if err != nil {
		return err
	}
	for _, e := range l {
		p := &pcOne{k: k, folder: filepath.Join(k.folder, "machines", e.Name())}
		text, err := os.ReadFile(filepath.Join(p.folder, "pc.json"))
		if err == nil {
			err = json.Unmarshal(text, &p.plan)
		}
		if err != nil || p.plan.Name != e.Name() || !goodName(e.Name()) {
			note("%s cannot be read and is left alone: %v", e.Name(), err)
			continue
		}
		k.all[p.plan.Name] = p
	}
	s, called, err := k.door()
	if err != nil {
		return err
	}
	k.page = newPage(k)
	go k.page.serve()
	note("%d PCs", len(k.all))
	term := make(chan os.Signal, 1)
	signal.Notify(term, syscall.SIGTERM, syscall.SIGINT)
	go func() {
		<-term
		var all sync.WaitGroup
		for _, p := range k.list() {
			all.Add(1)
			go func() { defer all.Done(); p.end(withAll) }()
		}
		all.Wait()
		os.Exit(0)
	}()
	for _, p := range k.list() {
		if p.plan.On {
			k.busy.Add(1)
			go func() {
				defer k.busy.Add(-1)
				if err := p.start(); err != nil {
					note("%s: %v", p.plan.Name, err)
				}
			}()
		}
	}
	for {
		if called {
			s.SetDeadline(time.Now().Add(pcsRest))
		}
		c, err := s.Accept()
		if errors.Is(err, os.ErrDeadlineExceeded) {
			if !k.needed() {
				return nil // whoever calls next wakes it up
			}
			continue
		} else if errors.Is(err, net.ErrClosed) {
			return err
		} else if err != nil {
			time.Sleep(100 * time.Millisecond)
			continue
		}
		k.busy.Add(1)
		go func() {
			defer k.busy.Add(-1)
			k.answer(c)
		}()
	}
}

// door is where the command finds it. The system may have it already, and then starts
// this service only when somebody calls there.
func (k *pcs) door() (l *net.UnixListener, called bool, err error) {
	if os.Getenv("CALLED") == "1" {
		os.Unsetenv("CALLED")
		f := os.NewFile(3, "door")
		defer f.Close()
		l, err := net.FileListener(f)
		if err != nil {
			return nil, false, err
		}
		if l, ok := l.(*net.UnixListener); ok {
			return l, true, nil
		}
		return nil, false, errors.New("that is no door")
	}
	name := filepath.Join(k.folder, pcsSocket)
	os.Remove(name)
	l, err = net.ListenUnix("unix", &net.UnixAddr{Name: name, Net: "unix"})
	return l, false, err
}

// needed: a PC runs, a command is at work, or a browser may come.
func (k *pcs) needed() bool {
	if k.busy.Load() > 0 || k.page.awaited() {
		return true
	}
	return slices.ContainsFunc(k.list(), func(p *pcOne) bool {
		p.mu.Lock()
		defer p.mu.Unlock()
		return p.runs != nil || p.plan.On
	})
}
func (k *pcs) file(name string) string { return filepath.Join(k.folder, "files", name) }

// room is how many bytes are free where the PCs' disks lie. They take it as they fill up,
// and one that cannot write any more breaks.
func (k *pcs) room() int64 {
	var s syscall.Statfs_t
	if syscall.Statfs(k.folder, &s) != nil {
		return 0
	}
	return int64(s.Bavail) * s.Bsize
}
func (k *pcs) list() (l []*pcOne) {
	k.mu.Lock()
	defer k.mu.Unlock()
	for _, n := range slices.Sorted(maps.Keys(k.all)) {
		l = append(l, k.all[n])
	}
	return l
}

// ---- the command ----

const pcHelp = `pc keeps ordinary PCs in machines of their own, for Windows for example.

  pc ls                          those that there are
  pc get FILE|URL [NAME]         takes in a file to install from, such as Windows.iso
  pc files                       these files; "pc drop NAME" removes one
  pc new NAME --installer FILE   a new one that starts from this file
     --memory 8G  --cpus 4  --disk 64G  --screen 1280x800
     --network internet|none     it never reaches this computer or the local network,
     --allow ADDRESS[:PORT]      but for what is named so (again for each)
     --publish PORT              a port of it, for this computer only;
                                 0.0.0.0:3389:3389 is one for the whole network
  pc set NAME ...                changes any of that, from its next start on;
                                 --installer none takes the file out
  pc start NAME, pc stop NAME    as with the power button; --force: as with the plug;
                                 --battery: as if its battery ran out. A Windows that
                                 is locked only listens to that
  pc rm NAME                     removes it with all that is on its disk
  pc open [--network]            a link to the page with their screens; --network: also
                                 for other computers, from now on; --close: no longer
  pc picture NAME FILE           what is on its screen now (PNG)
  pc log NAME
`

func pcMain(args []string) int {
	folder := cmp.Or(os.Getenv("PC_FOLDER"), pcsFolder)
	if len(args) == 0 || args[0] == "help" || args[0] == "--help" {
		fmt.Print(pcHelp)
		return 0
	}
	fail := func(err error) int {
		fmt.Fprintln(os.Stderr, "pc:", err)
		return 1
	}
	q := asked{Args: args}
	var send io.Reader
	var keep *os.File
	switch {
	case args[0] == "get" && len(args) > 1 && !strings.Contains(args[1], "://"):
		f, err := os.Open(args[1])
		if err != nil {
			return fail(err)
		}
		if len(args) == 2 {
			q.Args = append(q.Args, filepath.Base(args[1]))
		}
		send, q.Input = f, true
	case args[0] == "picture" && len(args) == 3:
		f, err := os.Create(args[2])
		if err != nil {
			return fail(err)
		}
		keep = f
	}
	for i, a := range args {
		if name, ok := strings.CutPrefix(a, "--answers="); ok && name != "usual" && name != "none" {
			b, err := os.ReadFile(name)
			if err != nil {
				return fail(err)
			}
			q.Args[i] = "--answers=" + string(b)
		}
	}
	c, err := net.Dial("unix", filepath.Join(folder, pcsSocket))
	if err != nil {
		return fail(fmt.Errorf("the service \"pc\" does not answer: %w", err))
	}
	b, _ := json.Marshal(q)
	if _, err := c.Write(append(b, '\n')); err != nil {
		return fail(err)
	}
	if send != nil {
		go func() {
			io.Copy(c, send)
			c.(*net.UnixConn).CloseWrite()
		}()
	}
	code := 1
	err = eachPart(c, func(kind byte, b []byte) error {
		switch kind {
		case partOut:
			to := os.Stdout
			if keep != nil {
				to = keep
			}
			_, err := to.Write(b)
			return err
		case partErr:
			os.Stderr.Write(b)
		case partEnd:
			code = 0
		case partBad:
			fmt.Fprintf(os.Stderr, "pc: %s\n", b)
		}
		return nil
	})
	if err != nil {
		return fail(err)
	}
	return code
}

func (k *pcs) answer(c net.Conn) {
	defer c.Close()
	r := bufio.NewReader(c)
	var text []byte
	for len(text) < longestWords {
		b, err := r.ReadSlice('\n')
		text = append(text, b...)
		if err == nil {
			break
		} else if err != bufio.ErrBufferFull {
			return
		}
	}
	var q asked
	if json.Unmarshal(text, &q) != nil {
		return
	}
	p := &reply{w: c}
	out, err := k.do(q.Args, r, func(s string) { p.put(partErr, []byte(s)) })
	if err != nil {
		p.put(partBad, []byte(err.Error()))
		return
	}
	for len(out) > 0 {
		n := min(len(out), 16<<10)
		p.put(partOut, out[:n])
		out = out[n:]
	}
	p.put(partEnd, make([]byte, 4))
}

var pcOptions = map[string]bool{"memory": true, "cpus": true, "disk": true, "installer": true, "screen": true, "network": true, "allow": true, "publish": true, "answers": true}

func (k *pcs) do(args []string, input io.Reader, say func(string)) ([]byte, error) {
	if len(args) == 0 {
		return []byte(pcHelp), nil
	}
	what := args[0]
	known := map[string]bool{}
	switch what {
	case "new", "set":
		known = pcOptions
	case "stop":
		known["force"], known["battery"] = false, false
	case "rm":
		known["force"] = false
	case "open":
		known["network"], known["close"] = false, false
	case "ls":
		known["json"] = false
	}
	names, has, err := options(args[1:], known)
	if err != nil {
		return nil, err
	}
	one := func(do func(p *pcOne) ([]byte, error)) ([]byte, error) {
		if len(names) == 0 {
			return nil, errors.New("which one?")
		}
		k.mu.Lock()
		p := k.all[names[0]]
		k.mu.Unlock()
		if p == nil {
			return nil, fmt.Errorf("there is no %q", names[0])
		}
		return do(p)
	}
	switch what {
	case "ls":
		return k.table(has["json"] != nil)
	case "files":
		l, err := k.files()
		var b bytes.Buffer
		for _, f := range l {
			fmt.Fprintf(&b, "%-50s %6d MB\n", f.Name, f.Size>>20)
		}
		return b.Bytes(), err
	case "get":
		if len(names) == 0 {
			return nil, errors.New("get FILE|URL [NAME]")
		}
		return nil, k.get(names[0], names[1:], input, say)
	case "drop":
		if len(names) != 1 || !goodFile(names[0]) {
			return nil, errors.New("drop NAME")
		}
		return nil, os.Remove(k.file(names[0]))
	case "new":
		if len(names) != 1 {
			return nil, errors.New("new NAME ...")
		}
		return k.create(names[0], has)
	case "set":
		return one(func(p *pcOne) ([]byte, error) { return nil, p.change(has) })
	case "start":
		return one(func(p *pcOne) ([]byte, error) { return nil, p.start() })
	case "stop":
		how := byButton
		if has["force"] != nil {
			how = byPlug
		} else if has["battery"] != nil {
			how = byBattery
		}
		return one(func(p *pcOne) ([]byte, error) { return nil, p.end(how) })
	case "rm":
		return one(func(p *pcOne) ([]byte, error) { return nil, p.remove() })
	case "picture":
		return one(func(p *pcOne) ([]byte, error) { return p.picture() })
	case "type":
		return one(func(p *pcOne) ([]byte, error) { return nil, p.press(names[1:]) })
	case "log":
		return one(func(p *pcOne) ([]byte, error) {
			b, err := os.ReadFile(filepath.Join(p.folder, "log"))
			return b[max(0, len(b)-64<<10):], err
		})
	case "open":
		return k.page.open(has["network"] != nil, has["close"] != nil)
	}
	return nil, fmt.Errorf("what is %q? See: pc help", what)
}

// ---- files to install from ----

type pcFile struct {
	Name string `json:"name"`
	Size int64  `json:"size"`
}

func goodFile(s string) bool {
	return s != "" && len(s) < 200 && s[0] != '.' && !strings.ContainsAny(s, "/\\\x00\n")
}
func (k *pcs) files() (all []pcFile, err error) {
	l, err := os.ReadDir(k.file(""))
	for _, e := range l {
		if i, err := e.Info(); err == nil && goodFile(e.Name()) {
			all = append(all, pcFile{e.Name(), i.Size()})
		}
	}
	return all, err
}

// get takes one in: from the network, or what comes along.
func (k *pcs) get(from string, name []string, input io.Reader, say func(string)) error {
	var size int64
	if strings.HasPrefix(from, "https://") || strings.HasPrefix(from, "http://") {
		u, err := url.Parse(from)
		if err != nil {
			return err
		}
		if len(name) == 0 {
			name = []string{filepath.Base(u.Path)}
		}
		q, err := http.NewRequest("GET", from, nil)
		if err != nil {
			return err
		}
		a, err := http.DefaultClient.Do(q)
		if err != nil {
			return err
		}
		defer a.Body.Close()
		if a.StatusCode != 200 {
			return errors.New(a.Status)
		}
		input, size = a.Body, a.ContentLength
	} else if len(name) == 0 {
		return errors.New("an address begins with https://")
	}
	if !goodFile(name[0]) {
		return fmt.Errorf("%q is no name for a file", name[0])
	}
	part := k.file("." + name[0] + ".part")
	f, err := os.Create(part)
	if err != nil {
		return err
	}
	defer os.Remove(part)
	b, done, told := make([]byte, 1<<20), int64(0), time.Now()
	for {
		n, err := input.Read(b)
		if n > 0 {
			if _, err := f.Write(b[:n]); err != nil {
				f.Close()
				return err
			}
			done += int64(n)
		}
		if err == io.EOF {
			break
		}
		if err != nil {
			f.Close()
			return err
		}
		if time.Since(told) > 5*time.Second {
			told = time.Now()
			say(fmt.Sprintf("%d of %d MB\n", done>>20, size>>20))
		}
	}
	if size > 0 && done != size {
		f.Close()
		return io.ErrUnexpectedEOF
	}
	if err := errors.Join(f.Sync(), f.Close()); err != nil {
		return err
	}
	note("file %s, %d MB", name[0], done>>20)
	return os.Rename(part, k.file(name[0]))
}

// ---- making and changing them ----

func (k *pcs) table(asJSONText bool) ([]byte, error) {
	type row struct {
		pcPlan
		Status string `json:"status"`
		Used   int64  `json:"used"` // bytes of the disk that are really there
	}
	rows := []row{}
	var b bytes.Buffer
	for _, p := range k.list() {
		p.mu.Lock()
		r := row{pcPlan: p.plan, Status: "off"}
		r.Answers = ""
		if p.runs != nil {
			r.Status = "on"
		}
		p.mu.Unlock()
		var s syscall.Stat_t
		if syscall.Stat(filepath.Join(p.folder, "disk"), &s) == nil {
			r.Used = s.Blocks * 512
		}
		rows = append(rows, r)
		fmt.Fprintf(&b, "%-20s %-4s %6d MB  %2d processors  disk %d of %d GB  %s\n", r.Name, r.Status, r.Memory, r.CPUs, r.Used>>30, r.Disk, r.Installer)
	}
	if n := k.room() >> 30; n < pcTight {
		fmt.Fprintf(&b, "only %d GB are free on this computer; a PC that cannot write breaks\n", n)
	}
	if asJSONText {
		s, err := asJSON(rows)
		return []byte(s), err
	}
	return b.Bytes(), nil
}

// apply puts options into a plan.
func (p *pcPlan) apply(k *pcs, has map[string][]string) (err error) {
	last := func(name string) string { return has[name][len(has[name])-1] }
	number := func(name string, least, most int) (n int) {
		n, e := strconv.Atoi(last(name))
		if e != nil || n < least || n > most {
			err = fmt.Errorf("--%s is from %d to %d", name, least, most)
		}
		return n
	}
	for name := range has {
		switch name {
		case "memory":
			p.Memory, err = megabytes(last(name))
			p.Memory &^= 1
			if err == nil && (p.Memory < 512 || p.Memory > 256<<10) {
				err = errors.New("--memory is from 512M to 256G")
			}
		case "cpus":
			p.CPUs = number(name, 1, 32)
		case "disk":
			var n int
			if n, err = megabytes(last(name)); err == nil && (n>>10 < p.Disk || n>>10 > 8<<10 || n < 1024) {
				err = fmt.Errorf("--disk is from %dG to 8192G: it can only grow", max(p.Disk, 1))
			}
			p.Disk = n >> 10
		case "installer":
			p.Installer = last(name)
			if p.Installer == "none" {
				p.Installer = ""
			} else if _, e := os.Stat(k.file(p.Installer)); e != nil || !goodFile(p.Installer) {
				err = fmt.Errorf("there is no file %q: pc get FILE", p.Installer)
			}
		case "screen":
			p.Screen = last(name)
			var w, h int
			if _, e := fmt.Sscanf(p.Screen, "%dx%d", &w, &h); e != nil || w < 640 || h < 480 || w > 2560 || h > 1600 {
				err = errors.New("--screen is from 640x480 to 2560x1600")
			}
		case "network":
			p.Network = last(name)
			if p.Network != "internet" && p.Network != "none" {
				err = errors.New("--network is internet or none")
			}
		case "answers":
			p.Answers = last(name)
		case "allow":
			if p.Allow = nil; last(name) == "none" {
				break
			}
			for _, a := range has[name] {
				if _, _, e := pcRule(a); e != nil {
					err = e
				}
				p.Allow = append(p.Allow, a)
			}
		case "publish":
			if p.Publish = nil; last(name) == "none" {
				break
			}
			for _, a := range has[name] {
				if _, _, e := pcDoor(a); e != nil {
					err = e
				}
				p.Publish = append(p.Publish, a)
			}
		}
		if err != nil {
			return err
		}
	}
	return nil
}

// pcRule is something in the local network that a PC may reach.
func pcRule(s string) (netip.Prefix, int, error) {
	host, p, ok := strings.Cut(s, ":")
	port := 0
	if ok {
		n, err := strconv.Atoi(p)
		if err != nil || n < 1 || n > 65535 {
			return netip.Prefix{}, 0, fmt.Errorf("%q is no port", p)
		}
		port = n
	}
	if !strings.Contains(host, "/") {
		host += "/32"
	}
	x, err := netip.ParsePrefix(host)
	if err != nil || !x.Addr().Is4() {
		return x, 0, fmt.Errorf("%q is no address", s)
	}
	return x, port, nil
}

// pcDoor is where a port of a PC can be reached.
func pcDoor(s string) (listen string, port int, err error) {
	w := strings.Split(s, ":")
	if len(w) == 1 {
		w = []string{"127.0.0.1", s, s}
	} else if len(w) == 2 {
		w = append([]string{"127.0.0.1"}, w...)
	}
	here, e := strconv.Atoi(w[1])
	if len(w) != 3 || e != nil || here < 1 || here > 65535 {
		return "", 0, fmt.Errorf("%q: [ADDRESS:]PORT:PORT, here and there", s)
	}
	if port, e = strconv.Atoi(w[2]); e != nil || port < 1 || port > 65535 {
		return "", 0, fmt.Errorf("%q is no port", w[2])
	}
	if _, e := netip.ParseAddr(w[0]); e != nil {
		return "", 0, fmt.Errorf("%q is no address", w[0])
	}
	return net.JoinHostPort(w[0], w[1]), port, nil
}

func (k *pcs) create(name string, has map[string][]string) ([]byte, error) {
	if err := possible(); err != nil {
		return nil, errors.New(strings.Replace(err.Error(), "there are no buckets", "there can be no PCs", 1))
	}
	if !goodName(name) {
		return nil, fmt.Errorf("%q is no name: small letters and numbers, please", name)
	}
	id := make([]byte, 8)
	rand.Read(id)
	n := binary.LittleEndian.Uint64(id)
	cpus := runtime.NumCPU()
	p := pcPlan{Name: name, Memory: 8192, CPUs: min(max(cpus/2, 2), 8), Screen: "1280x800", Network: "internet", Answers: "usual",
		Address: fmt.Sprintf("52:54:00:%02x:%02x:%02x", id[0], id[1], id[2]), Number: fmt.Sprintf("%012d", n%1e12)}
	if has["disk"] == nil {
		has["disk"] = []string{"64G"}
	}
	if err := p.apply(k, has); err != nil {
		return nil, err
	}
	one := &pcOne{k: k, plan: p, folder: filepath.Join(k.folder, "machines", name)}
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.all[name] != nil {
		return nil, fmt.Errorf("there is a %q already", name)
	}
	if err := os.Mkdir(one.folder, 0o700); err != nil {
		return nil, err
	}
	first, err := os.ReadFile("/usr/lib/fridolin-os/pc-settings")
	if err == nil {
		err = os.WriteFile(filepath.Join(one.folder, "settings"), first, 0o600)
	}
	if err == nil {
		err = one.save()
	}
	if err != nil {
		os.RemoveAll(one.folder)
		return nil, err
	}
	k.all[name] = one
	note("%s is new", name)
	more := ""
	if n := k.room() >> 30; n < int64(p.Disk) {
		more = fmt.Sprintf("its disk may grow to %d GB, but only %d GB are free on this computer\n", p.Disk, n)
	}
	return []byte(more + "now: pc start " + name + "\n"), nil
}

// save keeps the plan, and makes the disk as large as it says.
func (p *pcOne) save() error {
	text, err := json.MarshalIndent(p.plan, "", "  ")
	if err != nil {
		return err
	}
	d, err := os.OpenFile(filepath.Join(p.folder, "disk"), os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	if s, e := d.Stat(); e != nil || s.Size() < int64(p.plan.Disk)<<30 {
		err = d.Truncate(int64(p.plan.Disk) << 30)
	}
	d.Close()
	if err != nil {
		return err
	}
	name := filepath.Join(p.folder, "pc.json")
	f, err := os.OpenFile(name+".new", os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	_, err = f.Write(text)
	if err := errors.Join(err, f.Sync(), f.Close()); err != nil {
		return err
	}
	return os.Rename(name+".new", name)
}
func (p *pcOne) change(has map[string][]string) error {
	p.mu.Lock()
	defer p.mu.Unlock()
	old := p.plan
	new := old
	if err := new.apply(p.k, has); err != nil {
		return err
	}
	if p.runs != nil && new.Disk != old.Disk {
		return errors.New("its disk can grow only while it is off")
	}
	p.plan = new
	if err := p.save(); err != nil {
		p.plan = old
		return err
	}
	return nil
}
func (p *pcOne) remove() error {
	p.mu.Lock()
	on := p.runs != nil
	p.mu.Unlock()
	if on {
		return errors.New("it is on: pc stop " + p.plan.Name)
	}
	p.turn.Lock()
	defer p.turn.Unlock()
	bin := filepath.Join(p.k.folder, ".removed-"+p.plan.Name)
	os.RemoveAll(bin)
	if err := os.Rename(p.folder, bin); err != nil {
		return err
	}
	p.k.mu.Lock()
	delete(p.k.all, p.plan.Name)
	p.k.mu.Unlock()
	note("%s is removed", p.plan.Name)
	return os.RemoveAll(bin)
}

// ---- on and off ----

func (p *pcOne) start() error {
	p.turn.Lock()
	defer p.turn.Unlock()
	p.mu.Lock()
	on, plan := p.runs != nil, p.plan
	p.mu.Unlock()
	if on {
		return nil
	}
	if err := possible(); err != nil {
		return err
	}
	if p.k.room() < 512<<20 {
		return errors.New("the disk of this computer is full, and a PC that cannot write breaks")
	}
	fd, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM|syscall.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	theirs := os.NewFile(uintptr(fd[1]), "line")
	defer theirs.Close()
	ours, err := lineOf(fd[0])
	if err != nil {
		return err
	}
	log, err := openLogAt(filepath.Join(p.folder, "log"))
	if err != nil {
		ours.Close()
		return err
	}
	me, err := os.Executable()
	if err != nil {
		ours.Close()
		return err
	}
	in := func(name string) string { return filepath.Join(p.folder, name) }
	args := []string{"-bound", "-memory", strconv.Itoa(plan.Memory), "-cpus", strconv.Itoa(min(plan.CPUs, max(runtime.NumCPU(), 1))), "-settings", in("settings"),
		"-disk", in("disk"), "-screen", plan.Screen, "-address", plan.Address, "-number", plan.Number, "-wire", "3"}
	if plan.Installer != "" {
		args = append(args, "-installer", p.k.file(plan.Installer))
		switch plan.Answers {
		case "none", "":
		case "usual":
			args = append(args, "-answers", "usual")
		default:
			if err := os.WriteFile(in("answers"), []byte(plan.Answers), 0o600); err != nil {
				ours.Close()
				return err
			}
			args = append(args, "-answers", in("answers"))
		}
	}
	c := exec.Command(me, args...)
	c.Args[0] = "pc-machine"
	c.Env = []string{"PATH=" + path}
	c.ExtraFiles = []*os.File{theirs}
	c.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	said, err := c.StdoutPipe()
	if err == nil {
		c.Stderr = c.Stdout
		err = c.Start()
	}
	if err != nil {
		ours.Close()
		log.Close()
		return err
	}
	r := &pcRuns{proc: c.Process, since: time.Now(), ended: make(chan struct{})}
	way := newWay(plan)
	r.line = newMuxOf(pcRoom, ours, true, pcStreams, way.serve)
	for _, a := range plan.Publish {
		if err := r.door(a); err != nil {
			note("%s: %v", plan.Name, err)
		}
	}
	p.mu.Lock()
	p.runs = r
	p.plan.On = true
	p.save()
	p.mu.Unlock()
	note("%s is on", plan.Name)
	last := &lastLines{}
	go func() {
		log.copy(io.TeeReader(said, last))
		err := c.Wait()
		log.Close()
		for _, l := range r.doors {
			l.Close()
		}
		r.line.end(errLine)
		p.mu.Lock()
		r.result = string(plain([]byte(last.text())))
		p.runs = nil
		p.mu.Unlock()
		if err == nil {
			err = errors.New("well")
		}
		note("%s is off (%v)", plan.Name, err)
		close(r.ended)
	}()
	// Whatever is wrong shows at once.
	select {
	case <-r.ended:
		p.forget()
		return fmt.Errorf("it did not start: %s", r.result)
	case <-time.After(300 * time.Millisecond):
	}
	go func() { // it switched itself off
		<-r.ended
		p.k.mu.Lock()
		ends := p.k.page == nil || p.k.page.over
		p.k.mu.Unlock()
		if !ends {
			p.forget()
		}
	}()
	return nil
}

// forget that it was on.
func (p *pcOne) forget() {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.runs == nil && p.plan.On {
		p.plan.On = false
		p.save()
	}
}

// How a PC is switched off.
type pcEnd int

const (
	byButton  pcEnd = iota
	byBattery       // also if it does not listen to the button, as if its power ran out
	withAll         // the same, and then by the plug: this whole computer is about to go off
	byPlug
)

// end switches it off. Windows does not listen to the power button while it is locked, and a
// Windows that broke its shutdown off is locked. But it believes a battery that runs out.
// Whether it listened shows: if not, the same is on its screen a minute later.
func (p *pcOne) end(how pcEnd) error {
	p.k.mu.Lock()
	if how == withAll {
		p.k.page.over = true
	}
	p.k.mu.Unlock()
	p.mu.Lock()
	r := p.runs
	p.mu.Unlock()
	if r == nil {
		return nil
	}
	if how == byPlug {
		r.proc.Kill()
		<-r.ended
		return nil
	}
	var asking, heard, deaf atomic.Bool
	press := func() { // the keeper may be deaf too
		defer asking.Store(false)
		before, _ := p.look()
		if before == nil || pc.Dark(before) { // to save power? Then a key brings it back
			p.press([]string{"ctrl"})
			time.Sleep(5 * time.Second)
			before, _ = p.look()
		}
		s, err := r.ask(pcWish{Do: "button"})
		if err != nil {
			return
		}
		s.Close()
		heard.Store(true)
		select {
		case <-r.ended:
			return
		case <-time.After(pcIgnores):
		}
		if now, _ := p.look(); !pc.Unchanged(before, now) {
			return
		}
		note("%s does not listen to the power button", p.plan.Name)
		if deaf.Store(true); how != byButton {
			r.battery(50, 30*time.Second)
			r.battery(20, 10*time.Second)
			r.battery(3, 0)
		}
	}
	const beat = 5 * time.Second
	within := pcOffWithin
	if how == withAll {
		within = pcOffAtLast
	}
	for t := time.Duration(0); t < within && (heard.Load() || t < pcListens); t += beat {
		if (!heard.Load() || t > 0 && t%pcAgain == 0) && !asking.Swap(true) {
			go press()
		}
		select {
		case <-r.ended:
			return nil
		case <-time.After(beat):
		}
		if deaf.Load() && how == byButton {
			return errors.New("it does not listen to the power button, as Windows does not while it is locked. Sign in and switch it off there. Or let it believe that its battery is empty; what is not saved there is lost then: pc stop --battery " + p.plan.Name)
		}
	}
	if how == withAll {
		note("%s gets its plug pulled", p.plan.Name)
		r.proc.Kill()
		<-r.ended
		return nil
	}
	if deaf.Load() {
		r.battery(100, 0)
	}
	return errors.New("it is still on. Look at its screen: if it installs updates, let it. What pulls the plug: pc stop --force " + p.plan.Name)
}

// battery plugs in one with so many percent left, or changes the one that is there. Windows only
// switches itself off when it has seen one go down, not when it was empty from the start.
func (r *pcRuns) battery(left int, then time.Duration) {
	if s, err := r.ask(pcWish{Do: "battery", Port: left}); err == nil {
		s.Close()
	}
	select {
	case <-r.ended:
	case <-time.After(then):
	}
}

// ask opens a stream to the keeper.
func (r *pcRuns) ask(w pcWish) (*stream, error) {
	b, _ := json.Marshal(w)
	s, err := r.line.open(b)
	if err != nil {
		return nil, err
	}
	late := time.AfterFunc(pcAnswers, func() { s.fail(errors.New("no answer")) })
	defer late.Stop()
	var ok [1]byte
	if _, err := io.ReadFull(s, ok[:]); err != nil || ok[0] != 0 {
		s.Close()
		return nil, errors.New("there is nobody")
	}
	return s, nil
}

// door lets connections in to a port of the machine.
func (r *pcRuns) door(a string) error {
	listen, port, err := pcDoor(a)
	if err != nil {
		return err
	}
	l, err := net.Listen("tcp", listen)
	if err != nil {
		return err
	}
	r.doors = append(r.doors, l)
	go func() {
		for {
			c, err := l.Accept()
			if errors.Is(err, net.ErrClosed) {
				return
			} else if err != nil {
				time.Sleep(10 * time.Millisecond)
				continue
			}
			go func() {
				s, err := r.ask(pcWish{Do: "connect", Port: port})
				if err != nil {
					c.Close()
					return
				}
				splice(c, s)
			}()
		}
	}()
	return nil
}

func (p *pcOne) now() (*pcRuns, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.runs == nil {
		return nil, errors.New("it is off")
	}
	return p.runs, nil
}

// picture is what is on its screen.
func (p *pcOne) picture() ([]byte, error) {
	pic, err := p.look()
	if err != nil {
		return nil, err
	}
	var out bytes.Buffer
	err = png.Encode(&out, pic)
	return out.Bytes(), err
}
func (p *pcOne) look() (*image.RGBA, error) {
	r, err := p.now()
	if err != nil {
		return nil, err
	}
	s, err := r.ask(pcWish{Do: "screen"})
	if err != nil {
		return nil, err
	}
	defer s.Close()
	defer time.AfterFunc(pcAnswers, func() { s.fail(errors.New("no picture")) }).Stop()
	b, err := getMessage(s, longestMessage)
	if err != nil {
		return nil, err
	}
	w, h, tiles, err := unpack(b)
	if err != nil || w == 0 {
		return nil, errors.Join(errors.New("its screen is dark"), err)
	}
	pic := image.NewRGBA(image.Rect(0, 0, w, h))
	for _, t := range tiles {
		for i := 0; i < t.W*t.H; i++ {
			pic.SetRGBA(t.X+i%t.W, t.Y+i/t.W, color.RGBA{t.RGB[3*i], t.RGB[3*i+1], t.RGB[3*i+2], 255})
		}
	}
	return pic, nil
}

// press presses keys, for tests and scripts: "a", "enter", "ctrl+alt+del", or
// "point:X,Y" for a click there, in points of 32768.
func (p *pcOne) press(keys []string) error {
	r, err := p.now()
	if err != nil {
		return err
	}
	s, err := r.ask(pcWish{Do: "screen"})
	if err != nil {
		return err
	}
	defer s.Close()
	go func() {
		for {
			if _, err := getMessage(s, longestMessage); err != nil {
				return
			}
			putMessage(s, []byte{handSeen})
		}
	}()
	for _, k := range keys {
		if left, battery := strings.CutPrefix(k, "battery:"); battery || k == "power" {
			w := pcWish{Do: "button"}
			if battery {
				w.Do = "battery"
				if w.Port, err = strconv.Atoi(left); err != nil {
					return err
				}
			}
			b, err := r.ask(w)
			if err != nil {
				return errors.New("it does not listen to that")
			}
			b.Close()
			continue
		}
		if at, ok := strings.CutPrefix(k, "point:"); ok {
			var x, y int
			if _, err := fmt.Sscanf(at, "%d,%d", &x, &y); err != nil {
				return err
			}
			for _, button := range []byte{0, 1, 0} {
				putMessage(s, []byte{handPoint, byte(x), byte(x >> 8), byte(y), byte(y >> 8), button, 0})
				time.Sleep(60 * time.Millisecond)
			}
			continue
		}
		var codes []byte
		for _, w := range strings.Split(k, "+") {
			c := keyCode(w)
			if c == 0 {
				return fmt.Errorf("%q is no key", w)
			}
			codes = append(codes, c)
		}
		for _, c := range codes {
			putMessage(s, []byte{handKey, c, 1})
		}
		time.Sleep(60 * time.Millisecond)
		for _, c := range slices.Backward(codes) {
			putMessage(s, []byte{handKey, c, 0})
		}
		time.Sleep(60 * time.Millisecond)
	}
	return nil
}
func keyCode(s string) byte {
	if len(s) == 1 {
		switch c := s[0]; {
		case c >= 'a' && c <= 'z':
			return c - 'a' + 4
		case c >= '1' && c <= '9':
			return c - '1' + 0x1e
		case c == '0':
			return 0x27
		}
	}
	return map[string]byte{"enter": 0x28, "esc": 0x29, "backspace": 0x2a, "tab": 0x2b, "space": 0x2c, "minus": 0x2d, "equal": 0x2e, "semicolon": 0x33, "quote": 0x34, "comma": 0x36, "backslash": 0x31, "del": 0x4c, "right": 0x4f, "left": 0x50, "down": 0x51, "up": 0x52,
		"f1": 0x3a, "f2": 0x3b, "f3": 0x3c, "f4": 0x3d, "f5": 0x3e, "f6": 0x3f, "f7": 0x40, "f8": 0x41, "f9": 0x42, "f10": 0x43, "f11": 0x44, "f12": 0x45, "ctrl": 0xe0, "shift": 0xe1, "alt": 0xe2, "win": 0xe3, "period": 0x37, "slash": 0x38}[s]
}

// ---- its way to the world ----

// way decides what a PC reaches: the internet, never this computer, and of the local
// network only what was named.
type way struct {
	plan pcPlan
	name chan struct{} // so many questions about names at once
}

func newWay(p pcPlan) *way { return &way{plan: p, name: make(chan struct{}, 32)} }

func (w *way) allowed(a netip.AddrPort) bool {
	to := a.Addr().Unmap()
	if !to.Is4() || thisComputer(to) || to.As4()[0] == 0 || to.As4()[0] >= 224 {
		return false
	}
	// Public by their numbers, but for the inside of networks; clouds have services there.
	if to == netip.AddrFrom4([4]byte{168, 63, 129, 16}) || netip.PrefixFrom(netip.AddrFrom4([4]byte{192}), 24).Contains(to) {
		return false
	}
	for _, r := range w.plan.Allow {
		if p, port, err := pcRule(r); err == nil && p.Contains(to) && (port == 0 || port == int(a.Port())) {
			return true
		}
	}
	return w.plan.Network == "internet" && !localNetwork(to) && !neighbour(to)
}

// neighbour: in a network that this computer is in, even one with public addresses.
func neighbour(a netip.Addr) bool {
	l, err := net.InterfaceAddrs()
	if err != nil {
		return true
	}
	for _, i := range l {
		if n, ok := i.(*net.IPNet); ok && n.Contains(a.AsSlice()) {
			return true
		}
	}
	return false
}
func (w *way) serve(s *stream, text []byte) {
	defer s.Close()
	var q pcWish
	json.Unmarshal(text, &q)
	switch q.Do {
	case "tcp", "udp":
		to, err := netip.ParseAddrPort(q.To)
		if err != nil || !w.allowed(to) {
			s.Write([]byte{1})
			return
		}
		d := net.Dialer{Timeout: 20 * time.Second}
		ctx, cancel := context.WithCancel(context.Background())
		s.whenOver(cancel)
		c, err := d.DialContext(ctx, q.Do+"4", to.String())
		if err != nil {
			cancel()
			s.Write([]byte{2})
			return
		}
		s.Write([]byte{0})
		if q.Do == "tcp" {
			splice(c, s)
			cancel()
			return
		}
		go func() {
			defer c.Close()
			for {
				b, err := getMessage(s, 1<<16)
				if err != nil {
					return
				}
				c.Write(b)
			}
		}()
		b := make([]byte, 1<<16)
		for {
			n, err := c.Read(b)
			if errors.Is(err, syscall.ECONNREFUSED) {
				continue // it may be there later
			}
			if err != nil || putMessage(s, b[:n]) != nil {
				break
			}
		}
		c.Close()
		cancel()
	case "names":
		if w.plan.Network != "internet" {
			s.Write([]byte{1})
			return
		}
		w.name <- struct{}{}
		defer func() { <-w.name }()
		s.Write([]byte{0})
		if b, err := getMessage(s, 512); err == nil && question(b) {
			if a, err := askNames(b); err == nil {
				putMessage(s, a)
				s.CloseWrite()
				getMessage(s, 1) // until it has it
			}
		}
	}
}

// question: an ordinary one for one name, and nothing else. This computer's name server
// may trust it with more than a PC should have.
func question(q []byte) bool {
	two := func(at int) int { return int(q[at])<<8 | int(q[at+1]) }
	if len(q) < 17 || q[2]&0xf8 != 0 || two(4) != 1 || two(6) != 0 || two(8) != 0 || two(10) > 1 {
		return false
	}
	at := 12
	for q[at] != 0 {
		if q[at] > 63 || at > 12+255 || at+int(q[at])+6 > len(q) {
			return false
		}
		at += 1 + int(q[at])
	}
	at++
	if len(q) < at+4 {
		return false
	}
	kind := two(at)
	if kind == 0 || kind >= 249 && kind <= 254 || two(at+2) != 1 { // not whole zones
		return false
	}
	at += 4
	if two(10) == 0 {
		return at == len(q)
	}
	return len(q) >= at+11 && q[at] == 0 && two(at+1) == 41 && len(q) == at+11+two(at+9) // EDNS
}

// askNames passes a question on to the server that this computer asks itself.
func askNames(q []byte) ([]byte, error) {
	b, _ := os.ReadFile("/etc/resolv.conf")
	err := errors.New("nobody to ask")
	for range 2 {
		for _, l := range strings.Split(string(b), "\n") {
			f := strings.Fields(l)
			if len(f) < 2 || f[0] != "nameserver" {
				continue
			}
			var c net.Conn
			if c, err = net.DialTimeout("udp", net.JoinHostPort(f[1], "53"), time.Second); err != nil {
				continue
			}
			c.SetDeadline(time.Now().Add(3 * time.Second))
			c.Write(q)
			a, n := make([]byte, 1<<16), 0
			n, err = c.Read(a)
			c.Close()
			if err == nil && n > 2 && a[2]&2 != 0 { // "ask by TCP"
				if long, err := askLong(f[1], q); err == nil {
					return long, nil
				}
			}
			if err == nil {
				return a[:n], nil
			}
		}
	}
	return nil, err
}
func askLong(server string, q []byte) ([]byte, error) {
	c, err := net.DialTimeout("tcp", net.JoinHostPort(server, "53"), time.Second)
	if err != nil {
		return nil, err
	}
	defer c.Close()
	c.SetDeadline(time.Now().Add(3 * time.Second))
	c.Write(append(binary.BigEndian.AppendUint16(nil, uint16(len(q))), q...))
	var n [2]byte
	if _, err := io.ReadFull(c, n[:]); err != nil {
		return nil, err
	}
	a := make([]byte, binary.BigEndian.Uint16(n[:]))
	_, err = io.ReadFull(c, a)
	return a, err
}
