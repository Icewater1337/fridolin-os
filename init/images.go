package main

import (
	"archive/tar"
	"bufio"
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
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unsafe"
)

// Called "images", this is the part of containers that meets the world: it fetches
// images from a registry, checks them and unpacks them (docs/CONTAINERS.md). The
// program "containers", which is written in Blood, calls it, as the user of that name.
//
//	images pull NAME       fetch what is not here yet
//	images tag NAME NEW    a further name
//	images rm NAME...      take a name away, and the image with its last one
//	images clean           throw away the layers that no image has
//	images digest NAME     what the registry has under that name now
//	images fill ROOT PATH FOLDER   what an image has at that place, for a new volume
//
// and what it takes to build some (init/layers.go).
//
// An image is a file ID.json. Its layers are volumes of the disk (fs/store in the
// kernel): each begins as a snapshot of the one below and gets what is new. So a layer
// is there once however many images have it, and a container starts as a copy of the
// last one, which costs nothing.
//
// Whoever makes an image decides what is in the archives. So they are unpacked in a
// cell that sees nothing but the archive and that one volume.

var containersAt = "/data/containers"

type ourImage struct {
	ID         string   `json:"id"`
	Names      []string `json:"names"`
	Layers     []string `json:"layers"` // what their volumes are called, the lowest first
	Size       int64    `json:"size"`
	Created    string   `json:"created"`
	Env        []string `json:"env"`
	Entrypoint []string `json:"entrypoint"`
	Cmd        []string `json:"cmd"`
	Dir        string   `json:"dir"`
	User       string   `json:"user"`
	Stop       string   `json:"stop"`
	Volumes    []string `json:"volumes"`
	Ports      []string `json:"ports"`
	Labels     []string `json:"labels"`
	Health     *health  `json:"health,omitempty"`
}
type health struct {
	Test     []string `json:"probe"`
	Interval int64    `json:"interval"` // these in nanoseconds
	Timeout  int64    `json:"timeout"`
	Start    int64    `json:"start"`
	Retries  int      `json:"retries"`
}

func imagesMain(w []string) int {
	if os.Getuid() == packagesUser {
		containersAt = packagesAt
	}
	err := errors.New("usage: images pull NAME | tag NAME NEW | rm NAME... | clean")
	switch {
	case len(w) == 2 && w[0] == "digest":
		err = showDigest(w[1])
	case len(w) > 0 && w[0] == "unpack": // in a cell
		err = unpackHere(os.Stdin, os.Stdout, len(w) > 1)
	case len(w) == 2 && w[0] == "show":
		err = showImage(w[1])
	case len(w) == 2 && w[0] == "copy": // in a cell
		err = copyHere(w[1], "/.to")
	case len(w) > 1 && w[0] == "enter":
		// From here into a cell: words, "--", a program and its arguments.
		if i := slices.Index(w, "--"); i > 0 && len(w) > i+2 {
			wrong, e := callCell(w[1:i], w[i+1], w[i+2:], nil)
			err = fmt.Errorf("no cell, word %d: %w", int32(wrong), e)
		}
	case len(w) > 2 && (w[0] == "get" || w[0] == "put"):
		err = passFiles(w)
	case len(w) > 1 && w[0] == "give": // in a cell
		err = giveFiles(w[1:], os.Stdout)
	case len(w) == 4 && w[0] == "fill":
		_, err = asPeople(nil, "ro-bind", w[1], "/", "bind", w[3], "/.to", "ro-bind", "/proc/self/exe", "/.images", "--", "/.images", "images", "copy", w[2])
	default:
		var l *os.File
		if l, err = lockImages(); err != nil {
			break
		}
		defer l.Close()
		switch {
		case len(w) == 2 && w[0] == "pull":
			err = pull(w[1])
		case len(w) == 3 && w[0] == "tag":
			err = tag(w[1], w[2])
		case len(w) > 1 && w[0] == "rm":
			for _, n := range w[1:] {
				err = errors.Join(err, removeImage(n))
			}
			err = errors.Join(err, clean())
		case len(w) == 1 && w[0] == "clean":
			err = clean()
		case len(w) == 2 && w[0] == "make":
			err = makeImage(w[1])
		case len(w) == 1 && w[0] == "forget":
			err = forgetSteps(0)
		default:
			err = errors.New("what is \"" + strings.Join(w, " ") + "\"?")
		}
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, strings.ReplaceAll(err.Error(), "\n", "; "))
		return 1
	}
	return 0
}

