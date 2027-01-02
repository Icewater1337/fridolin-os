package main

import (
	"bufio"
	"cmp"
	"crypto/rand"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"maps"
	"net"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
)

// buckets is the service that keeps FrIDE's buckets. Each is a virtual machine
// (machine.go) with a disk of its own and one line to this service. All that
// goes in or out goes through here: what is run in it, the ports it shows, and
// each connection it wants to make, which proxy.go allows or not.
//
// It runs as FrIDE's user, as it does nothing that FrIDE could not do itself:
// the wall is between a bucket and everybody else, not between those two.
//
// FrIDE knows the command "sbx" of Docker's sandboxes. Ours takes the same words
// and says the same, so FrIDE needs no change. The command only passes on what
// it was asked; everything is done here.

const (
	bucketsFolder = "/data/buckets"
	bucketsSocket = "socket" // in there
	sbxVersion    = "v0.50.0"

	diskSize     = 64 << 30 // what a bucket believes to have; the file grows
	mostStreams  = 512      // that a bucket can have open at once
	startWithin  = 90 * time.Second
	endWithin    = 20 * time.Second
	leastMemory  = 256 // megabytes
	usualMemory  = 8192
	mostPorts    = 64
	mostRules    = 4096
	mostSecrets  = 256
	longestWords = 1 << 20
)

type rule struct {
	ID   string `json:"id"`
	Host string `json:"host"` // name:port
}
type secret struct {
	Hosts       []string `json:"hosts"`
	Placeholder string   `json:"placeholder"`
	Command     string   `json:"command"` // prints the real one
}

// plan of a bucket: what stays.
type bucketPlan struct {
	Name    string   `json:"name"`
	Memory  int      `json:"memory"` // megabytes
	Ports   []int    `json:"ports"`
	Rules   []rule   `json:"rules"`
	Secrets []secret `json:"secrets"`
}
type bucket struct {
	keep   *keeper
	folder string

	turn sync.Mutex // starting and stopping
	mu   sync.Mutex
	plan bucketPlan
	runs *running // nil if it does not
	gone bool
}

// running is a machine that is switched on.
type running struct {
	b      *bucket
	proc   *os.Process
	line   *mux
	proxy  *proxy
	ports  map[int]net.Listener
	ended  chan struct{} // closed once the process is gone
	result string

	mu    sync.Mutex
	users int         // commands that run in it, and connections to its ports
	rest  *time.Timer // since there are none
}
type keeper struct {
	folder string
	idle   time.Duration
	mu     sync.Mutex
	all    map[string]*bucket
}

func bucketsMain(args []string) int {
	fs := flag.NewFlagSet("buckets", flag.ContinueOnError)
	folder := fs.String("folder", bucketsFolder, "where they are")
	idle := fs.Duration("idle", 30*time.Second, "a bucket in which nothing is asked for is switched off after this")
	if fs.Parse(args) != nil {
		return 2
	}
	k := &keeper{folder: *folder, idle: *idle, all: map[string]*bucket{}}
	if err := k.serve(); err != nil {
		fmt.Fprintln(os.Stderr, "buckets:", err)
		return 1
	}
	return 0
}

// possible says why there can be no buckets here, if so. FrIDE shows it.
func possible() error {
	f, err := os.Open("/dev/bucket")
	if errors.Is(err, syscall.ENODEV) {
		return errors.New("there are no buckets on this computer: they need a processor with AMD-V, and if this is a virtual machine itself, its host has to allow machines within it")
	} else if err != nil {
		return err
	}
	return f.Close()
}

