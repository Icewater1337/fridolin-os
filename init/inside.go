package main

import (
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
)

// init=/sbin/init args=bucket: the first program of a bucket. It does what the
// service outside (init/buckets.go) asks for over the line, and passes on what
// programs in here want from the network. There is no other way out.

const (
	agentName  = "agent"
	agentID    = 1000
	agentHome  = "/home/" + agentName
	proxyHere  = "127.0.0.1:3128"
	theHost    = "host.docker.internal" // as Docker's sandboxes call it
	ownBundle  = "/etc/ssl/certs/ca-certificates.crt"
	ownCA      = "/etc/ssl/bucket.crt"
	mostInside = 512 // streams
)

// wish is the first thing said on a stream, in both directions.
type wish struct {
	Do string `json:"do"`
	// begin
	Name string `json:"name,omitempty"`
	CA   string `json:"ca,omitempty"` // whose certificates count in here, besides the usual
	Now  int64  `json:"now,omitempty"`
	// exec
	Args  []string `json:"args,omitempty"`
	Env   []string `json:"env,omitempty"`
	Dir   string   `json:"dir,omitempty"`
	User  string   `json:"user,omitempty"`
	Input bool     `json:"input,omitempty"`
	// connect
	Port int `json:"port,omitempty"`
}

func bucketInside() {
	mountHome()
	line, err := os.OpenFile("/dev/wire", os.O_RDWR, 0)
	if err != nil {
		say("no line out of here: %v", err)
		off(125, false)
	}
	var env []string
	known := make(chan struct{})
	var once sync.Once
	m := newMux(line, false, mostInside, func(s *stream, b []byte) {
		defer s.Close()
		var w wish
		if json.Unmarshal(b, &w) != nil {
			return
		}
		switch w.Do {
		case "begin":
			once.Do(func() { env = settle(w); startInside(); close(known) })
			io.WriteString(s, "ok")
			s.CloseWrite()
			io.Copy(io.Discard, s)
		case "time":
			setTime(w.Now)
		case "exec":
			<-known
			runFor(s, w, env)
		case "connect":
			c, err := net.DialTimeout("tcp", net.JoinHostPort("127.0.0.1", strconv.Itoa(w.Port)), 10*time.Second)
			if err != nil {
				return
			}
			splice(s, c)
		case "off":
			go shutDown(0, false)
			<-s.m.over
		}
	})
	l, err := net.Listen("tcp", proxyHere)
	if err != nil {
		say("%v", err)
		off(125, false)
	}
	atDoor(l)
	_, port, _ := net.SplitHostPort(proxyHere)
	forServices = []string{"HTTP_PROXY=http://" + proxyHere, "HTTPS_PROXY=http://" + proxyHere, "CONTAINERS_PROXY=" + port}
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				time.Sleep(10 * time.Millisecond)
				continue
			}
			go func() {
				b, _ := json.Marshal(wish{Do: "proxy"})
				s, err := m.open(b)
				if err != nil {
					c.Close()
					return
				}
				splice(s, c)
			}()
		}
	}()
	<-m.over
	shutDown(0, false) // nobody is there any more
}

// atDoor lets containers reach a listener of ours, at the first address of their networks
// (docs/CELLS.md). Else they see nothing of what listens here.
func atDoor(l net.Listener) {
	c, err := l.(*net.TCPListener).SyscallConn()
	if err == nil {
		err = errors.Join(c.Control(func(fd uintptr) { err = syscall.SetsockoptInt(int(fd), cellCall, 2, containersUser) }), err)
	}
	if err != nil {
		say("containers have no way out: %v", err)
	}
}

const containersUser = 10004

// startInside gives the bucket its containers (docs/BUCKETS.md): the service that runs on
// the system itself too, and the name that people know. If somebody has installed
// something else under that name, it stays.
func startInside() {
	os.Mkdir("/data", 0o755)
	for _, n := range []string{"docker", "docker-compose"} {
		os.Symlink("/usr/lib/fridolin-os/"+n, "/usr/bin/"+n)
	}
	serviceFolders = []string{"/etc/system/inside"}
	startServices()
}

