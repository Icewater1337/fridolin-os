package main

import (
	"archive/tar"
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	slashed "path"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"
)

// Called "docker", this is the command of that name (docs/CONTAINERS.md). Nearly all of it
// is the program "containers", which gets what it does not know. Here is what has to read
// the files of whoever asks, or puts several commands together: build (init/build.go),
// compose (init/compose.go), cp and commit. It has no rights of its own.

const containersProgram = "/usr/bin/containers"

func dockerMain(args []string) int {
	for len(args) > 0 && strings.HasPrefix(args[0], "-") {
		switch name, _, has := strings.Cut(strings.TrimLeft(args[0], "-"), "="); name {
		case "H", "host", "c", "context", "config", "l", "log-level":
			if !has && len(args) > 1 {
				args = args[1:]
			}
		case "D", "debug":
		default:
			return asContainers(args)
		}
		args = args[1:]
	}
	if len(args) == 0 {
		return asContainers(args)
	}
	two := ""
	if len(args) > 1 {
		two = args[0] + " " + args[1]
	}
	switch {
	case args[0] == "compose":
		return composeMain(args[1:])
	case args[0] == "build":
		return buildMain(args[1:])
	case two == "image build" || two == "buildx build" || two == "builder build" || two == "buildx b":
		return buildMain(args[2:])
	case two == "builder prune" || two == "buildx prune":
		return asContainers([]string{"image", "forget"})
	case args[0] == "buildx" || args[0] == "builder":
		if two == "buildx version" {
			fmt.Println("github.com/docker/buildx v0.0.0 fridolin-os")
			return 0
		}
		return complain("only \"build\" and \"prune\" exist here")
	case args[0] == "cp":
		return exitWith(copyFiles(args[1:]))
	case two == "container cp":
		return exitWith(copyFiles(args[2:]))
	case args[0] == "commit":
		return exitWith(commit(args[1:]))
	case two == "container commit":
		return exitWith(commit(args[2:]))
	}
	return asContainers(args)
}

// asContainers lets that program take our place.
func asContainers(args []string) int {
	err := syscall.Exec(containersProgram, append([]string{"containers"}, args...), os.Environ())
	complain(containersProgram + ": " + err.Error())
	return 127
}

type exitCode int

func (e exitCode) Error() string { return fmt.Sprintf("ended with %d", int(e)) }

func exitWith(err error) int {
	var code exitCode
	if errors.As(err, &code) {
		return int(code)
	}
	if err != nil {
		return complain("Error: " + err.Error())
	}
	return 0
}

func containersCmd(args ...string) *exec.Cmd { return exec.Command(containersProgram, args...) }

// containersOut gives what it said, or why it did not work.
func containersOut(args ...string) (string, error) {
	var bad strings.Builder
	c := containersCmd(args...)
	c.Stderr = &bad
	out, err := c.Output()
	if err != nil {
		err = said(err, bad.String())
	}
	return strings.TrimRight(string(out), "\n"), err
}

func said(err error, text string) error {
	if text = strings.TrimPrefix(strings.TrimSpace(text), "Error: "); text != "" {
		return errors.New(text)
	}
	return err
}

// ---- options ----

// flags are the options of one command: "t tag" can be given as -t or --tag.
type flags struct {
	cmd   string
	takes map[string]func(string)
	plain map[string]func(bool)
	given map[string]bool
}

func newFlags(cmd string) *flags {
	return &flags{cmd, map[string]func(string){}, map[string]func(bool){}, map[string]bool{}}
}
func (f *flags) each(names string, do func(string)) {
	for _, n := range strings.Fields(names) {
		f.takes[n] = do
	}
}
func (f *flags) text(names string, to *string) { f.each(names, func(v string) { *to = v }) }
func (f *flags) list(names string, to *[]string) {
	f.each(names, func(v string) { *to = append(*to, v) })
}
func (f *flags) flag(names string, to *bool) {
	for _, n := range strings.Fields(names) {
		f.plain[n] = func(v bool) { *to, f.given[n] = v, true }
	}
}

// parse gives back what is no option. first: after the first such word there are none.
func (f *flags) parse(words []string, first bool) (rest []string, err error) {
	for i := 0; i < len(words); i++ {
		w := words[i]
		if w == "--" {
			return append(rest, words[i+1:]...), nil
		}
		if !strings.HasPrefix(w, "-") || w == "-" {
			if first {
				return append(rest, words[i:]...), nil
			}
			rest = append(rest, w)
			continue
		}
		next := func(name string) (string, error) {
			if i++; i >= len(words) {
				return "", fmt.Errorf("flag needs an argument: %s", name)
			}
			return words[i], nil
		}
		if strings.HasPrefix(w, "--") {
			name, v, has := strings.Cut(w[2:], "=")
			if do := f.plain[name]; do != nil {
				do(!has || v == "true" || v == "1")
			} else if do := f.takes[name]; do != nil {
				if !has {
					if v, err = next(w); err != nil {
						return nil, err
					}
				}
				do(v)
			} else {
				return nil, fmt.Errorf("unknown flag: --%s (of %q)", name, f.cmd)
			}
			continue
		}
		for s := w[1:]; s != ""; {
			name := s[:1]
			s = s[1:]
			if do := f.plain[name]; do != nil {
				do(true)
				continue
			}
			do := f.takes[name]
			if do == nil {
				return nil, fmt.Errorf("unknown shorthand flag: '%s' in %s (of %q)", name, w, f.cmd)
			}
			v := strings.TrimPrefix(s, "=")
			if s == "" {
				if v, err = next("-" + name); err != nil {
					return nil, err
				}
			}
			do(v)
			break
		}
	}
	return rest, nil
}

