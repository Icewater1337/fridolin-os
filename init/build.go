package main

import (
	"archive/tar"
	"bufio"
	"bytes"
	"compress/bzip2"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	slashed "path"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"time"
)

// "docker build" and "containers build": an image by the steps of a Dockerfile
// (docs/CONTAINERS.md). This runs as whoever asks, and has the service do everything that
// touches images: a step that runs a program is a container whose changes are kept, one
// that copies is an archive that becomes a layer. Each step has a number made of all
// that it depends on, so one that was done before is not done again.

type buildOptions struct {
	folder, file     string
	names, labels    []string
	args             map[string]string
	target, network  string
	fresh, pull      bool
	quiet            bool
	idFile           string
	secrets, ignored []string
	extra            map[string]string // further places to copy from: name=folder or image
}

func buildMain(words []string) int {
	o := buildOptions{args: map[string]string{}, extra: map[string]string{}}
	f := newFlags("build")
	f.list("t tag", &o.names)
	f.text("f file", &o.file)
	f.each("build-arg", func(v string) {
		k, v, has := strings.Cut(v, "=")
		if !has {
			if v, has = os.LookupEnv(k); !has {
				return
			}
		}
		o.args[k] = v
	})
	f.each("build-context", func(v string) { k, v, _ := strings.Cut(v, "="); o.extra[k] = v })
	f.list("label", &o.labels)
	f.list("secret", &o.secrets)
	f.text("target", &o.target)
	f.text("network", &o.network)
	f.text("iidfile", &o.idFile)
	f.flag("no-cache", &o.fresh)
	f.flag("pull", &o.pull)
	f.flag("q quiet", &o.quiet)
	// Things that make no difference here.
	var platform, output string
	var load, push bool
	f.text("platform", &platform)
	f.flag("load", &load)
	f.flag("push", &push)
	f.text("o output", &output)
	for _, n := range []string{"progress", "cache-from", "cache-to", "builder", "m memory", "shm-size", "cpuset-cpus", "cpu-shares", "ulimit", "add-host", "provenance", "sbom", "attest", "annotation", "metadata-file", "no-cache-filter", "allow", "ssh"} {
		f.list(n, &o.ignored)
	}
	for _, n := range []string{"rm", "force-rm", "compress", "squash", "D debug"} {
		f.flag(n, new(bool))
	}
	rest, err := f.parse(words, false)
	switch {
	case err != nil:
	case len(rest) != 1:
		err = errors.New("\"build\" needs one folder with what the image is made of")
	case platform != "" && platform != "linux/"+runtime.GOARCH && platform != "linux":
		err = fmt.Errorf("images can only be built for this kind of processor (linux/%s), not for %s", runtime.GOARCH, platform)
	case push || output != "" && output != "type=docker" && output != "type=image":
		err = errors.New("what is built stays here: --push and --output do not exist")
	default:
		o.folder = rest[0]
		_, err = build(o, os.Stderr)
	}
	if err != nil {
		return complain("ERROR: " + err.Error())
	}
	return 0
}

// build makes the image and says its number.
func build(o buildOptions, tell io.Writer) (string, error) {
	if o.quiet {
		tell = io.Discard
	}
	b := &builder{buildOptions: o, tell: tell}
	if strings.Contains(o.folder, "://") || strings.HasPrefix(o.folder, "git@") {
		return "", errors.New("only a folder can be built, not an address: fetch it first")
	}
	var text []byte
	var err error
	switch {
	case o.folder == "-" || o.file == "-":
		if text, err = io.ReadAll(os.Stdin); err == nil && o.folder == "-" {
			b.folder = ""
			if bytes.HasPrefix(text, []byte{0x1f, 0x8b}) || len(text) > 262 && string(text[257:262]) == "ustar" {
				err = errors.New("an archive as the folder is not possible here: unpack it first")
			}
		}
	default:
		if o.file == "" {
			o.file = filepath.Join(o.folder, "Dockerfile")
			if _, e := os.Stat(o.file); e != nil {
				if f := filepath.Join(o.folder, "Containerfile"); exists(f) {
					o.file = f
				}
			}
		}
		text, err = os.ReadFile(o.file)
	}
	if err != nil {
		return "", err
	}
	if b.folder != "" {
		if s, err := os.Stat(b.folder); err != nil {
			return "", err
		} else if !s.IsDir() {
			return "", fmt.Errorf("%s is no folder", b.folder)
		}
		if b.hidden, err = ignoreFile(b.folder, o.file); err != nil {
			return "", err
		}
	}
	if b.stages, b.first, err = readDockerfile(string(text)); err != nil {
		return "", err
	}
	id, err := b.run()
	b.tidy()
	if err != nil {
		return "", err
	}
	if o.idFile != "" {
		err = os.WriteFile(o.idFile, []byte("sha256:"+id), 0o644)
	}
	if o.quiet {
		fmt.Println("sha256:" + id)
	}
	return id, err
}

func exists(f string) bool { _, err := os.Stat(f); return err == nil }

// ---- reading a Dockerfile ----

type instruction struct {
	line  int
	name  string   // in capitals
	flags []string // --from=x, without the dashes
	rest  string
	docs  []heredoc
}
type heredoc struct {
	name, text string
	plain      bool // nothing in it is replaced
}
type stage struct {
	name, base string
	steps      []instruction
	line       int
}

var (
	directive = regexp.MustCompile(`^#\s*([a-zA-Z]+)\s*=\s*(.+?)\s*$`)
	hereRule  = regexp.MustCompile(`<<(-?)(["']?)([a-zA-Z_][a-zA-Z0-9_.]*)(["']?)`)
)

// readDockerfile takes it apart: its stages, and the ARGs before the first one.
func readDockerfile(text string) (stages []*stage, first []instruction, err error) {
	lines := strings.Split(strings.ReplaceAll(strings.TrimPrefix(text, "\ufeff"), "\r\n", "\n"), "\n")
	escape := "\\"
	at := 0
	for ; at < len(lines); at++ {
		m := directive.FindStringSubmatch(strings.TrimSpace(lines[at]))
		if m == nil {
			break
		}
		if strings.EqualFold(m[1], "escape") {
			escape = m[2]
		}
	}
	for at < len(lines) {
		l := strings.TrimSpace(lines[at])
		start := at + 1
		at++
		if l == "" || l[0] == '#' {
			continue
		}
		l = strings.TrimLeft(lines[start-1], " \t")
		for {
			t := strings.TrimRight(l, " \t")
			if !strings.HasSuffix(t, escape) {
				break
			}
			l = strings.TrimSuffix(t, escape)
			// Comments and empty lines in between do not end it.
			for at < len(lines) && (strings.TrimSpace(lines[at]) == "" || strings.HasPrefix(strings.TrimSpace(lines[at]), "#")) {
				at++
			}
			if at >= len(lines) {
				break
			}
			l += lines[at]
			at++
		}
		name, rest, _ := strings.Cut(strings.TrimSpace(strings.ReplaceAll(l, "\t", " ")), " ")
		if strings.ContainsRune(l, '\t') { // only the one after the name was meant
			rest = strings.TrimLeft(strings.TrimSpace(l)[len(name):], " \t")
		}
		i := instruction{line: start, name: strings.ToUpper(name), rest: strings.TrimSpace(rest)}
		for strings.HasPrefix(i.rest, "--") {
			f, more, _ := strings.Cut(i.rest, " ")
			i.flags = append(i.flags, f[2:])
			i.rest = strings.TrimSpace(more)
		}
		if i.name == "RUN" || i.name == "COPY" || i.name == "ADD" {
			for _, m := range hereRule.FindAllStringSubmatchIndex(i.rest, -1) {
				if m[0] > 0 && i.rest[m[0]-1] == '<' || i.rest[m[4]:m[5]] != i.rest[m[8]:m[9]] { // <<< is something else
					continue
				}
				d := heredoc{name: i.rest[m[6]:m[7]], plain: m[4] != m[5]}
				tabs := m[2] != m[3]
				var b strings.Builder
				for done := false; !done; at++ {
					if at >= len(lines) {
						return nil, nil, fmt.Errorf("line %d: the text until %s has no end", start, d.name)
					}
					t := lines[at]
					if tabs {
						t = strings.TrimLeft(t, "\t")
					}
					if done = t == d.name; !done {
						b.WriteString(t + "\n")
					}
				}
				d.text = b.String()
				i.docs = append(i.docs, d)
			}
		}
		switch i.name {
		case "FROM":
			w := strings.Fields(i.rest)
			s := &stage{line: start}
			switch {
			case len(w) == 1:
			case len(w) == 3 && strings.EqualFold(w[1], "as"):
				s.name = strings.ToLower(w[2])
			default:
				return nil, nil, fmt.Errorf("line %d: FROM needs an image, and maybe \"AS name\"", start)
			}
			s.base = w[0]
			stages = append(stages, s)
		case "ARG", "RUN", "COPY", "ADD", "WORKDIR", "USER", "ENV", "LABEL", "CMD", "ENTRYPOINT", "EXPOSE", "VOLUME", "SHELL", "STOPSIGNAL", "HEALTHCHECK", "ONBUILD", "MAINTAINER":
			if i.rest == "" {
				return nil, nil, fmt.Errorf("line %d: %s needs something to go with it", start, i.name)
			}
			if len(stages) > 0 {
				s := stages[len(stages)-1]
				s.steps = append(s.steps, i)
			} else if i.name == "ARG" {
				first = append(first, i)
			} else {
				return nil, nil, fmt.Errorf("line %d: %s comes before the first FROM", start, i.name)
			}
		default:
			return nil, nil, fmt.Errorf("line %d: unknown instruction: %s", start, name)
		}
	}
	if len(stages) == 0 {
		return nil, nil, errors.New("the Dockerfile has no FROM")
	}
	return stages, first, nil
}