// mountHome has the home folder on the disk, and one for things that nobody
// misses after switching off.
func mountHome() {
	if openStore() {
		mountAll([]place{{systemVolume, "/system"}})
		ownSystem()
		mountAll([]place{{"home", agentHome}, {scratch, "/tmp"}})
	}
	// What only counts while it runs. Its folders stay: packages make some once.
	filepath.WalkDir("/run", func(p string, d fs.DirEntry, err error) error {
		if err == nil && !d.IsDir() {
			os.Remove(p)
		}
		return nil
	})
	fresh := true
	if l, err := os.ReadDir(agentHome); err == nil && len(l) > 0 {
		fresh = false
	}
	if fresh {
		os.MkdirAll(agentHome, 0o755)
		for _, d := range []string{"", ".local", ".local/bin", ".config", ".cache"} {
			d = filepath.Join(agentHome, d)
			os.Mkdir(d, 0o755)
			os.Chown(d, agentID, agentID)
		}
	}
	syscall.Chmod("/tmp", 0o1777) // os.Chmod leaves out the 1
	os.MkdirAll("/run/user/1000", 0o700)
	os.Chown("/run/user/1000", agentID, agentID)
	// Whoever is in here may be root: the wall is around the machine, not in it.
	// That is so only here; the system outside has no such program.
	// It is a file of its own: with the right to be root on /sbin/init itself, all that
	// goes by another name of that one would have it too.
	os.Remove("/usr/bin/sudo")
	f, err := os.OpenFile("/usr/bin/sudo", os.O_CREATE|os.O_EXCL|os.O_RDWR, 0o755)
	if err == nil {
		if lendTo(f, "/sbin/init") != nil { // in memory, or somebody has another one
			err = copyInto(f, "/sbin/init")
		}
		err = errors.Join(err, syscall.Fchmod(int(f.Fd()), 0o4755), f.Close()) // os.Chmod leaves out the 4
	}
	if err != nil {
		say("sudo: %v", err)
	}
}

func copyInto(f *os.File, from string) error {
	s, err := os.Open(from)
	if err != nil {
		return err
	}
	defer s.Close()
	_, err = io.Copy(f, s)
	return err
}

// settle makes the place what the service outside says, and returns the
// environment that programs get.
func settle(w wish) []string {
	setTime(w.Now)
	syscall.Sethostname([]byte(w.Name))
	os.WriteFile("/etc/hostname", []byte(w.Name+"\n"), 0o644)
	os.WriteFile("/etc/hosts", []byte("127.0.0.1 localhost "+w.Name+" gateway.docker.internal\n::1 localhost\n"), 0o644)
	os.WriteFile(ownCA, []byte(w.CA), 0o644)
	trust(w.CA)
	env := []string{
		"PATH=" + agentHome + "/.local/bin:" + path, "HOME=" + agentHome, "USER=" + agentName, "LOGNAME=" + agentName,
		"SHELL=/bin/bash", "LANG=C.UTF-8", "XDG_RUNTIME_DIR=/run/user/1000", "NPM_CONFIG_PREFIX=" + agentHome + "/.local",
		"NODE_USE_ENV_PROXY=1", "SSL_CERT_FILE=" + ownBundle, "REQUESTS_CA_BUNDLE=" + ownBundle, "NODE_EXTRA_CA_CERTS=" + ownCA,
		"PROXY_CA_CERT_B64=" + base64.StdEncoding.EncodeToString([]byte(w.CA)),
	}
	for name, v := range map[string]string{"HTTP_PROXY": "http://" + proxyHere, "HTTPS_PROXY": "http://" + proxyHere, "NO_PROXY": "localhost,127.0.0.1,::1"} {
		env = append(env, name+"="+v, strings.ToLower(name)+"="+v)
	}
	return env
}
func setTime(ns int64) {
	now := time.Now().UnixNano()
	if d := now - ns; ns > 0 && (d > 5e7 || d < -5e7) {
		t := syscall.NsecToTimeval(ns)
		syscall.Settimeofday(&t)
	}
}

// ---- what programs say, and how they end ----

// A stream back from a program is a row of parts: 1 byte what it is, 4 bytes how
// long, and that.
const (
	partOut = 1
	partErr = 2
	partEnd = 3 // the exit status
	partBad = 4 // it did not start: why
)

type reply struct {
	mu sync.Mutex
	w  io.Writer
}

func (p *reply) put(kind byte, b []byte) error {
	p.mu.Lock()
	defer p.mu.Unlock()
	h := binary.LittleEndian.AppendUint32([]byte{kind}, uint32(len(b)))
	_, err := p.w.Write(append(h, b...))
	return err
}

// eachPart reads such a row to its end.
func eachPart(r io.Reader, do func(kind byte, b []byte) error) error {
	for {
		var h [5]byte
		if _, err := io.ReadFull(r, h[:]); err != nil {
			if err == io.EOF {
				return nil
			}
			return err
		}
		n := binary.LittleEndian.Uint32(h[1:])
		if n > 1<<20 {
			return errors.New("a part that is too long")
		}
		b := make([]byte, n)
		if _, err := io.ReadFull(r, b); err != nil {
			return err
		}
		if err := do(h[0], b); err != nil {
			return err
		}
	}
}

