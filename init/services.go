package main

import (
	"bufio"
	"bytes"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/user"
	"path/filepath"
	"runtime"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unsafe"
)

// Services: programs that always run. Each is described by a file in one of
// these folders; one on the data disk takes the place of one with the same
// name in the system.
//
//	run    /opt/fridolin/fridolin run    the program; words may be in "quotes"
//	user   fridolin                      as whom, else root
//	folder /data/fridolin                where; made if missing
//	set    NAME=value                    may come several times
//	needs  data network time             waits for these
//	grace  20                            seconds it gets to end by itself
//	off    yes                           not started by itself
//	call   /data/pc/socket               a socket, handed over as number 3 (CALLED=1 says so).
//	                                     When it ends well it starts again only when called there.
//	                                     Its user and its group may call
//	when   /data/node/asked.json         it only runs while there is such a file, or one of these
//	ports  low                           it may use the ports below 1024, which are root's
//	friend agent                         may call too, and the files of this user count as the
//	                                     service's own (docs/CELLS.md)
var serviceFolders = []string{"/etc/system/services", "/data/system/services"}

// What services get into their environment besides.
var forServices []string

type service struct {
	name string

	mu     sync.Mutex
	plan   plan
	wanted bool
	pid    int
	since  time.Time
	starts int
	last   string        // how it ended the last time
	sleeps string        // until what, if it is right that it does not run
	door   *os.File      // where it is called, while it sleeps too
	poke   chan struct{} // something is wanted
}

// plan is what the file says.
type plan struct {
	user, folder    string
	call, friend    string
	low             bool
	run, set, needs []string
	when            []string
	grace           time.Duration
	manual          bool
}

func (s *service) now() plan {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.plan
}

var services = struct {
	sync.Mutex
	all    map[string]*service
	ending bool
}{all: map[string]*service{}}

func startServices() {
	for _, e := range load() {
		say("%v", e)
	}
}

// load reads the files and starts what is new. What runs goes on as it is; what
// changed about it counts from its next start.
func load() []error {
	services.Lock()
	defer services.Unlock()
	var bad []error
	files := map[string]string{}
	for _, d := range serviceFolders {
		l, _ := os.ReadDir(d)
		for _, f := range l {
			if !f.IsDir() && !strings.HasPrefix(f.Name(), ".") {
				files[f.Name()] = filepath.Join(d, f.Name())
			}
		}
	}
	for name, file := range files {
		s, err := read(name, file)
		if err != nil {
			bad = append(bad, fmt.Errorf("service %s: %w", name, err))
			continue
		}
		if old := services.all[name]; old != nil {
			old.mu.Lock()
			old.plan = s.plan
			old.mu.Unlock()
			continue
		}
		services.all[name] = s
		go s.watch()
	}
	return bad
}
func read(name, file string) (*service, error) {
	b, err := os.ReadFile(file)
	if err != nil {
		return nil, err
	}
	p := plan{user: "root", folder: "/", grace: 20 * time.Second}
	for i, l := range strings.Split(string(b), "\n") {
		l = strings.TrimSpace(l)
		if l == "" || l[0] == '#' {
			continue
		}
		key, rest, _ := strings.Cut(l, " ")
		rest = strings.TrimSpace(rest)
		switch key {
		case "run":
			p.run = words(rest)
		case "user":
			p.user = rest
		case "folder":
			p.folder = rest
		case "set":
			p.set = append(p.set, rest)
		case "needs":
			p.needs = strings.Fields(rest)
		case "grace":
			n, err := strconv.Atoi(rest)
			if err != nil {
				return nil, fmt.Errorf("line %d: %w", i+1, err)
			}
			p.grace = time.Duration(n) * time.Second
		case "off":
			p.manual = rest == "yes"
		case "call":
			p.call = rest
		case "when":
			p.when = strings.Fields(rest)
		case "friend":
			p.friend = rest
		case "ports":
			p.low = rest == "low"
		default:
			return nil, fmt.Errorf("line %d: what is %q?", i+1, key)
		}
	}
	if len(p.run) == 0 || !filepath.IsAbs(p.run[0]) {
		return nil, errors.New("it needs \"run\" and the full path of a program")
	}
	// Where our scripts were before other versions of fridolin could lie over that folder.
	if n, ok := strings.CutPrefix(p.run[0], "/opt/fridolin/"); ok && (n == "start" || n == "node") {
		p.run[0] = scriptsAt + n
	}
	return &service{name: name, plan: p, wanted: !p.manual, poke: make(chan struct{}, 1)}, nil
}
func words(s string) []string {
	var out []string
	var w strings.Builder
	in, quoted := false, false
	for _, r := range s {
		switch {
		case r == '"':
			quoted, in = !quoted, true
		case r == ' ' && !quoted:
			if in {
				out = append(out, w.String())
				w.Reset()
			}
			in = false
		default:
			w.WriteRune(r)
			in = true
		}
	}
	if in {
		out = append(out, w.String())
	}
	return out
}