// expand puts in what variables stand for, and takes quotes and backslashes away, as the
// shell does. With "split" it makes words of it. keep: quotes stay, for a shell to see.
func expand(s string, vars func(string) (string, bool), split bool) ([]string, error) {
	var out []string
	var w strings.Builder
	in := false
	one := false // quoted with '
	two := false
	for i := 0; i < len(s); i++ {
		c := s[i]
		switch {
		case one:
			if c == '\'' {
				one = false
			} else {
				w.WriteByte(c)
			}
		case c == '\'' && !two:
			one, in = true, true
		case c == '"':
			two, in = !two, true
		case c == '\\' && i+1 < len(s):
			if n := s[i+1]; two && n != '"' && n != '\\' && n != '$' && n != '`' {
				w.WriteByte(c)
			} else {
				w.WriteByte(n)
				i++
			}
			in = true
		case c == '$':
			v, n, err := variable(s[i:], vars)
			if err != nil {
				return nil, err
			}
			if split && !two {
				// What it stands for may be several words.
				parts := strings.Fields(v)
				if len(parts) > 0 && (v[0] == ' ' || v[0] == '\t') && in {
					out = append(out, w.String())
					w.Reset()
				}
				for k, p := range parts {
					if k > 0 {
						out = append(out, w.String())
						w.Reset()
					}
					w.WriteString(p)
					in = true
				}
			} else {
				w.WriteString(v)
				in = true
			}
			i += n - 1
		case split && !two && (c == ' ' || c == '\t'):
			if in {
				out = append(out, w.String())
				w.Reset()
			}
			in = false
		default:
			w.WriteByte(c)
			in = true
		}
	}
	if one || two {
		return nil, fmt.Errorf("a quote has no end: %s", s)
	}
	if in || !split {
		out = append(out, w.String())
	}
	return out, nil
}

// variable reads $NAME or ${NAME...} at the beginning of s: what it stands for, and how
// long it was.
func variable(s string, vars func(string) (string, bool)) (string, int, error) {
	isName := func(c byte, first bool) bool {
		return c == '_' || c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || !first && c >= '0' && c <= '9'
	}
	if len(s) < 2 {
		return s, len(s), nil
	}
	if s[1] != '{' {
		n := 1
		for n < len(s) && isName(s[n], n == 1) {
			n++
		}
		if n == 1 {
			return "$", 1, nil
		}
		v, _ := vars(s[1:n])
		return v, n, nil
	}
	n, depth := 2, 1
	for ; n < len(s) && depth > 0; n++ {
		if s[n] == '{' {
			depth++
		} else if s[n] == '}' {
			depth--
		}
	}
	if depth > 0 {
		return "", 0, fmt.Errorf("a \"${\" has no end: %s", s)
	}
	inner := s[2 : n-1]
	k := 0
	for k < len(inner) && isName(inner[k], k == 0) {
		k++
	}
	name, how := inner[:k], inner[k:]
	v, set := vars(name)
	if name == "" {
		return "", 0, fmt.Errorf("this is no name of a variable: ${%s}", inner)
	}
	if how == "" {
		return v, n, nil
	}
	empty := strings.HasPrefix(how, ":")
	how = strings.TrimPrefix(how, ":")
	if how == "" {
		return "", 0, fmt.Errorf("this is not understood: ${%s}", inner)
	}
	there := set && !(empty && v == "")
	more := func() (string, error) {
		l, err := expand(how[1:], vars, false)
		if err != nil {
			return "", err
		}
		return l[0], nil
	}
	switch {
	case how[0] == '-':
		if there {
			return v, n, nil
		}
		v, err := more()
		return v, n, err
	case how[0] == '+':
		if !there {
			return "", n, nil
		}
		v, err := more()
		return v, n, err
	case how[0] == '?':
		if there {
			return v, n, nil
		}
		why, err := more()
		if why == "" {
			why = "is not set"
		}
		return "", 0, errors.Join(err, fmt.Errorf("the variable %s: %s", name, why))
	case !empty && (how[0] == '#' || how[0] == '%'):
		pattern, err := more()
		if err != nil {
			return "", 0, err
		}
		long := strings.HasPrefix(pattern, how[:1])
		return cutPattern(v, strings.TrimPrefix(pattern, how[:1]), how[0] == '#', long), n, nil
	case !empty && how[0] == '/':
		all := strings.HasPrefix(how, "//")
		old, now, _ := strings.Cut(strings.TrimLeft(how, "/"), "/")
		if all {
			return strings.ReplaceAll(v, old, now), n, nil
		}
		return strings.Replace(v, old, now, 1), n, nil
	}
	return "", 0, fmt.Errorf("this is not understood: ${%s}", inner)
}

// cutPattern takes the shortest or longest part that fits off one end.
func cutPattern(v, pattern string, front, long bool) string {
	best := v
	for i := 0; i <= len(v); i++ {
		part, rest := v[:i], v[i:]
		if !front {
			part, rest = v[len(v)-i:], v[:len(v)-i]
		}
		if ok, _ := slashed.Match(pattern, strings.ReplaceAll(part, "/", "\x01")); ok {
			best = rest
			if !long {
				break
			}
		}
	}
	return best
}

// asList reads ["a", "b"], if it is that.
func asList(s string) ([]string, bool) {
	var l []string
	if !strings.HasPrefix(s, "[") || json.Unmarshal([]byte(s), &l) != nil {
		return nil, false
	}
	return l, true
}

// ---- doing it ----

type builder struct {
	buildOptions
	tell   io.Writer
	hidden *ignoring
	stages []*stage
	first  []instruction
	global map[string]string // ARGs before the first FROM
	done   map[int]*made
	pulled map[string]*ourImage
	step   int
	all    int
	temp   string // a folder for what is only needed now
	mounts int
}

// made is how far a stage is.
type made struct {
	id     string // of the image or step so far
	key    string // what it depends on
	image  ourImage
	shell  []string
	args   map[string]string // ARGs, as far as they were named
	empty  bool              // it began with nothing
	onward []string          // ONBUILD
}

func (b *builder) platform(name string) (string, bool) {
	switch name {
	case "TARGETPLATFORM", "BUILDPLATFORM":
		return "linux/" + runtime.GOARCH, true
	case "TARGETOS", "BUILDOS":
		return "linux", true
	case "TARGETARCH", "BUILDARCH":
		return runtime.GOARCH, true
	case "TARGETVARIANT", "BUILDVARIANT":
		return "", true
	case "TARGETSTAGE":
		return b.target, true
	}
	return "", false
}