func runFor(s *stream, w wish, env []string) {
	p := &reply{w: s}
	defer func() {
		s.CloseWrite()
		if w.Input {
			io.Copy(io.Discard, s)
		}
	}()
	bad := func(err error) { p.put(partBad, []byte(err.Error())) }
	if len(w.Args) == 0 {
		bad(errors.New("nothing to run"))
		return
	}
	env = append(append([]string{}, env...), w.Env...)
	id := uint32(agentID)
	if w.User == "root" {
		id = 0
		env = append(env, "HOME=/root", "USER=root", "LOGNAME=root")
	}
	name, err := find(w.Args[0], env)
	if err != nil {
		bad(err)
		return
	}
	dir := w.Dir
	if dir == "" {
		dir = agentHome
	}
	var in, inEnd *os.File
	if w.Input {
		in, inEnd, err = os.Pipe()
	} else {
		in, err = os.Open("/dev/null")
	}
	if err != nil {
		bad(err)
		return
	}
	outEnd, out, err1 := os.Pipe()
	errEnd, errs, err2 := os.Pipe()
	if err := errors.Join(err1, err2); err != nil {
		bad(err)
		return
	}
	end, _, err := startAs(name, w.Args, &os.ProcAttr{
		Dir: dir, Env: env, Files: []*os.File{in, out, errs},
		Sys: &syscall.SysProcAttr{Setsid: true, Credential: &syscall.Credential{Uid: id, Gid: id}},
	})
	in.Close()
	out.Close()
	errs.Close()
	defer outEnd.Close()
	defer errEnd.Close()
	if err != nil {
		if inEnd != nil {
			inEnd.Close()
		}
		bad(err)
		return
	}
	if inEnd != nil {
		go func() {
			io.Copy(inEnd, s)
			inEnd.Close()
		}()
	}
	var both sync.WaitGroup
	said := make(chan struct{}, 1)
	var busy atomic.Int32 // has something in hand
	for kind, r := range map[byte]*os.File{partOut: outEnd, partErr: errEnd} {
		both.Add(1)
		go func() {
			defer both.Done()
			b := make([]byte, 32<<10)
			for {
				n, err := r.Read(b)
				busy.Add(1)
				bad := n > 0 && p.put(kind, b[:n]) != nil
				busy.Add(-1)
				if bad || err != nil {
					r.Close() // nobody listens any more: with its next word the program ends
					return
				}
				select {
				case said <- struct{}{}:
				default:
				}
			}
		}()
	}
	code := <-end
	// What it left running may keep its output open. Nobody waits for that, only
	// for what has been said already.
	quiet := make(chan struct{})
	go func() { both.Wait(); close(quiet) }()
	for waiting := true; waiting; {
		select {
		case <-quiet:
			waiting = false
		case <-said:
		case <-time.After(300 * time.Millisecond):
			waiting = busy.Load() > 0
		}
	}
	p.put(partEnd, binary.LittleEndian.AppendUint32(nil, uint32(code)))
}

// find looks for a program as a shell does.
func find(name string, env []string) (string, error) {
	if strings.Contains(name, "/") {
		return name, nil
	}
	for _, e := range env {
		if l, ok := strings.CutPrefix(e, "PATH="); ok {
			for _, d := range filepath.SplitList(l) {
				f := filepath.Join(d, name)
				if st, err := os.Stat(f); err == nil && !st.IsDir() && st.Mode()&0o111 != 0 {
					return f, nil
				}
			}
		}
	}
	return "", errors.New(name + ": there is no such program")
}

// ---- sudo ----

// sudoMain is "sudo" in a bucket: its agent may, without more. Services there that run as
// somebody else may not.
func sudoMain(args []string) int {
	if os.Geteuid() != 0 {
		return complain("sudo: only in a bucket")
	}
	if u := os.Getuid(); u != 0 && u != agentID {
		return complain("sudo: only for " + agentName)
	}
	for len(args) > 0 && strings.HasPrefix(args[0], "-") {
		if args[0] == "-u" && len(args) > 1 && args[1] == "root" {
			args = args[1:]
		} else if args[0] != "-n" && args[0] != "-E" && args[0] != "-H" && args[0] != "--" {
			return complain("sudo: unknown option " + args[0])
		}
		args = args[1:]
	}
	env := os.Environ()
	for len(args) > 0 && strings.Contains(args[0], "=") {
		env = append(env, args[0])
		args = args[1:]
	}
	if len(args) == 0 {
		return complain("sudo: nothing to run")
	}
	syscall.Setgroups(nil)
	if err := errors.Join(syscall.Setresgid(0, 0, 0), syscall.Setresuid(0, 0, 0)); err != nil {
		return complain("sudo: " + err.Error())
	}
	env = append(env, "SUDO_USER="+agentName, "USER=root", "LOGNAME=root")
	name, err := find(args[0], []string{"PATH=" + os.Getenv("PATH") + ":" + path})
	if err == nil {
		err = syscall.Exec(name, args, env)
	}
	complain("sudo: " + err.Error())
	return 127
}
func complain(s string) int {
	os.Stderr.WriteString(s + "\n")
	return 1
}