// One after the other: two that fetch the same layer would be in each other's way.
func lockImages() (*os.File, error) {
	if err := os.MkdirAll(containersAt+"/images", 0o700); err != nil {
		return nil, err
	}
	l, err := os.OpenFile(containersAt+"/images/lock", os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	if syscall.Flock(int(l.Fd()), syscall.LOCK_EX|syscall.LOCK_NB) != nil {
		fmt.Fprintln(os.Stderr, "waiting until other work on images has ended")
		err = syscall.Flock(int(l.Fd()), syscall.LOCK_EX)
	}
	return l, err
}

// ---- what there is ----

func images() (all []*ourImage, err error) {
	files, err := filepath.Glob(containersAt + "/images/*.json")
	for _, f := range files {
		b, e := os.ReadFile(f)
		i := &ourImage{}
		if e == nil {
			e = json.Unmarshal(b, i)
		}
		if e != nil {
			return nil, fmt.Errorf("%s: %w", f, e)
		}
		all = append(all, i)
	}
	return all, err
}
func (i *ourImage) file() string { return containersAt + "/images/" + i.ID + ".json" }
func (i *ourImage) save() error  { return i.saveAs(i.file()) }
func (i *ourImage) saveAs(name string) error {
	for _, l := range []*[]string{&i.Names, &i.Layers, &i.Env, &i.Entrypoint, &i.Cmd, &i.Volumes, &i.Ports, &i.Labels} {
		if *l == nil {
			*l = []string{} // whoever reads it wants no null
		}
	}
	b, err := json.MarshalIndent(i, "", " ")
	if err != nil {
		return err
	}
	f, err := os.CreateTemp(containersAt+"/images", "new-")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	_, err = f.Write(b)
	if err = errors.Join(err, f.Sync(), f.Close()); err != nil {
		return err
	}
	return os.Rename(f.Name(), name)
}

// What is given back to the disk only once nobody needs it, steps of builds too.
func needed() (map[string]bool, error) {
	all, err := images()
	if err != nil {
		return nil, err
	}
	l, err := steps()
	if err != nil {
		return nil, err
	}
	used := map[string]bool{}
	for _, i := range append(all, l...) {
		for _, l := range i.Layers {
			used[l] = true
		}
	}
	return used, nil
}

// By one of its names, or by the beginning of its number.
func findImage(all []*ourImage, what string) (*ourImage, error) {
	if n, err := parseName(what); err == nil {
		for _, i := range all {
			if slices.Contains(i.Names, n.String()) {
				return i, nil
			}
		}
	}
	var found []*ourImage
	id := strings.TrimPrefix(what, "sha256:")
	for _, i := range all {
		if len(id) >= 4 && strings.HasPrefix(i.ID, id) {
			found = append(found, i)
		}
	}
	if len(found) != 1 {
		return nil, fmt.Errorf("no such image: %s", what)
	}
	return found[0], nil
}
func tag(old, name string) error {
	n, err := parseName(name)
	if err != nil {
		return err
	}
	all, err := images()
	if err != nil {
		return err
	}
	i, err := findImage(all, old)
	if err != nil {
		return err
	}
	return give(all, i, n.String())
}

// A name belongs to one image: the last one that got it.
func give(all []*ourImage, to *ourImage, name string) error {
	if !slices.Contains(to.Names, name) {
		to.Names = append(to.Names, name)
	}
	if err := to.save(); err != nil {
		return err
	}
	for _, i := range all {
		if k := slices.Index(i.Names, name); k >= 0 && i.ID != to.ID {
			i.Names = slices.Delete(i.Names, k, k+1)
			if err := i.save(); err != nil {
				return err
			}
		}
	}
	return nil
}
func removeImage(what string) error {
	all, err := images()
	if err != nil {
		return err
	}
	i, err := findImage(all, what)
	if err != nil {
		return err
	}
	if n, err := parseName(what); err == nil {
		if k := slices.Index(i.Names, n.String()); k >= 0 && len(i.Names) > 1 {
			i.Names = slices.Delete(i.Names, k, k+1)
			return i.save()
		}
	}
	return os.Remove(i.file())
}

// ---- layers ----

func mine() string { return strconv.Itoa(os.Getuid()) + "." }

// The disk our volumes are on: the one with the system's data, or a bucket's own.
func volumes() (disk string, there map[string]bool, err error) {
	b, err := os.ReadFile("/dev/store")
	if err != nil {
		return "", nil, err
	}
	there = map[string]bool{}
	for _, l := range strings.Split(string(b), "\n") {
		w := strings.Fields(l)
		if len(w) < 2 || w[0] != "volume" && w[0] != "snapshot" {
			continue
		}
		d, name, _ := strings.Cut(w[1], ":")
		if name == "data" || name == systemVolume && disk == "" {
			disk = d
		}
		there[w[1]] = true
	}
	if disk == "" {
		return "", nil, errors.New("there is no disk for data")
	}
	return disk, there, nil
}

// Those that no image has. One that something still builds on cannot go yet: that is
// asked again the next time.
func clean() error {
	used, err := needed()
	if err != nil {
		return err
	}
	disk, there, err := volumes()
	if err != nil {
		return err
	}
	for again := true; again; {
		again = false
		for v := range there {
			if c, ok := strings.CutPrefix(v, disk+":"+mine()+"c-"); ok {
				// What an image was made of, and what is left of containers on whose files
				// an image built.
				c, _, held := strings.Cut(c, "@")
				if !held && exists(containersAt+"/c/"+c) {
					continue
				}
			} else {
				l, isLayer := strings.CutPrefix(v, disk+":"+mine()+"l-")
				if l, _, _ = strings.Cut(l, "@"); !isLayer || used[l] {
					continue
				}
			}
			switch err := store("delete " + v); {
			case err == nil:
				delete(there, v)
				again = true
			case !errors.Is(err, syscall.EBUSY):
				return fmt.Errorf("%s: %w", v, err)
			}
		}
	}
	return nil
}

// Lets a program run in a cell with people of our own, as their root.
func asPeople(in *os.File, words ...string) (string, error) {
	var out strings.Builder
	err := runInCell(in, &out, words...)
	return strings.TrimSpace(out.String()), err
}
func runInCell(in *os.File, out io.Writer, words ...string) error {
	i := slices.Index(words, "--")
	args := append([]string{"enter", "users", "name", "images", "no-net", "with-parent", "memory", strconv.Itoa(1 << 30), "tasks", "500"}, words[:i]...)
	c := exec.Command("/proc/self/exe", append(args, words[i:]...)...)
	c.Args[0] = "images"
	if in != nil {
		c.Stdin = in
	}
	var bad strings.Builder
	c.Stdout, c.Stderr = out, &bad
	err := c.Run()
	if s := strings.TrimSpace(bad.String()); err != nil && s != "" {
		err = errors.New(s)
	}
	return err
}

// Makes the volume of a layer out of the one below and an archive.
func addLayer(disk, below, name, want string, archive *os.File) (err error) {
	v := disk + ":" + mine() + "l-" + name
	if below == "" {
		err = store("create " + v)
	} else {
		err = store("copy " + disk + ":" + mine() + "l-" + below + "@0 " + v)
	}
	if err != nil {
		return fmt.Errorf("a volume: %w", err)
	}
	at := containersAt + "/images/layer"
	if err = os.MkdirAll(at, 0o700); err == nil {
		err = store("mount " + v + " " + at)
	}
	if err != nil {
		return errors.Join(err, store("delete "+v))
	}
	if below == "" {
		first := os.Getuid() << 16
		err = os.Chown(at, first, first)
	}
	got := ""
	if err == nil && archive != nil {
		words := []string{"bind", at, "/to", "ro-bind", "/proc/self/exe", "/images", "--", "/images", "images", "unpack"}
		if want == "" { // one of our own (init/build.go)
			words = append(words, "whole")
		}
		got, err = asPeople(archive, words...)
	}
	if err == nil && want != "" && got != want {
		err = fmt.Errorf("the layer is %s and should be %s", got, want)
	}
	err = errors.Join(err, store("unmount "+at))
	if err == nil {
		err = store("snapshot " + v + " " + v + "@0")
	}
	if err != nil {
		store("delete " + v)
	}
	return err
}

// ---- in the cell ----

// Unpacks an archive into /to, and says what its checksum was. whole: it has to say
// itself that nothing is missing.
func unpackHere(in io.Reader, out io.Writer, whole bool) error {
	if err := errors.Join(syscall.Chroot("/to"), os.Chdir("/")); err != nil {
		return err
	}
	syscall.Umask(0)
	who := people{}
	b := bufio.NewReaderSize(in, 1<<20)
	var plain io.Reader = b
	switch head, _ := b.Peek(4); {
	case len(head) > 1 && head[0] == 0x1f && head[1] == 0x8b:
		z, err := gzip.NewReader(b)
		if err != nil {
			return err
		}
		plain = z
	case string(head) == "\x28\xb5\x2f\xfd":
		return errors.New("this layer is packed with zstd, which we cannot unpack yet")
	}
	sum := sha256.New()
	all := io.TeeReader(plain, sum)
	t := tar.NewReader(all)
	here := map[string]bool{} // what this layer brought itself
	type folder struct {
		name string
		time time.Time
	}
	var folders []folder
	skipped := 0
	for {
		h, err := t.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			return fmt.Errorf("the archive: %w", err)
		}
		name := filepath.Clean("/" + h.Name)
		if name, err = asBuilt(name, h, who); err != nil {
			return fmt.Errorf("%s: %w", h.Name, err)
		} else if name == "" {
			continue
		}
		dir, base := filepath.Split(name)
		if name == "/" {
			if h.Typeflag == tar.TypeDir {
				err = setMode(name, h)
			}
			if err != nil {
				return err
			}
			continue
		}
		if err := makeWay(filepath.Clean(dir), 0); err != nil {
			return fmt.Errorf("%s: %w", h.Name, err)
		}
		// Files with such names say that something from below is gone.
		if gone, ok := strings.CutPrefix(base, ".wh."); ok {
			if gone == ".wh..opq" {
				err = emptyBelow(filepath.Clean(dir), here)
			} else if gone != "" && gone != "." && gone != ".." {
				err = os.RemoveAll(dir + gone)
			}
			if err != nil {
				return fmt.Errorf("%s: %w", h.Name, err)
			}
			continue
		}
		for p := name; p != "/" && !here[p]; p = filepath.Dir(p) {
			here[p] = true
		}
		old, err := os.Lstat(name)
		if err == nil && !(old.IsDir() && h.Typeflag == tar.TypeDir) {
			if err := os.RemoveAll(name); err != nil {
				return err
			}
			old = nil
		}
		switch h.Typeflag {
		case tar.TypeDir:
			if old == nil || err != nil {
				err = os.Mkdir(name, 0o700)
			}
			folders = append(folders, folder{name, h.ModTime})
		case tar.TypeReg:
			var f *os.File
			if f, err = os.OpenFile(name, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600); err == nil {
				_, err = io.Copy(f, t)
				err = errors.Join(err, f.Close())
			}
		case tar.TypeLink:
			err = os.Link(filepath.Clean("/"+h.Linkname), name)
		case tar.TypeSymlink:
			err = os.Symlink(h.Linkname, name)
		case tar.TypeFifo:
			err = syscall.Mkfifo(name, 0o600)
		default: // devices: a container gets its own
			skipped++
			continue
		}
		if err == nil && h.Typeflag != tar.TypeLink {
			err = setMode(name, h)
		}
		if err != nil {
			return fmt.Errorf("%s: %w", h.Name, err)
		}
	}
	if _, ok := who[isWhole]; whole && !ok {
		return errors.New("the archive is not complete")
	}
	// What comes after the archive's end belongs to the checksum, too.
	if _, err := io.Copy(io.Discard, all); err != nil {
		return err
	}
	for _, f := range slices.Backward(folders) {
		setTimes(f.name, f.time)
	}
	if skipped > 0 {
		fmt.Fprintln(os.Stderr, skipped, "devices left out")
	}
	_, err := fmt.Fprintln(out, hex.EncodeToString(sum.Sum(nil)))
	return err
}