func (b *builder) run() (string, error) {
	b.done, b.pulled, b.global = map[int]*made{}, map[string]*ourImage{}, map[string]string{}
	before := func(n string) (string, bool) {
		if v, ok := b.global[n]; ok {
			return v, true
		}
		return b.platform(n)
	}
	for _, i := range b.first {
		if err := b.arg(i, b.global, before, nil); err != nil {
			return "", fmt.Errorf("line %d: %w", i.line, err)
		}
	}
	for _, s := range b.stages {
		l, err := expand(s.base, before, false)
		if err != nil {
			return "", fmt.Errorf("line %d: %w", s.line, err)
		}
		if s.base = l[0]; s.base == "" {
			return "", fmt.Errorf("line %d: FROM what? The name is empty", s.line)
		}
	}
	last := len(b.stages) - 1
	if b.target != "" {
		if last = b.stage(b.target, len(b.stages)); last < 0 {
			return "", fmt.Errorf("target stage %q could not be found", b.target)
		}
	}
	need := map[int]bool{}
	b.needs(last, need)
	for k := range need {
		b.all += 1 + len(b.stages[k].steps)
	}
	var m *made
	for k := range b.stages {
		if !need[k] {
			continue
		}
		var err error
		if m, err = b.make(k); err != nil {
			return "", err
		}
		b.done[k] = m
	}
	for _, l := range b.labels {
		setPair(&m.image.Labels, l)
	}
	m.image.Names = b.names
	text, _ := json.Marshal([]any{m.key, m.image.Env, m.image.Entrypoint, m.image.Cmd, m.image.Dir, m.image.User, m.image.Stop, m.image.Volumes, m.image.Ports, m.image.Labels, m.image.Health})
	id, err := b.have(making{Key: sum(string(text)), From: m.id, Image: m.image}, nil)
	if err != nil {
		return "", err
	}
	fmt.Fprintln(b.tell, "Successfully built", id[:12])
	for _, n := range b.names {
		fmt.Fprintln(b.tell, "Successfully tagged", n)
	}
	return id, nil
}

// stage finds one by its name or number, among the first ones.
func (b *builder) stage(name string, before int) int {
	for k := before - 1; k >= 0; k-- {
		if b.stages[k].name != "" && b.stages[k].name == strings.ToLower(name) {
			return k
		}
	}
	if n, err := strconv.Atoi(name); err == nil && n >= 0 && n < before {
		return n
	}
	return -1
}

// needs finds out which stages are of use for this one. The others are left out.
func (b *builder) needs(k int, all map[int]bool) {
	if all[k] {
		return
	}
	all[k] = true
	if f := b.stage(b.stages[k].base, k); f >= 0 {
		b.needs(f, all)
	}
	for _, i := range b.stages[k].steps {
		for _, f := range i.flags {
			from := ""
			if v, ok := strings.CutPrefix(f, "from="); ok {
				from = v
			} else if v, ok := strings.CutPrefix(f, "mount="); ok {
				from = commaParts(v)["from"]
			}
			if n := b.stage(from, k); from != "" && n >= 0 {
				b.needs(n, all)
			}
		}
	}
}

func commaParts(s string) map[string]string {
	m := map[string]string{}
	for _, p := range strings.Split(s, ",") {
		k, v, has := strings.Cut(p, "=")
		if !has {
			v = "true"
		}
		m[strings.ToLower(k)] = strings.Trim(v, `"'`)
	}
	return m
}

func sum(s ...string) string {
	h := sha256.New()
	for _, x := range s {
		fmt.Fprintf(h, "%d:%s", len(x), x)
	}
	return hex.EncodeToString(h.Sum(nil))
}

// have makes an image or a step, or finds that it is there already. The archive of its
// files is only written if somebody needs it.
func (b *builder) have(w making, files func(io.Writer) error) (string, error) {
	if w.Step && !b.fresh {
		if i, err := b.known(w.Key); err == nil && i.ID == w.Key {
			fmt.Fprintln(b.tell, " ---> Using cache")
			return w.Key, nil
		}
	}
	if b.fresh && w.Step {
		w.Key = sum(w.Key, strconv.FormatInt(time.Now().UnixNano(), 36))
	}
	text, err := json.Marshal(w)
	if err != nil {
		return "", err
	}
	c := containersCmd("image", "make", string(text))
	var bad strings.Builder
	c.Stderr = &bad
	if files != nil {
		r, p, err := os.Pipe()
		if err != nil {
			return "", err
		}
		defer r.Close()
		c.Stdin = r
		wrote := make(chan error, 1)
		go func() {
			b := bufio.NewWriterSize(p, 1<<20)
			err := files(b)
			if err == nil {
				err = b.Flush()
			}
			if err != nil {
				c.Process.Kill() // half an archive must not become a layer
			}
			p.Close()
			wrote <- err
		}()
		err = c.Start()
		if err != nil {
			p.Close()
			return "", err
		}
		r.Close()
		ended := c.Wait()
		if err := <-wrote; err != nil && !errors.Is(err, os.ErrClosed) && !strings.Contains(err.Error(), "broken pipe") {
			return "", err
		}
		if ended != nil {
			return "", said(ended, bad.String())
		}
		return w.Key, nil
	}
	if err := c.Run(); err != nil {
		return "", said(err, bad.String())
	}
	return w.Key, nil
}

func (b *builder) known(name string) (*ourImage, error) {
	out, err := containersOut("image", "show", name)
	if err != nil {
		return nil, err
	}
	i := &ourImage{}
	return i, json.Unmarshal([]byte(out), i)
}

// image is one from outside, which is fetched if it is not here.
func (b *builder) image(name string) (*ourImage, error) {
	if i := b.pulled[name]; i != nil {
		return i, nil
	}
	i, err := b.known(name)
	if err != nil || b.pull {
		c := containersCmd("pull", name)
		c.Stdout, c.Stderr = b.tell, b.tell
		if b.quiet {
			c.Stderr = os.Stderr
		}
		if err := c.Run(); err != nil {
			return nil, fmt.Errorf("the image %s could not be fetched", name)
		}
		if i, err = b.known(name); err != nil {
			return nil, err
		}
	}
	b.pulled[name] = i
	return i, nil
}

func (b *builder) say(i instruction) {
	b.step++
	t := i.name
	for _, f := range i.flags {
		t += " --" + f
	}
	t += " " + i.rest
	if len(t) > 150 {
		t = t[:150] + "..."
	}
	fmt.Fprintf(b.tell, "Step %d/%d : %s\n", b.step, b.all, strings.ReplaceAll(t, "\n", " "))
}

func (b *builder) make(k int) (*made, error) {
	s := b.stages[k]
	from := s.base
	b.say(instruction{name: "FROM", rest: from + map[bool]string{true: " AS " + s.name}[s.name != ""]})
	m := &made{args: map[string]string{}, shell: []string{"/bin/sh", "-c"}}
	if n := b.stage(from, k); n >= 0 {
		o := b.done[n]
		m.id, m.key, m.image, m.shell, m.empty = o.id, o.key, o.image, slices.Clone(o.shell), o.empty
		for _, l := range []*[]string{&m.image.Env, &m.image.Entrypoint, &m.image.Cmd, &m.image.Volumes, &m.image.Ports, &m.image.Labels} {
			*l = slices.Clone(*l)
		}
	} else if from == "scratch" {
		m.key, m.empty = sum("scratch"), true
	} else {
		i, err := b.image(from)
		if err != nil {
			return nil, fmt.Errorf("line %d: %w", s.line, err)
		}
		m.id, m.key, m.image = i.ID, i.ID, *i
	}
	m.image.Names, m.image.Created = nil, ""
	for _, i := range s.steps {
		b.say(i)
		if err := b.do(m, i, k); err != nil {
			return nil, fmt.Errorf("line %d: %s: %w", i.line, i.name, err)
		}
	}
	if m.empty && m.id == "" {
		var err error
		if m.id, err = b.have(making{Key: m.key, Step: true}, nil); err != nil {
			return nil, err
		}
	}
	return m, nil
}