func (k *keeper) serve() error {
	if err := os.MkdirAll(k.folder, 0o700); err != nil {
		return err
	}
	// Whoever reaches the socket can do everything here.
	if err := os.Chmod(k.folder, 0o700); err != nil {
		return err
	}
	l, err := os.ReadDir(k.folder)
	if err != nil {
		return err
	}
	for _, e := range l {
		if !e.IsDir() || !goodName(e.Name()) {
			continue
		}
		b := &bucket{keep: k, folder: filepath.Join(k.folder, e.Name())}
		text, err := os.ReadFile(filepath.Join(b.folder, "bucket.json"))
		if err == nil {
			err = json.Unmarshal(text, &b.plan)
		}
		if err != nil || b.plan.Name != e.Name() {
			note("%s cannot be read and is left alone: %v", e.Name(), err)
			continue
		}
		k.all[b.plan.Name] = b
	}
	socket := filepath.Join(k.folder, bucketsSocket)
	os.Remove(socket)
	s, err := net.Listen("unix", socket)
	if err != nil {
		return err
	}
	note("%d buckets", len(k.all))
	term := make(chan os.Signal, 1)
	signal.Notify(term, syscall.SIGTERM, syscall.SIGINT)
	go func() {
		<-term
		var all sync.WaitGroup
		k.mu.Lock()
		for _, b := range k.all {
			all.Add(1)
			go func() { b.stop(); all.Done() }()
		}
		k.mu.Unlock()
		all.Wait()
		os.Exit(0)
	}()
	for {
		c, err := s.Accept()
		if errors.Is(err, net.ErrClosed) {
			return err
		} else if err != nil { // too many open files, for a moment
			time.Sleep(100 * time.Millisecond)
			continue
		}
		go k.answer(c)
	}
}

func note(f string, a ...any) {
	fmt.Printf("%s "+f+"\n", append([]any{time.Now().UTC().Format("2006-01-02 15:04:05")}, a...)...)
}

// ---- the command and its answers ----

// asked is what the command sends: its words, on one line. What it reads
// follows, if it has something to pass on; back come parts as in inside.go.
type asked struct {
	Args  []string `json:"args"`
	Input bool     `json:"input"`
}

func sbxMain(args []string) int {
	folder := cmp.Or(os.Getenv("BUCKETS_FOLDER"), bucketsFolder)
	c, err := net.Dial("unix", filepath.Join(folder, bucketsSocket))
	if err != nil {
		return complain("sbx: the service \"buckets\" does not answer: " + err.Error())
	}
	q := asked{Args: args}
	if len(args) > 0 && args[0] == "exec" {
		for _, a := range args[1:] {
			if !strings.HasPrefix(a, "-") {
				break
			}
			q.Input = q.Input || a == "-i" || a == "--interactive"
		}
	}
	b, _ := json.Marshal(q)
	if _, err := c.Write(append(b, '\n')); err != nil {
		return complain("sbx: " + err.Error())
	}
	if q.Input {
		go func() {
			io.Copy(c, os.Stdin)
			c.(*net.UnixConn).CloseWrite()
		}()
	}
	code, ended := 255, false
	err = eachPart(c, func(kind byte, b []byte) error {
		ended = ended || kind >= partEnd
		switch kind {
		case partOut:
			_, err := os.Stdout.Write(b)
			return err
		case partErr:
			_, err := os.Stderr.Write(b)
			return err
		case partEnd:
			if len(b) == 4 {
				code = int(binary.LittleEndian.Uint32(b))
			}
		case partBad:
			complain("sbx: " + string(b))
			code = 1
		}
		return nil
	})
	// A command that ends without having read all of its input is no broken line.
	if err != nil && !ended {
		return complain("sbx: " + err.Error())
	}
	if code == 255 {
		complain("sbx: it ended without a result")
	}
	return code
}

// answer does what one call of the command asks for.
func (k *keeper) answer(c net.Conn) {
	defer c.Close()
	r := bufio.NewReader(io.LimitReader(c, longestWords))
	text, err := r.ReadBytes('\n')
	var q asked
	if err != nil || json.Unmarshal(text, &q) != nil {
		return
	}
	p := &reply{w: c}
	if len(q.Args) > 0 && q.Args[0] == "exec" {
		// What came with the first line is the beginning of the input.
		early := make([]byte, r.Buffered())
		r.Read(early)
		err = k.exec(c, early, q, p)
	} else {
		var out string
		if out, err = k.do(q.Args); err == nil {
			p.put(partOut, []byte(out))
			p.put(partEnd, make([]byte, 4))
		}
	}
	if err != nil {
		p.put(partBad, []byte(err.Error()))
	}
}

func asJSON(v any) (string, error) {
	b, err := json.MarshalIndent(v, "", "  ")
	return string(b) + "\n", err
}