// The folders above a file are not always in the archive. One of them can also be a
// link to something that is not there yet.
func makeWay(dir string, links int) error {
	if s, err := os.Stat(dir); err == nil && s.IsDir() {
		return nil
	}
	if links > 20 {
		return syscall.ELOOP
	}
	if err := makeWay(filepath.Dir(dir), links); err != nil {
		return err
	}
	if to, err := os.Readlink(dir); err == nil {
		if !filepath.IsAbs(to) {
			to = filepath.Join(filepath.Dir(dir), to)
		}
		return makeWay(filepath.Clean(to), links+1)
	}
	os.Remove(dir) // a file, if anything
	return os.Mkdir(dir, 0o755)
}
func emptyBelow(dir string, here map[string]bool) error {
	l, err := os.ReadDir(dir)
	for _, e := range l {
		p := filepath.Join(dir, e.Name())
		if !here[p] {
			err = errors.Join(err, os.RemoveAll(p))
		} else if e.IsDir() {
			err = errors.Join(err, emptyBelow(p, here))
		}
	}
	return err
}
func setMode(name string, h *tar.Header) error {
	if h.Uid < 0 || h.Uid > 65535 || h.Gid < 0 || h.Gid > 65535 {
		return fmt.Errorf("belongs to user %d and group %d; a container knows only those up to 65535", h.Uid, h.Gid)
	}
	if err := os.Lchown(name, h.Uid, h.Gid); err != nil {
		return err
	}
	if h.Typeflag == tar.TypeSymlink {
		return setTimes(name, h.ModTime)
	}
	// Plain numbers: Go's own modes have the special bits elsewhere.
	if err := syscall.Chmod(name, uint32(h.Mode)&0o7777); err != nil {
		return err
	}
	for k, v := range h.PAXRecords {
		if k, ok := strings.CutPrefix(k, "SCHILY.xattr.user."); ok {
			syscall.Setxattr(name, "user."+k, []byte(v), 0)
		}
	}
	return setTimes(name, h.ModTime)
}
func setTimes(name string, t time.Time) error {
	p, err := syscall.BytePtrFromString(name)
	if err != nil {
		return err
	}
	ts := [2]syscall.Timespec{syscall.NsecToTimespec(t.UnixNano()), syscall.NsecToTimespec(t.UnixNano())}
	const here, notFollow = -100, 0x100
	at := here
	if _, _, e := syscall.Syscall6(syscall.SYS_UTIMENSAT, uintptr(at), uintptr(unsafe.Pointer(p)), uintptr(unsafe.Pointer(&ts)), notFollow, 0, 0); e != 0 {
		return e
	}
	return nil
}