func getPair(l []string, name string) (string, bool) {
	for _, x := range l {
		if k, v, _ := strings.Cut(x, "="); k == name {
			return v, true
		}
	}
	return "", false
}
func setPair(l *[]string, pair string) {
	name, _, _ := strings.Cut(pair, "=")
	for i, x := range *l {
		if k, _, _ := strings.Cut(x, "="); k == name {
			(*l)[i] = pair
			return
		}
	}
	*l = append(*l, pair)
}

func (m *made) vars(name string) (string, bool) {
	if v, ok := getPair(m.image.Env, name); ok {
		return v, true
	}
	v, ok := m.args[name]
	return v, ok
}

// arg is ARG NAME[=default] ...
func (b *builder) arg(i instruction, into map[string]string, vars func(string) (string, bool), global map[string]string) error {
	l, err := expand(i.rest, vars, true)
	if err != nil {
		return err
	}
	for _, x := range l {
		name, v, has := strings.Cut(x, "=")
		given, ok := b.args[name]
		switch {
		case ok:
			v, has = given, true
		case !has:
			if v, has = global[name]; !has && global != nil {
				v, has = b.platform(name)
			}
		}
		if has {
			into[name] = v
		}
	}
	return nil
}

func (b *builder) do(m *made, i instruction, k int) error {
	if m.image.Dir == "" {
		m.image.Dir = "/"
	}
	flags := map[string]string{}
	var mounts []string
	for _, f := range i.flags {
		n, v, has := strings.Cut(f, "=")
		if !has {
			v = "true"
		}
		if n == "mount" {
			mounts = append(mounts, v)
		} else if n == "exclude" {
			flags[n] += v + "\n"
		} else {
			flags[n] = v
		}
	}
	whole := func() (string, error) {
		l, err := expand(i.rest, m.vars, false)
		if err != nil {
			return "", err
		}
		return l[0], nil
	}
	words := func() ([]string, error) {
		if l, ok := asList(i.rest); ok {
			return l, nil
		}
		return expand(i.rest, m.vars, true)
	}
	command := func(s string) []string {
		if l, ok := asList(s); ok {
			return l
		}
		return append(slices.Clone(m.shell), s)
	}
	switch i.name {
	case "MAINTAINER":
	case "ARG":
		global := b.global
		if global == nil {
			global = map[string]string{}
		}
		return b.arg(i, m.args, m.vars, global)
	case "ENV", "LABEL":
		first, _, _ := strings.Cut(strings.Fields(i.rest)[0], "=")
		var l []string
		var err error
		if strings.HasPrefix(i.rest, first+"=") || strings.HasPrefix(i.rest, "\"") || strings.HasPrefix(i.rest, "'") {
			l, err = expandPairs(i.rest, m.vars)
		} else {
			// The old way: one name, and all the rest is its value.
			if l, err = expand(strings.TrimSpace(i.rest[len(first):]), m.vars, false); err == nil {
				l[0] = first + "=" + l[0]
			}
		}
		if err != nil {
			return err
		}
		to := &m.image.Env
		if i.name == "LABEL" {
			to = &m.image.Labels
		}
		for _, x := range l {
			if !strings.Contains(x, "=") {
				return fmt.Errorf("%q needs a value: NAME=value", x)
			}
			setPair(to, x)
		}
	case "CMD":
		m.image.Cmd = command(i.rest)
	case "ENTRYPOINT":
		m.image.Entrypoint, m.image.Cmd = command(i.rest), nil
	case "SHELL":
		l, ok := asList(i.rest)
		if !ok || len(l) == 0 {
			return errors.New(`it is written like ["/bin/bash", "-c"]`)
		}
		m.shell = l
	case "USER":
		v, err := whole()
		m.image.User = v
		return err
	case "STOPSIGNAL":
		v, err := whole()
		m.image.Stop = v
		return err
	case "EXPOSE":
		l, err := words()
		for _, p := range l {
			if !strings.Contains(p, "/") {
				p += "/tcp"
			}
			if !slices.Contains(m.image.Ports, p) {
				m.image.Ports = append(m.image.Ports, p)
			}
		}
		return err
	case "VOLUME":
		l, err := words()
		for _, v := range l {
			if !slices.Contains(m.image.Volumes, v) {
				m.image.Volumes = append(m.image.Volumes, v)
			}
		}
		return err
	case "HEALTHCHECK":
		return m.healthcheck(i, flags, command)
	case "ONBUILD":
		fmt.Fprintln(b.tell, " ---> ONBUILD has no effect here: it belongs to an old format of images")
	case "WORKDIR":
		v, err := whole()
		if err != nil {
			return err
		}
		if !slashed.IsAbs(v) {
			v = slashed.Join(m.image.Dir, v)
		}
		v = slashed.Clean(v)
		m.image.Dir = v
		if v == "/" {
			return nil
		}
		return b.layer(m, sum(m.key, "WORKDIR", v), func(w io.Writer) error {
			t := tar.NewWriter(w)
			h := &tar.Header{Typeflag: tar.TypeDir, Name: v[1:] + "/", Mode: 0o755, ModTime: time.Now(), Format: tar.FormatPAX, PAXRecords: map[string]string{ifNew: "1"}}
			return errors.Join(t.WriteHeader(h), finish(t))
		})
	case "COPY", "ADD":
		return b.copy(m, i, flags, k)
	case "RUN":
		return b.command(m, i, flags, mounts, k)
	}
	return nil
}

// expandPairs reads a=b "c d"=e: words that each hold a pair.
func expandPairs(s string, vars func(string) (string, bool)) ([]string, error) {
	var out []string
	start, one, two := -1, false, false
	flush := func(end int) error {
		if start < 0 {
			return nil
		}
		l, err := expand(s[start:end], vars, false)
		if err == nil {
			out = append(out, l[0])
		}
		start = -1
		return err
	}
	for i := 0; i < len(s); i++ {
		c := s[i]
		if !one && !two && (c == ' ' || c == '\t') {
			if err := flush(i); err != nil {
				return nil, err
			}
			continue
		}
		if start < 0 {
			start = i
		}
		switch {
		case c == '\\' && !one:
			i++
		case c == '\'' && !two:
			one = !one
		case c == '"' && !one:
			two = !two
		}
	}
	return out, flush(len(s))
}

func (m *made) healthcheck(i instruction, flags map[string]string, command func(string) []string) error {
	kind, rest, _ := strings.Cut(i.rest, " ")
	if strings.EqualFold(kind, "NONE") {
		m.image.Health = nil
		return nil
	}
	if !strings.EqualFold(kind, "CMD") {
		return errors.New("it needs CMD or NONE")
	}
	h := &health{Interval: 30e9, Timeout: 30e9, Retries: 3}
	if l, ok := asList(strings.TrimSpace(rest)); ok {
		h.Test = append([]string{"CMD"}, l...)
	} else {
		h.Test = []string{"CMD-SHELL", strings.TrimSpace(rest)}
	}
	for n, v := range flags {
		if n == "retries" {
			h.Retries, _ = strconv.Atoi(v)
			continue
		}
		d, err := time.ParseDuration(v)
		if err != nil {
			return err
		}
		switch n {
		case "interval":
			h.Interval = int64(d)
		case "timeout":
			h.Timeout = int64(d)
		case "start-period":
			h.Start = int64(d)
		}
	}
	m.image.Health = h
	return nil
}

// forStep is what a container of a further step has to know.
func (m *made) forStep() ourImage {
	return ourImage{Env: m.image.Env, Dir: m.image.Dir, User: m.image.User}
}

// layer puts an archive on top.
func (b *builder) layer(m *made, key string, files func(io.Writer) error) error {
	id, err := b.have(making{Key: key, From: m.id, Step: true, Files: true, Image: m.forStep()}, files)
	if err == nil {
		m.id, m.key, m.empty = id, id, false
	}
	return err
}

// ---- COPY and ADD ----

type source struct {
	pack func(t *tar.Writer) error // writes it into the archive
	says string                    // what it depends on
}