// options takes the options out of the words of a command. An unknown one is an
// error: a wall somebody asked for must not be missing without a word.
func options(args []string, known map[string]bool) (words []string, has map[string][]string, err error) {
	has = map[string][]string{}
	for len(args) > 0 {
		a := args[0]
		args = args[1:]
		if len(a) < 2 || a[0] != '-' {
			words = append(words, a)
			continue
		}
		name, value, given := strings.Cut(strings.TrimLeft(a, "-"), "=")
		takes, ok := known[name]
		switch {
		case !ok:
			return nil, nil, fmt.Errorf("unknown option %s", a)
		case !takes:
			value = "yes"
		case !given:
			if len(args) == 0 {
				return nil, nil, fmt.Errorf("%s needs a value", a)
			}
			value, args = args[0], args[1:]
		}
		has[name] = append(has[name], value)
	}
	return words, has, nil
}

func (k *keeper) do(args []string) (string, error) {
	word := func(i int) string {
		if i < len(args) {
			return args[i]
		}
		return ""
	}
	switch two := word(0) + " " + word(1); {
	case word(0) == "version":
		return "sbx version: " + sbxVersion + " (buckets of fridolin-os)\n", nil
	case word(0) == "diagnose":
		type check struct {
			Name   string `json:"name"`
			Status string `json:"status"`
		}
		machines := check{"Virtual machines", "pass"}
		if possible() != nil {
			machines.Status = "fail"
		}
		return asJSON(map[string]any{"checks": []check{{"Daemon", "pass"}, {"Authentication", "pass"}, machines}})
	case two == "settings ls":
		// These are ways out that ours does not have.
		var rows []map[string]any
		for _, n := range []string{"ssh.agentForwardingEnabled", "browser.enabled", "clipboard.imagePaste", "claude.chrome"} {
			rows = append(rows, map[string]any{"key": n, "value": false})
		}
		return asJSON(rows)
	case two == "mcp ls":
		return asJSON([]any{})
	case word(0) == "ls":
		return k.list(args[1:])
	case word(0) == "create":
		return k.create(args[1:])
	case word(0) == "stop":
		return k.each(args[1:], nil, func(b *bucket) error { return b.stop() })
	case word(0) == "rm":
		return k.each(args[1:], map[string]bool{"f": false, "force": false}, k.remove)
	case word(0) == "ports":
		return k.ports(args[1:])
	case two == "policy ls":
		if err := possible(); err != nil {
			return "", err
		}
		return k.rules()
	case two == "policy allow" && word(2) == "network":
		return k.allow(args[3:])
	case two == "policy rm" && word(2) == "network":
		return k.forbid(args[3:])
	case two == "secret ls":
		return k.secrets(args[2:])
	case two == "secret set-custom":
		return k.setSecret(args[2:])
	case two == "secret rm":
		return k.dropSecret(args[2:])
	}
	return "", fmt.Errorf("what is %q? There are: create, exec, stop, rm, ls, ports, policy ls|allow network|rm network, secret ls|set-custom|rm, version, diagnose", strings.Join(args, " "))
}

var nameOf = regexp.MustCompile(`^[a-z0-9][a-z0-9_.-]{0,99}$`)

func goodName(s string) bool { return nameOf.MatchString(s) && s != bucketsSocket }

func (k *keeper) find(name string) (*bucket, error) {
	k.mu.Lock()
	defer k.mu.Unlock()
	if b := k.all[name]; b != nil {
		return b, nil
	}
	return nil, fmt.Errorf("there is no %q", name)
}