// Copies a folder with everything in it, as it is. If it is not there, that is well.
func copyHere(from, to string) error {
	syscall.Umask(0)
	from, err := filepath.EvalSymlinks(from)
	if err != nil {
		return nil
	}
	return filepath.WalkDir(from, func(p string, e fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		name := to + strings.TrimPrefix(p, strings.TrimSuffix(from, "/"))
		i, err := e.Info()
		if err != nil {
			return err
		}
		s := i.Sys().(*syscall.Stat_t)
		switch i.Mode().Type() {
		case 0:
			var a, b *os.File
			if a, err = os.Open(p); err == nil {
				if b, err = os.OpenFile(name, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600); err == nil {
					_, err = io.Copy(b, a)
					err = errors.Join(err, b.Close())
				}
				a.Close()
			}
		case fs.ModeDir:
			if p != from {
				err = os.Mkdir(name, 0o700)
			} else if !i.IsDir() {
				return nil
			}
		case fs.ModeSymlink:
			var l string
			if l, err = os.Readlink(p); err == nil {
				err = os.Symlink(l, name)
			}
		default:
			return nil
		}
		if err != nil {
			return err
		}
		h := &tar.Header{Uid: int(s.Uid), Gid: int(s.Gid), Mode: int64(s.Mode), ModTime: i.ModTime()}
		if i.Mode().Type() == fs.ModeSymlink {
			h.Typeflag = tar.TypeSymlink
		}
		return setMode(name, h)
	})
}