// ---- cp ----

// copyFiles: one side is CONTAINER:PATH, the other one a path here, or "-" for an archive.
func copyFiles(words []string) error {
	f := newFlags("cp")
	var keep, follow, quiet bool
	f.flag("a archive", &keep)
	f.flag("L follow-link", &follow)
	f.flag("q quiet", &quiet)
	l, err := f.parse(words, false)
	if err != nil {
		return err
	}
	if len(l) != 2 {
		return errors.New("\"cp\" needs two places, one of them as CONTAINER:PATH")
	}
	from, fromPath, isFrom := there(l[0])
	to, toPath, isTo := there(l[1])
	switch {
	case isFrom && isTo:
		return errors.New("copying between containers is not supported")
	case isFrom:
		c := containersCmd("archive", "get", from, fromPath)
		if l[1] == "-" {
			c.Stdout, c.Stderr = os.Stdout, os.Stderr
			return c.Run()
		}
		return copyOut(c, fromPath, l[1])
	case isTo:
		return copyIn(l[0], to, toPath, keep)
	}
	return errors.New("one of the two places has to be CONTAINER:PATH")
}

func there(s string) (container, name string, ok bool) {
	if strings.HasPrefix(s, "/") || strings.HasPrefix(s, ".") {
		return "", "", false
	}
	container, name, ok = strings.Cut(s, ":")
	if !strings.HasPrefix(name, "/") {
		name = "/" + name
	}
	return container, name, ok
}

func copyIn(from, container, to string, keep bool) error {
	var in io.Reader
	p := &packing{to: slashed.Clean(to), folder: strings.HasSuffix(to, "/"), mode: -1, when: time.Now()}
	var write func(t *tar.Writer) error
	if from == "-" {
		p.folder = true
		write = func(t *tar.Writer) error {
			top, dir := "/", true
			return p.passedFrom(t, tar.NewReader(os.Stdin), &top, &dir)
		}
	} else {
		at, err := filepath.EvalSymlinks(from)
		if err != nil {
			return err
		}
		s, err := os.Stat(at)
		if err != nil {
			return err
		}
		inner := strings.HasSuffix(from, "/.")
		name, err := filepath.Abs(from)
		if err != nil {
			return err
		}
		name = filepath.Base(name)
		write = func(t *tar.Writer) error {
			return packSome(t, at, func(rel string, h *tar.Header) bool {
				if h.Typeflag == tar.TypeLink {
					h.Linkname = strings.TrimPrefix(h.Linkname, "./")
				}
				if !keep {
					h.Uid, h.Gid = 0, 0
				}
				return p.placed(h, name, rel, s.IsDir(), inner)
			})
		}
	}
	r, w := io.Pipe()
	in = r
	go func() {
		t := tar.NewWriter(w)
		err := write(t)
		if err == nil {
			err = finish(t)
		}
		w.CloseWithError(err)
	}()
	c := containersCmd("archive", "put", container, "/")
	var bad strings.Builder
	c.Stdin, c.Stderr = in, &bad
	if err := c.Run(); err != nil {
		return said(err, bad.String())
	}
	return nil
}

// placed is put for "cp": a folder goes into one that is there, as a whole, and takes the
// name of one that is not.
func (p *packing) placed(h *tar.Header, name, rel string, dir, inner bool) bool {
	if !dir || inner {
		return p.put(h, name, rel, dir)
	}
	linked := h.Linkname
	h.PAXRecords, h.Format = map[string]string{}, tar.FormatPAX
	h.Name = strings.TrimPrefix(slashed.Join(p.to, rel), "/")
	if p.folder {
		h.Name = strings.TrimPrefix(slashed.Join(p.to, name, rel), "/")
	} else {
		h.PAXRecords[below] = strings.TrimPrefix(p.to, "/") + "\n" + name
	}
	if h.Typeflag == tar.TypeDir {
		h.Name += "/"
	} else if h.Typeflag == tar.TypeLink {
		h.Linkname = strings.TrimPrefix(slashed.Join(p.to, linked), "/")
		if p.folder {
			h.Linkname = strings.TrimPrefix(slashed.Join(p.to, name, linked), "/")
		}
	}
	return h.Name != "" && h.Name != "/"
}