func (b *builder) copy(m *made, i instruction, flags map[string]string, k int) error {
	var l []string
	if x, ok := asList(i.rest); ok {
		for _, w := range x {
			e, err := expand(w, m.vars, false)
			if err != nil {
				return err
			}
			l = append(l, e[0])
		}
	} else {
		var err error
		if l, err = expand(i.rest, m.vars, true); err != nil {
			return err
		}
	}
	if len(l) < 2 {
		return errors.New("it needs what to copy and where to")
	}
	from, to := l[:len(l)-1], l[len(l)-1]
	folder := strings.HasSuffix(to, "/") || to == "." || len(from) > 1
	if !slashed.IsAbs(to) {
		to = slashed.Join(m.image.Dir, to)
	}
	to = slashed.Clean(to)
	folder = folder || to == "/"
	owner, err := expand(flags["chown"], m.vars, false)
	if err != nil {
		return err
	}
	mode := int64(-1)
	if v := flags["chmod"]; v != "" {
		if mode, err = strconv.ParseInt(v, 8, 32); err != nil {
			return fmt.Errorf("--chmod=%s: only numbers are understood, such as 755", v)
		}
	}
	p := &packing{to: to, folder: folder, owner: owner[0], mode: mode, unpack: i.name == "ADD" && flags["unpack"] != "false", parents: flags["parents"] == "true", when: time.Now()}
	hidden := b.hidden
	if flags["exclude"] != "" {
		if hidden, err = hidden.with(strings.Split(strings.TrimSpace(flags["exclude"]), "\n")); err != nil {
			return err
		}
	}
	var sources []source
	name := flags["from"]
	if e, err := expand(name, m.vars, false); err == nil {
		name = e[0]
	}
	for _, f := range from {
		var s []source
		switch d := slices.IndexFunc(i.docs, func(d heredoc) bool { return strings.TrimLeft(f, "<-") == d.name && strings.HasPrefix(f, "<<") }); {
		case d >= 0:
			text := i.docs[d].text
			if !i.docs[d].plain {
				e, err := expandText(text, m.vars)
				if err != nil {
					return err
				}
				text = e
			}
			s = []source{p.text(i.docs[d].name, text)}
		case name != "":
			s, err = b.fromOther(p, name, f, k)
		case i.name == "ADD" && (strings.HasPrefix(f, "http://") || strings.HasPrefix(f, "https://")):
			s, err = b.fromWeb(p, f)
		default:
			s, err = b.fromFolder(p, f, hidden)
		}
		if err != nil {
			return err
		}
		sources = append(sources, s...)
	}
	if len(sources) > 1 {
		p.folder = true
	}
	says := []string{m.key, i.name, to, fmt.Sprint(p.folder, p.mode, p.unpack, p.parents), p.owner}
	for _, s := range sources {
		says = append(says, s.says)
	}
	return b.layer(m, sum(says...), func(w io.Writer) error {
		t := tar.NewWriter(w)
		for _, s := range sources {
			if err := s.pack(t); err != nil {
				return err
			}
		}
		return finish(t)
	})
}

// expandText puts variables into a text, in which quotes are just quotes.
func expandText(s string, vars func(string) (string, bool)) (string, error) {
	var b strings.Builder
	for i := 0; i < len(s); i++ {
		if s[i] == '\\' && i+1 < len(s) && (s[i+1] == '$' || s[i+1] == '\\') {
			i++
			b.WriteByte(s[i])
		} else if s[i] == '$' {
			v, n, err := variable(s[i:], vars)
			if err != nil {
				return "", err
			}
			b.WriteString(v)
			i += n - 1
		} else {
			b.WriteByte(s[i])
		}
	}
	return b.String(), nil
}

// packing says how things get into the archive of a COPY.
type packing struct {
	to      string
	folder  bool
	owner   string
	mode    int64
	unpack  bool
	parents bool
	when    time.Time
}

// put gives a file its place. rel: its way below the thing that is copied, whose own
// name is top; "." is that thing itself.
func (p *packing) put(h *tar.Header, top, rel string, dir bool) bool {
	h.PAXRecords = map[string]string{}
	h.Format = tar.FormatPAX
	switch {
	case dir: // what is in a folder is copied, not the folder
		h.Name = slashed.Join(p.to, rel)
	case p.folder:
		h.Name = slashed.Join(p.to, top)
	default:
		h.Name = p.to
		h.PAXRecords[intoIt] = top
	}
	h.Name = strings.TrimPrefix(h.Name, "/")
	if h.Typeflag == tar.TypeDir {
		if h.Name == "" {
			return false
		}
		h.Name += "/"
		h.PAXRecords[ifNew] = "1"
	}
	if h.Typeflag == tar.TypeLink {
		h.Linkname = strings.TrimPrefix(slashed.Join(p.to, h.Linkname), "/")
	}
	if p.owner != "" {
		h.PAXRecords[ownedBy] = p.owner
	}
	if p.mode >= 0 && h.Typeflag != tar.TypeSymlink {
		h.Mode = p.mode
	}
	return true
}

func (p *packing) text(name, text string) source {
	return source{says: sum(name, text), pack: func(t *tar.Writer) error {
		h := &tar.Header{Typeflag: tar.TypeReg, Mode: 0o644, Size: int64(len(text)), ModTime: p.when}
		p.put(h, name, ".", false)
		if err := t.WriteHeader(h); err != nil {
			return err
		}
		_, err := io.WriteString(t, text)
		return err
	}}
}

func (b *builder) fromFolder(p *packing, pattern string, hidden *ignoring) ([]source, error) {
	if b.folder == "" {
		return nil, errors.New("there is no folder to copy from")
	}
	pattern = slashed.Clean("/" + pattern)[1:]
	found := []string{pattern}
	if strings.ContainsAny(pattern, "*?[") {
		l, err := filepath.Glob(filepath.Join(b.folder, pattern))
		if err != nil {
			return nil, err
		}
		found = nil
		for _, f := range l {
			rel, _ := filepath.Rel(b.folder, f)
			if !hidden.hides(rel) {
				found = append(found, rel)
			}
		}
		if len(found) == 0 {
			return nil, fmt.Errorf("nothing in the folder is like %s", pattern)
		}
	}
	var out []source
	for _, f := range found {
		at, err := within(b.folder, f)
		var s fs.FileInfo
		if err == nil {
			s, err = os.Stat(at)
		}
		if errors.Is(err, fs.ErrNotExist) {
			err = errors.New("it is not there")
		} else if err == nil && hidden.hides(f) && !(s.IsDir() && hidden.back) {
			err = errors.New("the file .dockerignore hides it")
		}
		if err != nil {
			return nil, fmt.Errorf("%s: %w", f, err)
		}
		if p.unpack && s.Mode().IsRegular() {
			if kind := archiveKind(at); kind != "" {
				h, err := fileSum(at)
				if err != nil {
					return nil, err
				}
				out = append(out, source{says: sum("unpacked", h), pack: func(t *tar.Writer) error { return p.unpacked(t, at, kind) }})
				continue
			}
		}
		name, place := slashed.Base(f), *p
		if p.parents && f != "" {
			place.to = slashed.Join(p.to, f)
			if !s.IsDir() {
				place.to = slashed.Dir(place.to)
			}
			place.folder = true
		}
		each := func(rel string, h *tar.Header) bool {
			if rel != "." && hidden.hides(slashed.Join(f, rel)) && !(h.Typeflag == tar.TypeDir && hidden.back) {
				return false
			}
			h.Uid, h.Gid = 0, 0
			if h.Typeflag == tar.TypeLink {
				h.Linkname = strings.TrimPrefix(h.Linkname, "./")
			}
			return place.put(h, name, rel, s.IsDir()) || rel == "."
		}
		says, err := treeSum(at, f, hidden)
		if err != nil {
			return nil, err
		}
		if !s.IsDir() {
			says = sum(name, says)
		}
		out = append(out, source{says: says, pack: func(t *tar.Writer) error { return packSome(t, at, each) }})
	}
	return out, nil
}