// watch runs a service for as long as it is wanted, again and again.
func (s *service) watch() {
	wait := time.Second
	for {
		s.mu.Lock()
		wanted := s.wanted
		s.mu.Unlock()
		if !wanted {
			<-s.poke
			wait = time.Second
			continue
		}
		if !s.asked() || !s.ready() {
			continue
		}
		began := time.Now()
		end, err := s.begin()
		how := ""
		if err != nil {
			how = err.Error()
		} else {
			how = s.follow(end)
		}
		s.mu.Lock()
		s.pid, s.last, s.since = 0, how, time.Now()
		wanted = s.wanted
		s.mu.Unlock()
		if !wanted {
			continue
		}
		if how == "status 0" && s.door != nil {
			s.called()
			wait = time.Second
			continue
		}
		if how == "status 0" && len(s.now().when) > 0 {
			wait = time.Second
			continue
		}
		if time.Since(began) > time.Minute {
			wait = time.Second
		}
		say("%s ended (%s). It starts again in %v", s.name, how, wait)
		select {
		case <-time.After(wait):
		case <-s.poke:
		}
		wait = min(2*wait, time.Minute)
	}
}

// asked waits for one of the files that the service is there for. False if something
// else is wanted in the meantime.
func (s *service) asked() bool {
	defer s.sleep("")
	for {
		when := s.now().when
		if len(when) == 0 || slices.ContainsFunc(when, func(f string) bool { _, err := os.Stat(f); return err == nil }) {
			return true
		}
		s.sleep("there is something to do")
		select {
		case <-time.After(5 * time.Second):
		case <-s.poke:
			return false
		}
	}
}

// ready waits for what the service needs. False if something else is wanted
// in the meantime.
func (s *service) ready() bool {
	for _, n := range s.now().needs {
		s.mu.Lock()
		s.last = "waits for " + n
		s.mu.Unlock()
		switch n {
		case "network", "time":
			c, most := online, 60*time.Second
			if n == "time" {
				c, most = timeKnown, 20*time.Second
			}
			select {
			case <-c:
			case <-time.After(most): // better late than never
			case <-s.poke:
				return false
			}
		case "data":
			for !mounted("/data") {
				select {
				case <-time.After(5 * time.Second):
				case <-s.poke:
					return false
				}
			}
		}
	}
	return true
}
func (s *service) begin() (chan int, error) {
	p := s.now()
	env := []string{"PATH=" + path, "LANG=C.UTF-8", "USER=" + p.user}
	attr := &syscall.SysProcAttr{Setsid: true}
	uid, gid := 0, 0
	u, err := user.Lookup(p.user)
	if err != nil {
		return nil, err
	}
	env = append(env, "HOME="+u.HomeDir)
	if p.user != "root" {
		uid, _ = strconv.Atoi(u.Uid)
		gid, _ = strconv.Atoi(u.Gid)
		attr.Credential = &syscall.Credential{Uid: uint32(uid), Gid: uint32(gid)}
		if p.low {
			attr.AmbientCaps = []uintptr{10} // CAP_NET_BIND_SERVICE
		}
	}
	if _, err := os.Stat(p.folder); errors.Is(err, os.ErrNotExist) {
		if err := os.MkdirAll(p.folder, 0o700); err != nil {
			return nil, err
		}
		os.Chown(p.folder, uid, gid)
	}
	env = append(append(env, forServices...), p.set...)
	callers := gid
	if p.friend != "" {
		f, err := user.Lookup(p.friend)
		if err != nil {
			return nil, err
		}
		friend, _ := strconv.Atoi(f.Uid)
		callers, _ = strconv.Atoi(f.Gid)
		// That goes by thread, and on to what the thread starts.
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		if err := befriend(friend, callers); err != nil {
			return nil, fmt.Errorf("friend %s: %w", p.friend, err)
		}
		defer befriend(-1, 0)
	}
	if p.call != "" && s.door == nil {
		if s.door, err = doorAt(p.call, uid, callers); err != nil {
			return nil, err
		}
	}
	log, err := openLog(s.name)
	if err != nil {
		return nil, err
	}
	r, w, err := os.Pipe()
	if err != nil {
		return nil, err
	}
	defer w.Close()
	null, err := os.Open("/dev/null")
	if err != nil {
		return nil, err
	}
	defer null.Close()
	files := []*os.File{null, w, w}
	if s.door != nil {
		files, env = append(files, s.door), append(env, "CALLED=1")
	}
	end, pid, err := start(p.run, &os.ProcAttr{Dir: p.folder, Env: env, Files: files, Sys: attr})
	if err != nil {
		r.Close()
		log.Close()
		return nil, err
	}
	go func() {
		log.copy(r)
		r.Close()
		log.Close()
	}()
	s.mu.Lock()
	s.pid, s.since, s.last = pid, time.Now(), ""
	s.starts++
	s.mu.Unlock()
	return end, nil
}