// ---- a registry ----

// docker.io/library/alpine:latest, or with @sha256:... at the end.
type imageName struct{ host, path, tag, digest string }

var (
	pathRule   = regexp.MustCompile(`^[a-z0-9]+([._-]+[a-z0-9]+)*(/[a-z0-9]+([._-]+[a-z0-9]+)*)*$`)
	envRule    = regexp.MustCompile(`^[A-Z0-9_]+$`)
	tagRule    = regexp.MustCompile(`^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$`)
	digestRule = regexp.MustCompile(`^sha256:[0-9a-f]{64}$`)
	hostRule   = regexp.MustCompile(`^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*(:[0-9]+)?$`)
)

func parseName(s string) (n imageName, err error) {
	rest, digest, has := strings.Cut(s, "@")
	if has && !digestRule.MatchString(digest) {
		return n, fmt.Errorf("%q is no name of an image", s)
	}
	n.digest = digest
	// What is before the first "/" is a computer if it looks like one.
	if first, more, ok := strings.Cut(rest, "/"); ok && (strings.ContainsAny(first, ".:") || first == "localhost") {
		n.host, rest = first, more
	} else {
		n.host = "docker.io"
	}
	n.path, n.tag, _ = strings.Cut(rest, ":")
	if n.host == "docker.io" && !strings.Contains(n.path, "/") {
		n.path = "library/" + n.path
	}
	if n.tag == "" && !has {
		n.tag = "latest"
	}
	if !hostRule.MatchString(n.host) || len(n.path) > 255 || !pathRule.MatchString(n.path) || n.tag != "" && !tagRule.MatchString(n.tag) {
		return n, fmt.Errorf("%q is no name of an image", s)
	}
	return n, nil
}
func (n imageName) String() string {
	s := n.host + "/" + n.path
	if n.digest != "" {
		return s + "@" + n.digest
	}
	return s + ":" + n.tag
}

type registry struct {
	name  imageName
	base  string
	web   *http.Client
	mu    sync.Mutex
	token string
}