// packSome is packTree, without the folder itself if that has no place in the archive.
func packSome(t *tar.Writer, at string, each func(string, *tar.Header) bool) error {
	l, err := os.Stat(at)
	if err != nil {
		return err
	}
	if !l.IsDir() {
		return packTree(t, at, ".", each)
	}
	names, err := os.ReadDir(at)
	if err != nil {
		return err
	}
	// The folder itself first. "/" is there always.
	h, err := tar.FileInfoHeader(l, "")
	if err != nil {
		return err
	}
	h.Uname, h.Gname, h.AccessTime, h.ChangeTime = "", "", time.Time{}, time.Time{}
	if each(".", h) && h.Name != "/" && h.Name != "" && h.Name != "./" && h.PAXRecords != nil {
		if err := t.WriteHeader(h); err != nil {
			return err
		}
	}
	for _, e := range names {
		err := packTree(t, filepath.Join(at, e.Name()), e.Name(), func(rel string, h *tar.Header) bool {
			return each(slashed.Join(e.Name(), rel), h)
		})
		if err != nil {
			return err
		}
	}
	return nil
}

// within follows links on the way, but not out of the folder.
func within(folder, rel string) (string, error) {
	top, err := filepath.Abs(folder)
	if err == nil {
		top, err = filepath.EvalSymlinks(top)
	}
	if err != nil {
		return "", err
	}
	at, err := filepath.EvalSymlinks(filepath.Join(top, rel))
	if err != nil {
		return "", err
	}
	if at != top && !strings.HasPrefix(at, strings.TrimSuffix(top, "/")+"/") {
		return "", errors.New("it leads out of the folder")
	}
	return at, nil
}

func fileSum(name string) (string, error) {
	f, err := os.Open(name)
	if err != nil {
		return "", err
	}
	defer f.Close()
	h := sha256.New()
	_, err = io.Copy(h, f)
	return hex.EncodeToString(h.Sum(nil)), err
}

// treeSum is a number for what is in a file or folder. When it was changed does not count.
func treeSum(at, f string, hidden *ignoring) (string, error) {
	h := sha256.New()
	err := filepath.WalkDir(at, func(p string, e fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(at, p)
		if rel != "." && hidden.hides(slashed.Join(f, rel)) && !(e.IsDir() && hidden.back) {
			return skip(e)
		}
		i, err := e.Info()
		if err != nil {
			return err
		}
		fmt.Fprintf(h, "%q %o ", rel, i.Mode()&(fs.ModePerm|fs.ModeType|fs.ModeSetuid|fs.ModeSetgid))
		switch i.Mode().Type() {
		case 0:
			s, err := fileSum(p)
			if err != nil {
				return err
			}
			fmt.Fprintln(h, s)
		case fs.ModeSymlink:
			l, _ := os.Readlink(p)
			fmt.Fprintf(h, "%q\n", l)
		}
		return nil
	})
	return hex.EncodeToString(h.Sum(nil)), err
}

// archiveKind: ADD unpacks archives that lie in the folder.
func archiveKind(name string) string {
	f, err := os.Open(name)
	if err != nil {
		return ""
	}
	defer f.Close()
	head := make([]byte, 512)
	n, _ := io.ReadFull(f, head)
	head = head[:n]
	f.Seek(0, 0)
	kind := ""
	var r io.Reader
	switch {
	case bytes.HasPrefix(head, []byte{0x1f, 0x8b}):
		if z, err := gzip.NewReader(f); err == nil {
			kind, r = "gzip", z
		}
	case bytes.HasPrefix(head, []byte("BZh")):
		kind, r = "bzip2", bzip2.NewReader(f)
	case bytes.HasPrefix(head, []byte("\xfd7zXZ\x00")):
		return "xz"
	default:
		kind, r = "tar", f
	}
	if r == nil {
		return ""
	}
	if _, err := tar.NewReader(r).Next(); err != nil {
		return ""
	}
	return kind
}

func (p *packing) unpacked(t *tar.Writer, name, kind string) error {
	f, err := os.Open(name)
	if err != nil {
		return err
	}
	defer f.Close()
	var r io.Reader = f
	switch kind {
	case "gzip":
		if r, err = gzip.NewReader(f); err != nil {
			return err
		}
	case "bzip2":
		r = bzip2.NewReader(f)
	case "xz":
		c := exec.Command("xz", "-dc")
		c.Stdin = f
		if r, err = c.StdoutPipe(); err == nil {
			err = c.Start()
		}
		if err != nil {
			return fmt.Errorf("%s: unpacking it needs the program xz: %w", name, err)
		}
		defer c.Wait()
	}
	in := tar.NewReader(r)
	for {
		h, err := in.Next()
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		if strings.HasPrefix(slashed.Base(h.Name), ".wh.") {
			continue
		}
		if h.Typeflag == tar.TypeLink {
			h.Linkname = slashed.Clean("/" + h.Linkname)[1:]
		}
		h.Uname, h.Gname, h.AccessTime, h.ChangeTime = "", "", time.Time{}, time.Time{}
		if !p.put(h, "", slashed.Clean("/" + h.Name)[1:], true) {
			continue
		}
		if err := t.WriteHeader(h); err != nil {
			return err
		}
		if h.Typeflag == tar.TypeReg {
			if _, err := io.Copy(t, in); err != nil {
				return err
			}
		}
	}
}

func (b *builder) fromWeb(p *packing, address string) ([]source, error) {
	u, err := url.Parse(address)
	if err != nil {
		return nil, err
	}
	if strings.HasSuffix(u.Path, ".git") {
		return nil, errors.New("a git repository cannot be added here: clone it before, or in a RUN")
	}
	ctx, stop := context.WithTimeout(context.Background(), 10*time.Minute)
	defer stop()
	q, err := http.NewRequestWithContext(ctx, "GET", address, nil)
	if err != nil {
		return nil, err
	}
	a, err := http.DefaultClient.Do(q)
	if err != nil {
		return nil, err
	}
	defer a.Body.Close()
	if a.StatusCode != 200 {
		return nil, fmt.Errorf("%s: %s", address, a.Status)
	}
	f, err := b.tempFile()
	if err != nil {
		return nil, err
	}
	h := sha256.New()
	_, err = io.Copy(io.MultiWriter(f, h), a.Body)
	if err = errors.Join(err, f.Close()); err != nil {
		return nil, err
	}
	when := p.when
	if t, err := http.ParseTime(a.Header.Get("Last-Modified")); err == nil {
		when = t
	}
	name := slashed.Base(u.Path)
	if name == "/" || name == "." {
		if !p.folder {
			name = slashed.Base(p.to)
		} else {
			return nil, fmt.Errorf("%s: it has no name for the file", address)
		}
	}
	return []source{{says: sum(name, hex.EncodeToString(h.Sum(nil))), pack: func(t *tar.Writer) error {
		i, err := os.Stat(f.Name())
		if err != nil {
			return err
		}
		h := &tar.Header{Typeflag: tar.TypeReg, Mode: 0o600, Size: i.Size(), ModTime: when}
		p.put(h, name, ".", false)
		if err := t.WriteHeader(h); err != nil {
			return err
		}
		r, err := os.Open(f.Name())
		if err != nil {
			return err
		}
		defer r.Close()
		_, err = io.Copy(t, r)
		return err
	}}}, nil
}

// other finds what --from names: an earlier stage, a further folder, or an image.
func (b *builder) other(name string, k int) (id, folder string, err error) {
	if n := b.stage(name, k); n >= 0 {
		return b.done[n].id, "", nil
	}
	if x, ok := b.extra[name]; ok {
		if f, isImage := strings.CutPrefix(x, "docker-image://"); isImage {
			name = f
		} else {
			return "", x, nil
		}
	}
	i, err := b.image(name)
	if err != nil {
		return "", "", err
	}
	return i.ID, "", nil
}

func (b *builder) fromOther(p *packing, name, f string, k int) ([]source, error) {
	id, folder, err := b.other(name, k)
	if err != nil {
		return nil, err
	}
	if folder != "" {
		o := *b
		o.folder = folder
		hidden, err := ignoreFile(folder, filepath.Join(folder, "Dockerfile"))
		if err != nil {
			return nil, err
		}
		return o.fromFolder(p, f, hidden)
	}
	f = slashed.Clean("/" + f)
	return []source{{says: sum("from", id, f), pack: func(t *tar.Writer) error {
		return b.withFiles(id, func(c string) error {
			g := containersCmd("archive", "get", c, f)
			out, err := g.StdoutPipe()
			if err != nil {
				return err
			}
			var bad strings.Builder
			g.Stderr = &bad
			if err := g.Start(); err != nil {
				return err
			}
			top, dir := "", false
			err = p.passedFrom(t, tar.NewReader(out), &top, &dir)
			io.Copy(io.Discard, out)
			if e := g.Wait(); e != nil {
				return said(e, bad.String())
			}
			return err
		})
	}}}, nil
}