// The system's call for that (kernel/src/syscall/process.rs). Only root may.
func befriend(uid, gid int) error {
	if _, _, e := syscall.RawSyscall(syscall.SYS_PRCTL, cellCall, uintptr(uid), uintptr(gid)); e != 0 {
		return e
	}
	return nil
}

func doorAt(name string, uid, gid int) (*os.File, error) {
	os.Remove(name)
	l, err := net.ListenUnix("unix", &net.UnixAddr{Name: name, Net: "unix"})
	if err != nil {
		return nil, err
	}
	defer l.Close()
	l.SetUnlinkOnClose(false)
	if err := os.Lchown(name, uid, gid); err != nil {
		return nil, err
	}
	if err := os.Chmod(name, 0o660); err != nil {
		return nil, err
	}
	return l.File()
}

// called waits until somebody calls at its door, or something else is wanted.
func (s *service) called() {
	s.sleep("somebody calls")
	defer s.sleep("")
	r, w, err := os.Pipe()
	if err != nil {
		time.Sleep(time.Second)
		return
	}
	defer r.Close()
	done := make(chan struct{})
	go func() {
		defer close(done)
		type look struct {
			fd          int32
			want, there int16
		}
		l := [2]look{{int32(s.door.Fd()), 1, 0}, {int32(r.Fd()), 1, 0}}
		for {
			if _, _, e := syscall.Syscall6(syscall.SYS_PPOLL, uintptr(unsafe.Pointer(&l)), 2, 0, 0, 0, 0); e != syscall.EINTR {
				return
			}
		}
	}()
	select {
	case <-done:
	case <-s.poke:
	}
	w.Close() // that is told too
	<-done
}

// follow waits for the end, and asks for it when the service is not wanted
// any more. Its whole group goes with it.
func (s *service) follow(end chan int) string {
	var kill <-chan time.Time
	for {
		select {
		case code := <-end:
			s.mu.Lock()
			pid := s.pid
			s.mu.Unlock()
			syscall.Kill(-pid, syscall.SIGKILL)
			if code > 128 {
				return "signal: " + syscall.Signal(code-128).String()
			}
			return fmt.Sprint("status ", code)
		case <-s.poke:
			s.mu.Lock()
			if !s.wanted && kill == nil {
				syscall.Kill(-s.pid, syscall.SIGTERM)
				kill = time.After(s.plan.grace)
			}
			s.mu.Unlock()
		case <-kill:
			syscall.Kill(-s.pid, syscall.SIGKILL)
			kill = nil
		}
	}
}
func (s *service) sleep(until string) {
	s.mu.Lock()
	s.sleeps = until
	s.mu.Unlock()
}
func (s *service) want(on bool) {
	s.mu.Lock()
	s.wanted = on
	s.mu.Unlock()
	select {
	case s.poke <- struct{}{}:
	default:
	}
}