func newRegistry(n imageName) *registry {
	host, scheme := n.host, "https"
	if host == "docker.io" {
		host = "registry-1.docker.io"
	}
	// On this computer without encryption, as Docker does it.
	if h, _, _ := strings.Cut(host, ":"); h == "localhost" || strings.HasPrefix(h, "127.") {
		scheme = "http"
	}
	t := http.DefaultTransport.(*http.Transport).Clone()
	t.ResponseHeaderTimeout = time.Minute
	return &registry{name: n, base: scheme + "://" + host + "/v2/" + n.path, web: &http.Client{Transport: t}}
}

// Asks for something, once more with a token if the registry wants one.
func (r *registry) get(ctx context.Context, what string, from int64, accept ...string) (*http.Response, error) {
	for try := 0; ; try++ {
		q, err := http.NewRequestWithContext(ctx, "GET", r.base+what, nil)
		if err != nil {
			return nil, err
		}
		q.Header["Accept"] = accept
		q.Header.Set("User-Agent", "fridolin-os")
		r.mu.Lock()
		if r.token != "" {
			q.Header.Set("Authorization", "Bearer "+r.token)
		}
		r.mu.Unlock()
		if from > 0 {
			q.Header.Set("Range", fmt.Sprintf("bytes=%d-", from))
		}
		a, err := r.web.Do(q)
		if err != nil {
			return nil, err
		}
		switch {
		case a.StatusCode == 200 || a.StatusCode == 206 && from > 0:
			return a, nil
		case a.StatusCode == 401 && try == 0:
			a.Body.Close()
			if err := r.login(ctx, a.Header.Get("WWW-Authenticate")); err != nil {
				return nil, err
			}
			continue
		}
		a.Body.Close()
		switch a.StatusCode {
		case 401, 403, 404:
			return nil, refused{fmt.Errorf("%s: there is no such image, or not for everybody", r.name)}
		case 429:
			return nil, refused{fmt.Errorf("%s: the registry says that this computer fetched too much lately", r.name)}
		}
		return nil, fmt.Errorf("%s: the registry says %s", r.name, a.Status)
	}
}

// An answer that another attempt would not change.
type refused struct{ error }

var challenge = regexp.MustCompile(`([a-z]+)="([^"]*)"`)