// passedFrom passes what "get" gives: each thing begins with itself, under its name.
func (p *packing) passedFrom(t *tar.Writer, in *tar.Reader, top *string, dir *bool) error {
	for {
		h, err := in.Next()
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		rel := slashed.Clean("/" + h.Name)[1:]
		first, _, _ := strings.Cut(rel, "/")
		if rel == first || *top == "" {
			*top, *dir = first, h.Typeflag == tar.TypeDir
		}
		below := "."
		if *top == "" {
			below = rel
		} else if rel != *top {
			below = strings.TrimPrefix(rel, *top+"/")
		}
		if h.Typeflag == tar.TypeLink {
			h.Linkname = strings.TrimPrefix(slashed.Clean("/" + h.Linkname)[1:], *top+"/")
		}
		if !p.put(h, *top, below, *dir) {
			continue
		}
		if err := t.WriteHeader(h); err != nil {
			return err
		}
		if h.Typeflag == tar.TypeReg {
			if _, err := io.Copy(t, in); err != nil {
				return err
			}
		}
	}
}

// withFiles gives the files of an image to somebody, as those of a container that never runs.
func (b *builder) withFiles(id string, do func(container string) error) error {
	c, err := containersOut("create", "--network", "none", "--label", buildLabel, "--entrypoint", "-", id)
	if err != nil {
		return err
	}
	defer containersOut("rm", "-v", "-f", c)
	return do(c)
}

const buildLabel = "fridolin-os.build=1"

func (b *builder) tempFile() (*os.File, error) {
	if b.temp == "" {
		d, err := os.MkdirTemp("", "build-")
		if err != nil {
			return nil, err
		}
		b.temp = d
		os.Chmod(d, 0o711) // the service finds what it is told of, and nobody sees the names
	}
	f, err := os.CreateTemp(b.temp, "f-")
	if err == nil {
		err = f.Chmod(0o644)
	}
	return f, err
}
func (b *builder) tempFolder() (string, error) {
	f, err := b.tempFile()
	if err != nil {
		return "", err
	}
	f.Close()
	os.Remove(f.Name())
	return f.Name(), os.Mkdir(f.Name(), 0o755)
}
func (b *builder) tidy() {
	if b.temp != "" {
		filepath.WalkDir(b.temp, func(p string, e fs.DirEntry, _ error) error {
			if e != nil && e.IsDir() {
				os.Chmod(p, 0o700)
			}
			return nil
		})
		os.RemoveAll(b.temp)
	}
}

// ---- RUN ----

func (b *builder) command(m *made, i instruction, flags map[string]string, mounts []string, k int) error {
	args := slices.Clone(m.shell)
	if l, ok := asList(i.rest); ok {
		args = l
	} else if len(i.docs) > 0 && hereRule.ReplaceAllString(i.rest, "") == "" {
		// The text is the whole command, or a script of its own kind.
		t := i.docs[0].text
		if strings.HasPrefix(t, "#!") {
			args = append(args, "f=$(mktemp) && cat >$f <<'"+scriptEnd+"' && chmod +x $f && $f; r=$?; rm -f $f; exit $r\n"+t+scriptEnd+"\n")
		} else {
			args = append(args, t)
		}
	} else {
		t := i.rest
		for _, d := range i.docs {
			t += "\n" + d.text + d.name
		}
		args = append(args, t)
	}
	if len(args) == 0 {
		return errors.New("run what?")
	}
	words := []string{"create", "--label", buildLabel, "--no-healthcheck", "--pids-limit", "30000"}
	if t := memoryHere(); t > 0 {
		words = append(words, "--memory", strconv.FormatUint(t/10*9, 10))
	}
	says := []string{m.key, "RUN", strings.Join(args, "\x00")}
	names := make([]string, 0, len(m.args))
	for n := range m.args {
		if _, over := getPair(m.image.Env, n); !over {
			names = append(names, n)
		}
	}
	slices.Sort(names)
	for _, n := range names {
		words = append(words, "--env", n+"="+m.args[n])
		says = append(says, n+"="+m.args[n])
	}
	network := flags["network"]
	if network == "" {
		network = b.network
	}
	if network != "" && network != "default" {
		words = append(words, "--network", network)
	}
	more, depends, err := b.mounted(m, mounts, k)
	if err != nil {
		return err
	}
	says = append(says, depends...)
	w := making{Key: sum(says...), From: m.id, Step: true, Image: m.forStep()}
	if m.id == "" {
		return errors.New("there is nothing in the image yet that could run")
	}
	if !b.fresh {
		if _, err := b.known(w.Key); err == nil {
			fmt.Fprintln(b.tell, " ---> Using cache")
			m.id, m.key = w.Key, w.Key
			return nil
		}
	}
	for _, x := range more {
		y, err := x()
		if err != nil {
			return err
		}
		words = append(words, y...)
	}
	words = append(words, "--entrypoint", args[0], m.id)
	c, err := containersOut(append(words, args[1:]...)...)
	if err != nil {
		return err
	}
	defer containersOut("rm", "-v", "-f", c)
	r := containersCmd("start", "-a", c)
	r.Stdout, r.Stderr = b.tell, b.tell
	var kept lastWords
	if b.quiet {
		r.Stdout, r.Stderr = &kept, &kept
	}
	if err := r.Run(); err != nil {
		var x *exec.ExitError
		if !errors.As(err, &x) {
			return err
		}
		os.Stderr.Write(kept)
		return fmt.Errorf("the command '%s' returned a non-zero code: %d", strings.Join(args, " "), x.ExitCode())
	}
	w.Container = c[:12]
	id, err := b.have(w, nil)
	if err == nil {
		m.id, m.key = id, id
	}
	return err
}

const scriptEnd = "fridolin-os-end-of-script"

// lastWords keeps the end of what was said.
type lastWords []byte

func (l *lastWords) Write(b []byte) (int, error) {
	*l = append(*l, b...)
	if n := len(*l); n > 1<<16 {
		*l = slices.Clone((*l)[n-1<<15:])
	}
	return len(b), nil
}

func memoryHere() uint64 {
	b, _ := os.ReadFile("/proc/meminfo")
	if w := strings.Fields(string(b)); len(w) > 1 && w[0] == "MemTotal:" {
		n, _ := strconv.ParseUint(w[1], 10, 64)
		return n * 1024
	}
	return 0
}

// mounted are the places of RUN --mount: what to tell "create", and what the step
// depends on by them.
func (b *builder) mounted(m *made, mounts []string, k int) (words []func() ([]string, error), says []string, err error) {
	for _, text := range mounts {
		e, err := expand(text, m.vars, false)
		if err != nil {
			return nil, nil, err
		}
		p := commaParts(e[0])
		get := func(names ...string) string {
			for _, n := range names {
				if p[n] != "" {
					return p[n]
				}
			}
			return ""
		}
		kind, to, from := get("type"), get("target", "dst", "destination"), get("source", "src")
		if kind == "" {
			kind = "bind"
		}
		if to != "" && !slashed.IsAbs(to) {
			to = slashed.Join(m.image.Dir, to)
		}
		if to == "" && kind != "secret" {
			return nil, nil, fmt.Errorf("--mount=%s needs a target", text)
		}
		switch kind {
		case "cache":
			id := get("id")
			if id == "" {
				id = to
			}
			words = append(words, func() ([]string, error) { return []string{"-v", "build-cache-" + sum(id)[:24] + ":" + to}, nil })
		case "tmpfs":
			words = append(words, func() ([]string, error) { return []string{"--tmpfs", to}, nil })
		case "secret":
			w, err := b.secret(get("id"), to, get("env"), p["required"] == "true")
			if err != nil {
				return nil, nil, err
			}
			words = append(words, w)
		case "bind":
			mode := ":ro"
			if p["rw"] == "true" || p["readwrite"] == "true" {
				mode = ""
			}
			if name := get("from"); name != "" {
				id, folder, err := b.other(name, k)
				if err != nil {
					return nil, nil, err
				}
				if folder == "" {
					says = append(says, id, from, to)
					words = append(words, func() ([]string, error) {
						at, err := b.unpackedFrom(id, from)
						return []string{"-v", at + ":" + to + mode}, err
					})
					continue
				}
				from = filepath.Join(folder, from)
			} else {
				if b.folder == "" {
					return nil, nil, errors.New("there is no folder to take it from")
				}
				if from, err = within(b.folder, slashed.Clean("/"+from)); err != nil {
					return nil, nil, err
				}
			}
			if from, err = filepath.Abs(from); err != nil {
				return nil, nil, err
			}
			h, err := treeSum(from, "", nil)
			if err != nil {
				return nil, nil, err
			}
			says = append(says, h, to)
			words = append(words, func() ([]string, error) { return []string{"-v", from + ":" + to + mode}, nil })
		default:
			return nil, nil, fmt.Errorf("--mount=type=%s does not exist here", kind)
		}
	}
	return words, says, nil
}