// change changes the plan of a bucket, and keeps it.
func (b *bucket) change(do func(p *bucketPlan) error) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.gone {
		return errors.New("it is being removed")
	}
	p := b.plan
	p.Ports, p.Rules, p.Secrets = slices.Clone(p.Ports), slices.Clone(p.Rules), slices.Clone(p.Secrets)
	if err := do(&p); err != nil {
		return err
	}
	if err := b.save(p); err != nil {
		return err
	}
	b.plan = p
	if b.runs != nil {
		b.runs.proxy.follow(p)
	}
	return nil
}
func (b *bucket) save(p bucketPlan) error {
	text, err := json.MarshalIndent(p, "", "  ")
	if err != nil {
		return err
	}
	name := filepath.Join(b.folder, "bucket.json")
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

func (k *keeper) list(args []string) (string, error) {
	_, has, err := options(args, map[string]bool{"json": false})
	if err != nil {
		return "", err
	}
	type row struct {
		Name   string `json:"name"`
		Status string `json:"status"`
	}
	rows := []row{}
	k.mu.Lock()
	for _, n := range slices.Sorted(maps.Keys(k.all)) {
		b := k.all[n]
		b.mu.Lock()
		r := row{n, "stopped"}
		if b.runs != nil {
			r.Status = "running"
		}
		b.mu.Unlock()
		rows = append(rows, r)
	}
	k.mu.Unlock()
	if has["json"] != nil {
		return asJSON(rows)
	}
	var s strings.Builder
	for _, r := range rows {
		fmt.Fprintf(&s, "%-60s %s\n", r.Name, r.Status)
	}
	return s.String(), nil
}

func (k *keeper) create(args []string) (string, error) {
	if err := possible(); err != nil {
		return "", err
	}
	// The image is always the system's own, and nothing of this computer is in
	// there, so some of what can be asked for is so anyway.
	_, has, err := options(args, map[string]bool{"name": true, "memory": true, "m": true, "t": true, "template": true, "pull": true, "skills": true, "p": true, "publish": true})
	if err != nil {
		return "", err
	}
	last := func(names ...string) string {
		for _, n := range names {
			if l := has[n]; len(l) > 0 {
				return l[len(l)-1]
			}
		}
		return ""
	}
	p := bucketPlan{Name: last("name"), Memory: usualMemory}
	if !goodName(p.Name) {
		return "", fmt.Errorf("%q is no name for one: small letters, digits, - _ .", p.Name)
	}
	if s := last("skills"); s != "" && s != "off" {
		return "", errors.New("there are no shared skills here: --skills off")
	}
	if m := last("memory", "m"); m != "" {
		if p.Memory, err = megabytes(m); err != nil {
			return "", err
		}
	}
	for _, v := range append(has["p"], has["publish"]...) {
		n, err := strconv.Atoi(v)
		if err != nil || n < 1 || n > 65535 {
			return "", fmt.Errorf("%q is no port", v)
		}
		p.Ports = append(p.Ports, n)
	}
	b := &bucket{keep: k, folder: filepath.Join(k.folder, p.Name), plan: p}
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.all[p.Name] != nil {
		return "", fmt.Errorf("there is a %q already", p.Name)
	}
	if err := os.Mkdir(b.folder, 0o700); err != nil {
		return "", err
	}
	if err := b.disk(); err != nil {
		return "", err
	}
	if err := b.save(p); err != nil {
		return "", err
	}
	k.all[p.Name] = b
	note("%s is made", p.Name)
	return p.Name + "\n", nil
}
func (b *bucket) disk() error {
	f, err := os.OpenFile(filepath.Join(b.folder, "disk"), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	return errors.Join(f.Truncate(diskSize), f.Sync(), f.Close())
}
func megabytes(s string) (int, error) {
	by := 1
	num := strings.TrimRight(strings.ToLower(s), "bi")
	switch {
	case strings.HasSuffix(num, "g"):
		by = 1024
		num = num[:len(num)-1]
	case strings.HasSuffix(num, "m"):
		num = num[:len(num)-1]
	}
	n, err := strconv.Atoi(num)
	if err != nil || n <= 0 || n > 1<<20 {
		return 0, fmt.Errorf("%q is no size of a memory", s)
	}
	return max(n*by, leastMemory), nil
}

// each does something with all the named ones.
func (k *keeper) each(args []string, known map[string]bool, do func(*bucket) error) (string, error) {
	names, _, err := options(args, known)
	if err != nil {
		return "", err
	}
	if len(names) == 0 {
		return "", errors.New("which one?")
	}
	for _, n := range names {
		b, err := k.find(n)
		if err == nil {
			err = do(b)
		}
		if err != nil {
			return "", fmt.Errorf("%s: %w", n, err)
		}
	}
	return strings.Join(names, "\n") + "\n", nil
}
func (k *keeper) remove(b *bucket) error {
	b.mu.Lock()
	b.gone = true // so nobody starts it again
	b.mu.Unlock()
	if err := b.stop(); err != nil {
		return err
	}
	// Under another name first: half a bucket would be found at the next start.
	bin := filepath.Join(k.folder, ".removed-"+b.plan.Name)
	os.RemoveAll(bin)
	if err := os.Rename(b.folder, bin); err != nil {
		return err
	}
	k.mu.Lock()
	delete(k.all, b.plan.Name)
	k.mu.Unlock()
	note("%s is removed", b.plan.Name)
	return os.RemoveAll(bin)
}

func (k *keeper) ports(args []string) (string, error) {
	names, has, err := options(args, map[string]bool{"json": false, "publish": true})
	if err != nil || len(names) != 1 {
		return "", errors.Join(err, errors.New("ports NAME [--json] [--publish PORT]"))
	}
	b, err := k.find(names[0])
	if err != nil {
		return "", err
	}
	for _, v := range has["publish"] {
		n, err := strconv.Atoi(v)
		if err != nil || n < 1 || n > 65535 {
			return "", fmt.Errorf("%q is no port", v)
		}
		if err := b.change(func(p *bucketPlan) error {
			if !slices.Contains(p.Ports, n) {
				p.Ports = append(p.Ports, n)
			}
			if len(p.Ports) > mostPorts {
				return errors.New("too many ports")
			}
			return nil
		}); err != nil {
			return "", err
		}
	}
	type row struct {
		Inside  int    `json:"sandbox_port"`
		Outside int    `json:"host_port"`
		IP      string `json:"host_ip"`
		Kind    string `json:"protocol"`
	}
	rows := []row{}
	b.mu.Lock()
	if b.runs != nil {
		if err := b.runs.publish(b.plan.Ports); err != nil {
			b.mu.Unlock()
			return "", err
		}
		for _, n := range slices.Sorted(maps.Keys(b.runs.ports)) {
			rows = append(rows, row{n, b.runs.ports[n].Addr().(*net.TCPAddr).Port, "127.0.0.1", "tcp"})
		}
	}
	b.mu.Unlock()
	return asJSON(rows)
}

func newID() string {
	b := make([]byte, 12)
	rand.Read(b)
	return hex.EncodeToString(b)
}

func (k *keeper) rules() (string, error) {
	type row struct {
		ID        string   `json:"id"`
		Scope     string   `json:"scope"`
		Type      string   `json:"resource_type"`
		Decision  string   `json:"decision"`
		Status    string   `json:"status"`
		Resources []string `json:"resources"`
		Editable  bool     `json:"editable"`
	}
	rows := []row{{"deny-all", "global", "network", "deny", "active", []string{"**"}, false}}
	k.mu.Lock()
	defer k.mu.Unlock()
	for _, n := range slices.Sorted(maps.Keys(k.all)) {
		b := k.all[n]
		b.mu.Lock()
		for _, r := range b.plan.Rules {
			rows = append(rows, row{r.ID, "sandbox:" + n, "network", "allow", "active", []string{r.Host}, true})
		}
		b.mu.Unlock()
	}
	return asJSON(map[string]any{"rules": rows})
}
func (k *keeper) ofSandbox(args []string, known map[string]bool) ([]string, map[string][]string, *bucket, error) {
	known["sandbox"] = true
	words, has, err := options(args, known)
	if err != nil {
		return nil, nil, nil, err
	}
	if len(has["sandbox"]) != 1 {
		return nil, nil, nil, errors.New("only for one: --sandbox NAME. Nothing here holds for all of them")
	}
	b, err := k.find(has["sandbox"][0])
	return words, has, b, err
}
func (k *keeper) allow(args []string) (string, error) {
	words, _, b, err := k.ofSandbox(args, map[string]bool{})
	if err != nil {
		return "", err
	}
	if len(words) != 1 {
		return "", errors.New("policy allow network --sandbox NAME host:port,…")
	}
	return "", b.change(func(p *bucketPlan) error {
		for _, h := range strings.Split(words[0], ",") {
			h, err := goodRule(h)
			if err != nil {
				return err
			}
			if !slices.ContainsFunc(p.Rules, func(r rule) bool { return r.Host == h }) {
				p.Rules = append(p.Rules, rule{newID(), h})
			}
		}
		if len(p.Rules) > mostRules {
			return errors.New("too many rules")
		}
		return nil
	})
}
func (k *keeper) forbid(args []string) (string, error) {
	_, has, b, err := k.ofSandbox(args, map[string]bool{"id": true, "force": false, "f": false})
	if err != nil {
		return "", err
	}
	return "", b.change(func(p *bucketPlan) error {
		for _, id := range has["id"] {
			n := len(p.Rules)
			p.Rules = slices.DeleteFunc(p.Rules, func(r rule) bool { return r.ID == id })
			if len(p.Rules) == n {
				return fmt.Errorf("there is no rule %q", id)
			}
		}
		return nil
	})
}

func (k *keeper) secrets(args []string) (string, error) {
	_, has, err := options(args, map[string]bool{"g": false, "global": false, "json": false, "sandbox": true})
	if err != nil {
		return "", err
	}
	type row struct {
		Targets     []string `json:"targets"`
		Placeholder string   `json:"placeholder"`
	}
	rows := []row{}
	if l := has["sandbox"]; len(l) > 0 {
		b, err := k.find(l[0])
		if err != nil {
			return "", err
		}
		b.mu.Lock()
		for _, s := range b.plan.Secrets {
			rows = append(rows, row{s.Hosts, s.Placeholder})
		}
		b.mu.Unlock()
	}
	return asJSON(map[string]any{"secrets": []any{}, "custom_secrets": rows})
}
func (k *keeper) setSecret(args []string) (string, error) {
	_, has, b, err := k.ofSandbox(args, map[string]bool{"host": true, "placeholder": true, "command": true})
	if err != nil {
		return "", err
	}
	s := secret{}
	if len(has["placeholder"]) != 1 || len(has["command"]) != 1 || len(has["host"]) == 0 {
		return "", errors.New("secret set-custom --sandbox NAME --host HOST… --placeholder TEXT --command COMMAND")
	}
	s.Placeholder, s.Command = has["placeholder"][0], has["command"][0]
	if len(s.Placeholder) < 8 || strings.ContainsAny(s.Placeholder, " \t\r\n") {
		return "", errors.New("the placeholder is too short to be found, or has spaces")
	}
	for _, h := range has["host"] {
		h, err := goodRule(h)
		if err != nil {
			return "", err
		}
		s.Hosts = append(s.Hosts, strings.TrimSuffix(h, ":443"))
	}
	return "", b.change(func(p *bucketPlan) error {
		p.Secrets = slices.DeleteFunc(p.Secrets, func(o secret) bool { return o.Placeholder == s.Placeholder })
		p.Secrets = append(p.Secrets, s)
		if len(p.Secrets) > mostSecrets {
			return errors.New("too many secrets")
		}
		return nil
	})
}
func (k *keeper) dropSecret(args []string) (string, error) {
	_, has, b, err := k.ofSandbox(args, map[string]bool{"placeholder": true, "f": false, "force": false})
	if err != nil {
		return "", err
	}
	return "", b.change(func(p *bucketPlan) error {
		n := len(p.Secrets)
		p.Secrets = slices.DeleteFunc(p.Secrets, func(o secret) bool { return slices.Contains(has["placeholder"], o.Placeholder) })
		if len(p.Secrets) == n {
			return errors.New("there is no such secret")
		}
		return nil
	})
}

// ---- the machine ----

// start has the bucket's machine run.
// use wakes the bucket if it sleeps, and keeps it awake until `done`.
func (b *bucket) use() (r *running, done func(), err error) {
	b.turn.Lock()
	defer b.turn.Unlock()
	if r, err = b.start(); err != nil {
		return nil, nil, err
	}
	return r, r.use(), nil
}

// use counts somebody who needs the machine. After the last one it is switched
// off, as Docker's sandboxes are: FrIDE puts a bucket to sleep by ending what it
// runs in there, and says no more. What is on the bucket's disk stays.
func (r *running) use() (done func()) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.users++
	if r.rest != nil {
		r.rest.Stop()
	}
	return sync.OnceFunc(func() {
		r.mu.Lock()
		defer r.mu.Unlock()
		if r.users--; r.users == 0 {
			r.rest = time.AfterFunc(r.b.keep.idle, func() { r.b.sleep(r) })
		}
	})
}
func (b *bucket) sleep(r *running) {
	b.turn.Lock()
	defer b.turn.Unlock()
	r.mu.Lock()
	users := r.users
	r.mu.Unlock()
	b.mu.Lock()
	same := b.runs == r
	b.mu.Unlock()
	if same && users == 0 {
		note("%s has nothing to do", b.plan.Name)
		b.off()
	}
}

// start: with the turn held.
func (b *bucket) start() (*running, error) {
	b.mu.Lock()
	r, gone, p := b.runs, b.gone, b.plan
	b.mu.Unlock()
	if gone {
		return nil, errors.New("it is being removed")
	}
	if r != nil {
		return r, nil
	}
	began := time.Now()
	px, err := newProxy(p)
	if err != nil {
		return nil, err
	}
	fd, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM|syscall.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	theirs := os.NewFile(uintptr(fd[1]), "line")
	defer theirs.Close()
	ours, err := lineOf(fd[0])
	if err != nil {
		return nil, err
	}
	log, err := openLogAt(filepath.Join(b.folder, "log"))
	if err != nil {
		ours.Close()
		return nil, err
	}
	me, err := os.Executable()
	if err != nil {
		ours.Close()
		return nil, err
	}
	c := exec.Command(me, "-bound", "-memory", strconv.Itoa(p.Memory), "-cpus", strconv.Itoa(min(runtime.NumCPU(), 32)),
		"-disk", filepath.Join(b.folder, "disk"), "-wire", "3", "-line", "init=/sbin/init args=bucket")
	c.Args[0] = "machine"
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
		return nil, err
	}
	r = &running{b: b, proc: c.Process, proxy: px, ports: map[int]net.Listener{}, ended: make(chan struct{})}
	r.line = newMux(ours, true, mostStreams, func(s *stream, text []byte) {
		defer s.Close()
		var w wish
		if json.Unmarshal(text, &w) == nil && w.Do == "proxy" {
			px.serve(s)
		}
	})
	last := &lastLines{}
	go func() {
		log.copy(io.TeeReader(said, last))
		err := c.Wait()
		log.Close()
		r.result = cmp.Or(last.text(), fmt.Sprint(err))
		b.mu.Lock()
		if b.runs == r {
			b.runs = nil
		}
		for _, l := range r.ports {
			l.Close()
		}
		b.mu.Unlock()
		px.follow(bucketPlan{})
		r.line.end(errLine)
		note("%s is off (%v)", p.Name, err)
		close(r.ended)
	}()
	go func() { // a machine that breaks the rules of the line has lost it
		<-r.line.over
		select {
		case <-r.ended:
		case <-time.After(time.Second):
			note("%s is switched off: %v", p.Name, r.line.why())
			c.Process.Kill()
		}
	}()
	fail := func(err error) (*running, error) {
		c.Process.Kill()
		<-r.ended
		return nil, err
	}
	ready := make(chan error, 1)
	go func() {
		ready <- r.request(wish{Do: "begin", Name: "bucket", CA: px.certificate(), Now: time.Now().UnixNano()})
	}()
	select {
	case err := <-ready:
		if err != nil {
			<-time.After(100 * time.Millisecond) // for its last words
			c.Process.Kill()
			<-r.ended
			return nil, fmt.Errorf("the machine did not start: %s", r.result)
		}
	case <-time.After(startWithin):
		return fail(errors.New("the machine does not come up"))
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if err := r.publish(b.plan.Ports); err != nil {
		go fail(err)
		return nil, err
	}
	px.follow(b.plan)
	b.runs = r
	go r.keepTime()
	note("%s is on after %d ms", p.Name, time.Since(began).Milliseconds())
	return r, nil
}

// request says something and waits for "ok".
func (r *running) request(w wish) error {
	b, _ := json.Marshal(w)
	s, err := r.line.open(b)
	if err != nil {
		return err
	}
	defer s.Close()
	var ok [2]byte
	if _, err := io.ReadFull(s, ok[:]); err != nil {
		return err
	}
	return nil
}
func (r *running) keepTime() {
	for t := time.NewTicker(time.Minute); ; {
		select {
		case <-r.ended:
			t.Stop()
			return
		case <-t.C:
			b, _ := json.Marshal(wish{Do: "time", Now: time.Now().UnixNano()})
			if s, err := r.line.open(b); err == nil {
				io.Copy(io.Discard, s)
				s.Close()
			}
		}
	}
}

// publish shows ports of the machine on this computer, and only to it. With
// b.mu held.
func (r *running) publish(ports []int) error {
	for _, n := range ports {
		if r.ports[n] != nil {
			continue
		}
		l, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			return err
		}
		r.ports[n] = l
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
					defer r.use()()
					b, _ := json.Marshal(wish{Do: "connect", Port: n})
					s, err := r.line.open(b)
					if err != nil {
						c.Close()
						return
					}
					splice(c, s)
				}()
			}
		}()
	}
	return nil
}