func (r *registry) login(ctx context.Context, how string) error {
	kind, rest, _ := strings.Cut(how, " ")
	if !strings.EqualFold(kind, "Bearer") {
		return refused{fmt.Errorf("%s: there is no such image, or not for everybody", r.name)}
	}
	v := url.Values{}
	realm := ""
	for _, m := range challenge.FindAllStringSubmatch(rest, -1) {
		if m[1] == "realm" {
			realm = m[2]
		} else {
			v.Set(m[1], m[2])
		}
	}
	u, err := url.Parse(realm)
	if err != nil || u.Scheme != "https" && !strings.HasPrefix(r.base, "http:") {
		return refused{fmt.Errorf("%s: a strange registry: %q", r.name, how)}
	}
	if v.Get("scope") == "" {
		v.Set("scope", "repository:"+r.name.path+":pull")
	}
	u.RawQuery = v.Encode()
	q, err := http.NewRequestWithContext(ctx, "GET", u.String(), nil)
	if err != nil {
		return err
	}
	a, err := r.web.Do(q)
	if err != nil {
		return err
	}
	defer a.Body.Close()
	var t struct {
		Token  string `json:"token"`
		Access string `json:"access_token"`
	}
	if a.StatusCode != 200 || json.NewDecoder(io.LimitReader(a.Body, 1<<20)).Decode(&t) != nil || t.Token+t.Access == "" {
		return refused{fmt.Errorf("%s: no permission to fetch it (%s)", r.name, a.Status)}
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.token = t.Token; r.token == "" {
		r.token = t.Access
	}
	return nil
}

// Tries a few times, with more patience each time.
func stubborn(f func() error) (err error) {
	for i := range 5 {
		if err = f(); err == nil || errors.As(err, &refused{}) {
			return err
		}
		time.Sleep(time.Duration(i) * time.Second)
	}
	return err
}

const mostText = 4 << 20

// A text with a checksum that is known, or any if that is empty.
func (r *registry) text(what, digest string, accept ...string) (b []byte, err error) {
	err = stubborn(func() error {
		ctx, stop := context.WithTimeout(context.Background(), 2*time.Minute)
		defer stop()
		a, err := r.get(ctx, what, 0, accept...)
		if err != nil {
			return err
		}
		defer a.Body.Close()
		if b, err = io.ReadAll(io.LimitReader(a.Body, mostText+1)); err != nil {
			return err
		}
		if len(b) > mostText {
			return refused{errors.New("the registry sent more than an image can have")}
		}
		if s := sha256.Sum256(b); digest != "" && digest != "sha256:"+hex.EncodeToString(s[:]) {
			return fmt.Errorf("%s: something else came than was asked for", r.name)
		}
		return nil
	})
	return b, err
}

type blob struct {
	Type     string `json:"mediaType"`
	Digest   string `json:"digest"`
	Size     int64  `json:"size"`
	Platform struct {
		OS      string `json:"os"`
		Arch    string `json:"architecture"`
		Variant string `json:"variant"`
	} `json:"platform"`
}

// Fetches a large file, going on where a broken connection ended.
func (r *registry) file(b blob) (f *os.File, err error) {
	if !digestRule.MatchString(b.Digest) || b.Size < 0 {
		return nil, errors.New("a strange layer: " + b.Digest)
	}
	if f, err = os.CreateTemp(containersAt+"/images", "part-"); err != nil {
		return nil, err
	}
	os.Remove(f.Name()) // gone with us, whatever happens
	sum, n := sha256.New(), int64(0)
	err = stubborn(func() error {
		ctx, stop := context.WithCancel(context.Background())
		defer stop()
		silent := time.AfterFunc(time.Minute, stop)
		defer silent.Stop()
		a, err := r.get(ctx, "/blobs/"+b.Digest, n)
		if err != nil {
			return err
		}
		defer a.Body.Close()
		if a.StatusCode == 200 && n > 0 { // from the beginning again
			sum.Reset()
			n = 0
			if _, err := f.Seek(0, 0); err != nil {
				return err
			}
		}
		buf := make([]byte, 256<<10)
		for {
			k, err := a.Body.Read(buf)
			silent.Reset(time.Minute)
			if n += int64(k); n > b.Size {
				return refused{errors.New("the layer is larger than it should be")}
			}
			sum.Write(buf[:k])
			if _, e := f.Write(buf[:k]); e != nil {
				return refused{e}
			}
			if err == io.EOF && n == b.Size {
				return nil
			}
			if err != nil {
				return fmt.Errorf("the connection ended: %w", err)
			}
		}
	})
	if err == nil && "sha256:"+hex.EncodeToString(sum.Sum(nil)) != b.Digest {
		err = errors.New("something else came than was asked for")
	}
	if err == nil {
		_, err = f.Seek(0, 0)
	}
	if err != nil {
		f.Close()
		return nil, err
	}
	return f, nil
}

var manifests = []string{"application/vnd.oci.image.index.v1+json", "application/vnd.docker.distribution.manifest.list.v2+json", "application/vnd.oci.image.manifest.v1+json", "application/vnd.docker.distribution.manifest.v2+json"}

func showDigest(what string) error {
	n, err := parseName(what)
	if err != nil {
		return err
	}
	b, err := newRegistry(n).text("/manifests/"+n.tag, "", manifests...)
	if err == nil {
		fmt.Printf("sha256:%x\n", sha256.Sum256(b))
	}
	return err
}
func pull(what string) error {
	n, err := parseName(what)
	if err != nil {
		return err
	}
	all, err := images()
	if err != nil {
		return err
	}
	r := newRegistry(n)
	ref := n.digest
	if ref == "" {
		ref = n.tag
	}
	fmt.Println("looking for", n)
	var m struct {
		Config    blob   `json:"config"`
		Layers    []blob `json:"layers"`
		Manifests []blob `json:"manifests"`
	}
	b, err := r.text("/manifests/"+ref, n.digest, manifests...)
	if err == nil {
		err = json.Unmarshal(b, &m)
	}
	if err != nil {
		return err
	}
	if len(m.Manifests) > 0 { // one for each kind of processor
		k := slices.IndexFunc(m.Manifests, func(b blob) bool {
			return b.Platform.OS == "linux" && b.Platform.Arch == runtime.GOARCH && (b.Platform.Variant == "" || b.Platform.Variant == "v8")
		})
		if k < 0 {
			return fmt.Errorf("%s: not for a processor like this one (%s)", n, runtime.GOARCH)
		}
		d := m.Manifests[k].Digest
		m.Manifests = nil
		if !digestRule.MatchString(d) {
			return errors.New("a strange list")
		}
		if b, err = r.text("/manifests/"+d, d, manifests...); err == nil {
			err = json.Unmarshal(b, &m)
		}
		if err != nil {
			return err
		}
	}
	if !digestRule.MatchString(m.Config.Digest) || len(m.Layers) > 500 {
		return fmt.Errorf("%s: this is no image", n)
	}
	id := strings.TrimPrefix(m.Config.Digest, "sha256:")
	if b, err = r.text("/blobs/"+m.Config.Digest, m.Config.Digest); err != nil {
		return err
	}
	i, diffs, err := readConfig(b)
	if err != nil {
		return fmt.Errorf("%s: %w", n, err)
	}
	if len(diffs) != len(m.Layers) {
		return fmt.Errorf("%s: %d layers, and checksums for %d", n, len(m.Layers), len(diffs))
	}
	i.ID = id
	if k := slices.IndexFunc(all, func(o *ourImage) bool { return o.ID == id }); k >= 0 {
		i.Names = all[k].Names
	}
	if err := clean(); err != nil {
		return err
	}
	disk, there, err := volumes()
	if err != nil {
		return err
	}
	// Somebody may have been interrupted here.
	store("unmount " + containersAt + "/images/layer")
	type part struct {
		f   *os.File
		err error
	}
	coming := make([]chan part, len(diffs))
	slots := make(chan bool, 3)
	chain := ""
	for k, d := range diffs {
		i.Size += m.Layers[k].Size
		// The name says what is below, too: the same archive on something else is another layer.
		if chain == "" {
			chain = strings.TrimPrefix(d, "sha256:")
		} else {
			s := sha256.Sum256([]byte("sha256:" + chain + " " + d))
			chain = hex.EncodeToString(s[:])
		}
		i.Layers = append(i.Layers, chain[:40])
		v := disk + ":" + mine() + "l-" + chain[:40]
		if there[v+"@0"] {
			continue
		}
		if there[v] { // not finished
			if err := store("delete " + v); err != nil {
				return err
			}
		}
		coming[k] = make(chan part, 1)
		go func() {
			slots <- true
			f, err := r.file(m.Layers[k])
			<-slots
			coming[k] <- part{f, err}
		}()
	}
	below := ""
	for k, c := range coming {
		if c != nil {
			fmt.Printf("layer %d of %d, %.1f MB\n", k+1, len(coming), float64(m.Layers[k].Size)/1e6)
			p := <-c
			if p.err == nil {
				p.err = addLayer(disk, below, i.Layers[k], strings.TrimPrefix(diffs[k], "sha256:"), p.f)
				p.f.Close()
			}
			if p.err != nil {
				return fmt.Errorf("layer %d: %w", k+1, p.err)
			}
		}
		below = i.Layers[k]
	}
	if err := give(all, i, n.String()); err != nil {
		return err
	}
	fmt.Println("image", id[:12], "is here")
	return nil
}

// What the maker of an image wrote down about it.
func readConfig(b []byte) (*ourImage, []string, error) {
	var c struct {
		OS      string `json:"os"`
		Arch    string `json:"architecture"`
		Created string `json:"created"`
		Config  struct {
			Env, Entrypoint, Cmd []string
			WorkingDir, User     string
			StopSignal           string
			Volumes              map[string]any
			ExposedPorts         map[string]any
			Labels               map[string]string
			Healthcheck          *struct {
				Test                           []string
				Interval, Timeout, StartPeriod int64
				Retries                        int
			}
		} `json:"config"`
		Root struct {
			Diffs []string `json:"diff_ids"`
		} `json:"rootfs"`
	}
	if err := json.Unmarshal(b, &c); err != nil {
		return nil, nil, err
	}
	if c.OS != "linux" || c.Arch != runtime.GOARCH {
		return nil, nil, fmt.Errorf("this is for %s on %s, and here is Linux on %s", c.OS, c.Arch, runtime.GOARCH)
	}
	for _, d := range c.Root.Diffs {
		if !digestRule.MatchString(d) {
			return nil, nil, errors.New("a strange layer: " + d)
		}
	}
	x := c.Config
	i := &ourImage{Created: c.Created, Env: x.Env, Entrypoint: x.Entrypoint, Cmd: x.Cmd, Dir: x.WorkingDir, User: x.User, Stop: x.StopSignal}
	for v := range x.Volumes {
		i.Volumes = append(i.Volumes, v)
	}
	for p := range x.ExposedPorts {
		i.Ports = append(i.Ports, p)
	}
	for k, v := range x.Labels {
		i.Labels = append(i.Labels, k+"="+v)
	}
	slices.Sort(i.Volumes)
	slices.Sort(i.Ports)
	slices.Sort(i.Labels)
	if h := x.Healthcheck; h != nil && len(h.Test) > 1 {
		i.Health = &health{h.Test, h.Interval, h.Timeout, h.StartPeriod, h.Retries}
	}
	return i, c.Root.Diffs, nil
}