// quiet waits until the service has ended.
func (s *service) quiet() {
	for end := time.Now().Add(s.now().grace + 2*time.Second); time.Now().Before(end); time.Sleep(20 * time.Millisecond) {
		s.mu.Lock()
		pid := s.pid
		s.mu.Unlock()
		if pid == 0 {
			return
		}
	}
}
func stopServices() {
	services.Lock()
	defer services.Unlock()
	services.ending = true
	var wait sync.WaitGroup
	for _, s := range services.all {
		s.want(false)
		wait.Add(1)
		go func() {
			defer wait.Done()
			if s.quiet(); s.door != nil {
				s.door.Close() // it is on the disk, which is to be closed next
			}
		}()
	}
	wait.Wait()
}

// ---- what services say ----

const logSize = 8 << 20

type logFile struct {
	name string
	f    *os.File
	n    int64
}

func logPlace(name string) string {
	d := "/data/system/log"
	if !mounted("/data") {
		d = "/run/log"
	}
	return filepath.Join(d, name+".log")
}
func openLog(service string) (*logFile, error) { return openLogAt(logPlace(service)) }
func openLogAt(name string) (*logFile, error) {
	l := &logFile{name: name}
	if err := os.MkdirAll(filepath.Dir(l.name), 0o755); err != nil {
		return nil, err
	}
	return l, l.open()
}
func (l *logFile) open() error {
	f, err := os.OpenFile(l.name, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o640)
	if err != nil {
		return err
	}
	if st, err := f.Stat(); err == nil {
		l.n = st.Size()
	}
	l.f = f
	return nil
}
func (l *logFile) Close() { l.f.Close() }

// plain is text without what a terminal would take for orders.
func plain(b []byte) []byte {
	return bytes.Map(func(r rune) rune {
		if r < ' ' && r != '\n' && r != '\t' || r >= 0x7f && r < 0xa0 {
			return -1
		}
		return r
	}, b)
}

// copy writes line by line with the time before it. When the file is full it
// becomes the old one, and the one before that goes.
func (l *logFile) copy(r io.Reader) {
	b := bufio.NewReaderSize(r, 64<<10)
	for {
		line, err := b.ReadSlice('\n')
		if len(line) > 0 {
			line = plain(line)
			out := append([]byte(time.Now().UTC().Format("2006-01-02T15:04:05.000Z ")), line...)
			if out[len(out)-1] != '\n' {
				out = append(out, '\n')
			}
			n, _ := l.f.Write(out)
			if l.n += int64(n); l.n > logSize {
				l.f.Close()
				os.Rename(l.name, l.name+".old")
				if l.open() != nil {
					io.Copy(io.Discard, r)
					return
				}
			}
		}
		if err != nil && err != bufio.ErrBufferFull {
			return
		}
	}
}

// ---- sys: how a person or a program tells us what to do ----

const socket = "/run/system/ask" // in a folder only root enters
const usage = `sys                 how everything is
sys start NAME      start a service
sys stop NAME       stop it, until the machine starts anew
sys restart NAME
sys log NAME        what it said last
sys load            look for new services and for changes
sys log kernel      and what the kernel said; "crash" if it broke once
sys update FROM     a new version of the system, a file or an address. It is on
                    trial after the start that follows. "later" leaves that start to
                    you, "unsigned" takes what nobody has signed, "older" also a
                    version from before the one that runs
sys keys [LAYOUT]   the layout of a keyboard at this machine: us, uk, de, ch
sys password [add]  another password for the encrypted data, or one more
sys off             switch the machine off
sys reboot          start it anew
`