func (b *bucket) stop() error {
	b.turn.Lock()
	defer b.turn.Unlock()
	return b.off()
}
func (b *bucket) off() error {
	b.mu.Lock()
	r := b.runs
	b.mu.Unlock()
	if r == nil {
		return nil
	}
	text, _ := json.Marshal(wish{Do: "off"})
	go r.line.open(text) // it may be deaf
	select {
	case <-r.ended:
	case <-time.After(endWithin):
		note("%s does not switch itself off", b.plan.Name)
		r.proc.Kill()
		<-r.ended
	}
	return nil
}

// exec runs something in a bucket, which is switched on if it is not.
func (k *keeper) exec(c net.Conn, early []byte, q asked, p *reply) error {
	args := q.Args[1:]
	w := wish{Do: "exec", Input: q.Input}
	for len(args) > 0 && strings.HasPrefix(args[0], "-") {
		a := args[0]
		args = args[1:]
		name, value, given := strings.Cut(strings.TrimLeft(a, "-"), "=")
		switch name {
		case "i", "interactive":
			continue
		case "e", "env", "u", "user", "w", "workdir":
			if !given {
				if len(args) == 0 {
					return fmt.Errorf("%s needs a value", a)
				}
				value, args = args[0], args[1:]
			}
		default:
			return fmt.Errorf("unknown option %s", a)
		}
		switch name[0] {
		case 'e':
			w.Env = append(w.Env, value)
		case 'u':
			w.User = value
		case 'w':
			w.Dir = value
		}
	}
	if len(args) < 2 {
		return errors.New("exec [-i] NAME COMMAND…")
	}
	w.Args = args[1:]
	b, err := k.find(args[0])
	if err != nil {
		return err
	}
	r, done, err := b.use()
	if err != nil {
		return err
	}
	defer done()
	text, _ := json.Marshal(w)
	s, err := r.line.open(text)
	if err != nil {
		return err
	}
	defer s.Close()
	go func() {
		if q.Input {
			if _, err := s.Write(early); err == nil {
				io.Copy(s, c)
			}
		}
		s.CloseWrite()
	}()
	// Each part is looked at: what comes from in there may be anything.
	ended := false
	err = eachPart(s, func(kind byte, b []byte) error {
		if kind < partOut || kind > partBad || ended {
			return errors.New("the bucket talks nonsense")
		}
		ended = kind >= partEnd
		return p.put(kind, b)
	})
	if err == nil && !ended {
		err = errors.New("the bucket was switched off")
	}
	return err
}

// lastLines remembers the end of what a machine said.
type lastLines struct {
	mu sync.Mutex
	b  []byte
}

func (l *lastLines) Write(p []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.b = append(l.b, p...)
	if n := len(l.b) - 2000; n > 0 {
		l.b = l.b[n:]
	}
	return len(p), nil
}
func (l *lastLines) text() string {
	l.mu.Lock()
	defer l.mu.Unlock()
	s := strings.Split(strings.TrimSpace(string(l.b)), "\n")
	return strings.TrimSpace(s[len(s)-1])
}

func lineOf(fd int) (io.ReadWriteCloser, error) {
	f := os.NewFile(uintptr(fd), "line")
	defer f.Close()
	return net.FileConn(f)
}