// unpackedFrom copies something of an image to a folder of ours.
func (b *builder) unpackedFrom(id, from string) (string, error) {
	at, err := b.tempFolder()
	if err != nil {
		return "", err
	}
	top := ""
	err = b.withFiles(id, func(c string) error {
		g := containersCmd("archive", "get", c, slashed.Clean("/"+from))
		out, err := g.StdoutPipe()
		if err != nil {
			return err
		}
		if err := g.Start(); err != nil {
			return err
		}
		err = unpackPlain(tar.NewReader(out), at, &top)
		io.Copy(io.Discard, out)
		return errors.Join(err, g.Wait())
	})
	return filepath.Join(at, top), err
}

// secret is a file that only the command of one step sees.
func (b *builder) secret(id, to, env string, must bool) (func() ([]string, error), error) {
	for _, s := range b.secrets {
		p := commaParts(s)
		if p["id"] != id {
			continue
		}
		from := p["src"]
		if from == "" {
			from = p["source"]
		}
		var text []byte
		var err error
		switch {
		case p["env"] != "":
			text = []byte(os.Getenv(p["env"]))
		case from != "":
			text, err = os.ReadFile(from)
		default:
			if v, ok := os.LookupEnv(id); ok {
				text = []byte(v)
			} else {
				text, err = os.ReadFile(id)
			}
		}
		if err != nil {
			return nil, err
		}
		return func() ([]string, error) {
			var w []string
			if env != "" {
				w = []string{"--env", env + "=" + string(text)}
				if to == "" {
					return w, nil
				}
			}
			f, err := b.tempFile()
			if err != nil {
				return nil, err
			}
			_, err = f.Write(text)
			if to == "" {
				to = "/run/secrets/" + id
			}
			return append(w, "-v", f.Name()+":"+to+":ro"), errors.Join(err, f.Close())
		}, nil
	}
	if must {
		return nil, fmt.Errorf("the secret %s is needed: --secret id=%s,src=FILE", id, id)
	}
	return func() ([]string, error) { return nil, nil }, nil
}

// unpackPlain puts an archive into a folder of ours. The names in it come from a
// container, so none may lead out.
func unpackPlain(t *tar.Reader, at string, top *string) error {
	r, err := os.OpenRoot(at)
	if err != nil {
		return err
	}
	defer r.Close()
	for {
		h, err := t.Next()
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		name := slashed.Clean("/" + h.Name)[1:]
		if name == "" {
			continue
		}
		if *top == "" && !strings.HasPrefix(h.Name, "./") {
			*top, _, _ = strings.Cut(name, "/")
		}
		mode := fs.FileMode(h.Mode) & 0o777
		switch h.Typeflag {
		case tar.TypeDir:
			if err = r.Mkdir(name, 0o700|mode); errors.Is(err, fs.ErrExist) {
				err = nil
			}
		case tar.TypeReg:
			var f *os.File
			if f, err = r.OpenFile(name, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600); err == nil {
				_, err = io.Copy(f, t)
				err = errors.Join(err, f.Chmod(mode), f.Close())
			}
		case tar.TypeSymlink:
			if d, e := r.Stat(slashed.Dir(name)); e == nil && d.IsDir() {
				err = symlinkIn(r, h.Linkname, name)
			}
		case tar.TypeLink:
			err = linkIn(r, slashed.Clean("/" + h.Linkname)[1:], name)
		}
		if err != nil {
			return fmt.Errorf("%s: %w", h.Name, err)
		}
	}
}

// symlinkIn and linkIn go by the open folder a name is in, which cannot lead out.
func symlinkIn(r *os.Root, to, name string) error {
	d, err := r.Open(slashed.Dir(name))
	if err != nil {
		return err
	}
	defer d.Close()
	return os.Symlink(to, fmt.Sprintf("/proc/self/fd/%d/%s", d.Fd(), slashed.Base(name)))
}
func linkIn(r *os.Root, old, name string) error {
	from, err := r.Open(old)
	if err != nil {
		return err
	}
	defer from.Close()
	to, err := r.OpenFile(name, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	s, err := from.Stat()
	if err == nil {
		_, err = io.Copy(to, from)
		err = errors.Join(err, to.Chmod(s.Mode()&0o777))
	}
	return errors.Join(err, to.Close())
}

// ---- .dockerignore ----

type ignoring struct {
	rules []ignoreRule
	back  bool // some rules take something back
}
type ignoreRule struct {
	rule *regexp.Regexp
	not  bool
}

func ignoreFile(folder, dockerfile string) (*ignoring, error) {
	b, err := os.ReadFile(dockerfile + ".dockerignore")
	if err != nil {
		if b, err = os.ReadFile(filepath.Join(folder, ".dockerignore")); err != nil {
			return &ignoring{}, nil
		}
	}
	return (&ignoring{}).with(strings.Split(strings.ReplaceAll(strings.TrimPrefix(string(b), "\ufeff"), "\r\n", "\n"), "\n"))
}
func (g *ignoring) with(lines []string) (*ignoring, error) {
	n := &ignoring{}
	if g != nil {
		n.rules, n.back = slices.Clone(g.rules), g.back
	}
	for _, l := range lines {
		l = strings.TrimSpace(l)
		if l == "" || l[0] == '#' {
			continue
		}
		l, not := strings.CutPrefix(l, "!")
		l = slashed.Clean("/" + strings.TrimSpace(l))[1:]
		if l == "" {
			continue
		}
		r, err := patternRule(l)
		if err != nil {
			return nil, fmt.Errorf("the pattern %q: %w", l, err)
		}
		n.rules = append(n.rules, ignoreRule{r, not})
		n.back = n.back || not
	}
	return n, nil
}

// patternRule: * and ? stay within a name, ** goes through folders. What is below a
// folder that fits, fits too.
func patternRule(p string) (*regexp.Regexp, error) {
	var b strings.Builder
	b.WriteString("^")
	for i := 0; i < len(p); i++ {
		switch c := p[i]; {
		case strings.HasPrefix(p[i:], "**/"):
			b.WriteString("(.*/)?")
			i += 2
		case strings.HasPrefix(p[i:], "**"):
			b.WriteString(".*")
			i++
		case c == '*':
			b.WriteString("[^/]*")
		case c == '?':
			b.WriteString("[^/]")
		case c == '[':
			if e := strings.IndexByte(p[i:], ']'); e > 1 {
				b.WriteString(strings.Replace(p[i:i+e+1], "[!", "[^", 1))
				i += e
				continue
			}
			b.WriteString(`\[`)
		case c == '\\' && i+1 < len(p):
			i++
			b.WriteString(regexp.QuoteMeta(p[i : i+1]))
		default:
			b.WriteString(regexp.QuoteMeta(p[i : i+1]))
		}
	}
	b.WriteString("(/.*)?$")
	return regexp.Compile(b.String())
}

func (g *ignoring) hides(rel string) bool {
	if g == nil {
		return false
	}
	hidden := false
	for _, r := range g.rules {
		if r.not == hidden && r.rule.MatchString(rel) {
			hidden = !r.not
		}
	}
	return hidden
}