func listen() {
	os.MkdirAll(filepath.Dir(socket), 0o700)
	os.Remove(socket)
	l, err := net.Listen("unix", socket)
	if err != nil {
		say("%v", err)
		return
	}
	for {
		c, err := l.Accept()
		if err != nil {
			time.Sleep(time.Second)
			continue
		}
		go func() {
			defer c.Close()
			c.SetReadDeadline(time.Now().Add(10 * time.Second))
			line, err := bufio.NewReader(c).ReadString('\n')
			if err != nil {
				return
			}
			out, err := do(strings.Fields(line))
			if err != nil {
				fmt.Fprintf(c, "1%v\n", err)
			} else {
				fmt.Fprintf(c, "0%s", out)
			}
		}()
	}
}
func do(w []string) (string, error) {
	if len(w) == 0 {
		return status(), nil
	}
	if len(w) == 1 {
		switch w[0] {
		case "status":
			return status(), nil
		case "load":
			return "", errors.Join(load()...)
		case "off", "reboot":
			go func() { time.Sleep(100 * time.Millisecond); shutDown(0, w[0] == "reboot") }()
			return "", nil
		}
	}
	if len(w) != 2 || !slices.Contains([]string{"start", "stop", "restart"}, w[0]) {
		return "", errors.New(usage)
	}
	services.Lock()
	s, ending := services.all[w[1]], services.ending
	services.Unlock()
	if s == nil {
		return "", fmt.Errorf("there is no service %q", w[1])
	}
	if ending {
		return "", errors.New("the machine is being switched off")
	}
	if w[0] != "start" {
		s.want(false)
		s.quiet()
	}
	if w[0] != "stop" {
		s.want(true)
	}
	return "", nil
}
func status() string {
	services.Lock()
	defer services.Unlock()
	var l []string
	for _, s := range services.all {
		s.mu.Lock()
		state := "off"
		if s.pid != 0 {
			state = fmt.Sprintf("runs since %v as process %d", time.Since(s.since).Round(time.Second), s.pid)
		} else if s.wanted && s.sleeps != "" {
			state = "sleeps until " + s.sleeps
		} else if s.wanted {
			state = "starts again soon"
		}
		if s.last != "" && s.sleeps == "" {
			state += ", " + s.last
		}
		if s.starts > 1 {
			state += fmt.Sprintf(", started %d times", s.starts)
		}
		l = append(l, fmt.Sprintf("%-16s %s\n", s.name, state))
		s.mu.Unlock()
	}
	sort.Strings(l)
	data := "nowhere: gone after switching off"
	if mounted("/data") {
		data = "on the disk " + dataDisk
		if dataStore != dataDisk {
			data += ", encrypted"
		}
	}
	b, _ := os.ReadFile("/dev/net")
	var own []string
	for _, x := range strings.Split(string(b), "\n") {
		if f := strings.Fields(x); len(f) > 2 && f[0] == "address" {
			own = append(own, f[1]+" "+f[2])
		}
	}
	how, _ := standing.Load().(string)
	return fmt.Sprintf("system: %s\nservices:\n%sdata: %s\naddresses: %s\n", version()+how, strings.Join(l, ""), data, strings.Join(own, ", "))
}

// ask is the other side: the program sys.
func askQuietly(w ...string) (string, error) {
	c, err := net.Dial("unix", socket)
	if err != nil {
		return "", fmt.Errorf("the system does not answer: %w", err)
	}
	defer c.Close()
	fmt.Fprintln(c, strings.Join(w, " "))
	b, _ := io.ReadAll(c)
	if len(b) == 0 || b[0] != '0' {
		return "", errors.New(strings.TrimSpace(string(b[min(1, len(b)):])))
	}
	return string(b[1:]), nil
}

func ask(w []string) int {
	if own := map[string]func([]string) error{"update": updateMain, "keys": keysMain, "password": passwordMain}; len(w) > 0 && own[w[0]] != nil {
		if err := own[w[0]](w[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "sys:", strings.TrimSpace(err.Error()))
			return 1
		}
		return 0
	}
	if len(w) == 2 && w[0] == "log" {
		from := logPlace(filepath.Base(w[1]))
		if w[1] == "kernel" {
			from = "/dev/kmsg"
		}
		b, err := os.ReadFile(from)
		if err != nil {
			fmt.Fprintln(os.Stderr, "sys:", err)
			return 1
		}
		l := strings.SplitAfter(string(b), "\n")
		fmt.Print(strings.Join(l[max(0, len(l)-60):], ""))
		return 0
	}
	s, err := askQuietly(w...)
	if err != nil {
		fmt.Fprintln(os.Stderr, "sys:", err)
		return 1
	}
	fmt.Print(s)
	return 0
}