func copyOut(c *exec.Cmd, from, to string) error {
	out, err := c.StdoutPipe()
	if err != nil {
		return err
	}
	var bad strings.Builder
	c.Stderr = &bad
	// First into a folder beside it, so that nothing is half there.
	parent, name := filepath.Dir(filepath.Clean(to)), ""
	if s, err := os.Stat(to); err == nil && s.IsDir() {
		parent = to
	} else if strings.HasSuffix(to, "/") && err != nil {
		return fmt.Errorf("there is no folder %s", to)
	} else {
		name = filepath.Base(to)
	}
	at, err := os.MkdirTemp(parent, ".cp-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(at)
	if err := c.Start(); err != nil {
		return err
	}
	top := ""
	err = unpackPlain(tar.NewReader(out), at, &top)
	io.Copy(io.Discard, out)
	if e := c.Wait(); e != nil {
		return said(e, bad.String())
	}
	if err != nil {
		return err
	}
	if top == "" { // what is in a folder
		if name != "" {
			if err := os.Mkdir(to, 0o755); err != nil {
				return err
			}
			parent = to
		}
		return merge(at, parent)
	}
	if name == "" {
		name = top
	}
	return mergeOne(filepath.Join(at, top), filepath.Join(parent, name))
}

// merge moves everything in a folder into another one.
func merge(from, to string) error {
	l, err := os.ReadDir(from)
	for _, e := range l {
		err = errors.Join(err, mergeOne(filepath.Join(from, e.Name()), filepath.Join(to, e.Name())))
	}
	return err
}
func mergeOne(from, to string) error {
	a, err := os.Lstat(from)
	if err != nil {
		return err
	}
	if b, err := os.Lstat(to); err == nil && a.IsDir() && b.IsDir() {
		return merge(from, to)
	}
	return os.Rename(from, to)
}

// ---- commit ----

func commit(words []string) error {
	f := newFlags("commit")
	var changes, ignored []string
	pause := true
	f.list("c change", &changes)
	f.list("m message a author", &ignored)
	f.flag("p pause", &pause)
	l, err := f.parse(words, false)
	if err != nil {
		return err
	}
	if len(l) == 0 || len(l) > 2 {
		return errors.New("\"commit\" needs a container, and maybe a name for the image")
	}
	c, err := inspect(l[0])
	if err != nil {
		return err
	}
	base, err := (&builder{}).known(strings.TrimPrefix(c.Image, "sha256:"))
	if err != nil {
		return err
	}
	m := &made{image: *base, shell: []string{"/bin/sh", "-c"}, args: map[string]string{}}
	i := &m.image
	i.Env, i.Cmd, i.Entrypoint, i.Dir, i.User = c.Config.Env, c.Config.Cmd, c.Config.Entrypoint, c.Config.WorkingDir, c.Config.User
	i.Created, i.Names = "", l[1:]
	if len(changes) > 0 {
		_, _, err := readDockerfile("FROM x\n" + strings.Join(changes, "\n"))
		if err != nil {
			return err
		}
		stages, _, _ := readDockerfile("FROM x\n" + strings.Join(changes, "\n"))
		b := &builder{tell: io.Discard}
		for _, s := range stages[0].steps {
			if slices.Contains([]string{"RUN", "COPY", "ADD", "WORKDIR"}, s.name) {
				return fmt.Errorf("%s is no change of the settings", s.name)
			}
			if err := b.do(m, s, 0); err != nil {
				return err
			}
		}
	}
	key := make([]byte, 32)
	rand.Read(key)
	text, err := json.Marshal(making{Key: hex.EncodeToString(key), From: base.ID, Container: c.ID[:12], Stays: true, Image: *i})
	if err != nil {
		return err
	}
	id, err := containersOut("image", "make", string(text))
	if err == nil {
		fmt.Println("sha256:" + id)
	}
	return err
}

// container is what "inspect" says about one, as far as we need it.
type container struct {
	ID    string `json:"Id"`
	Name  string
	Image string // its number
	State struct {
		Status     string
		Running    bool
		ExitCode   int
		FinishedAt string
		StartedAt  string
		Error      string
		Health     *struct{ Status string }
	}
	Created string
	Config  struct {
		Image, User, WorkingDir string
		Env, Cmd, Entrypoint    []string
		Labels                  map[string]string
	}
	Mounts []struct {
		Type, Name, Source, Destination string
		RW                              bool
	}
	NetworkSettings struct {
		Ports map[string][]struct{ HostIp, HostPort string }
	}
}

func inspect(name string) (*container, error) {
	l, err := inspectAll([]string{name})
	if err != nil {
		return nil, err
	}
	return l[0], nil
}
func inspectAll(names []string) (l []*container, err error) {
	if len(names) == 0 {
		return nil, nil
	}
	out, err := containersOut(append([]string{"inspect", "--type", "container"}, names...)...)
	if err != nil {
		return nil, err
	}
	d := json.NewDecoder(bytes.NewReader([]byte(out)))
	if err = d.Decode(&l); err == nil && len(l) != len(names) {
		err = errors.New("not all containers were found")
	}
	return l, err
}
