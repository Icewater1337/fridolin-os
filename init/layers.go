package main

import (
	"archive/tar"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// The part of "images" that building needs (init/build.go asks for it), and "cp":
//
//	images make WISH       an image out of another one and something new (see wish2)
//	images show NAME       what is known about one, or about a step of a build
//	images forget          throw away the steps
//	images get ROOT [-place OUTSIDE INSIDE]... PATH...   files of a container, as an archive
//	images put ROOT [-place OUTSIDE INSIDE]... PATH      an archive into one
//
// A step is an image without a name that the next build may go on from, if it would do the
// same again. Its number says what was done: that is all there is to the cache.

const stepsStay = 14 * 24 * time.Hour

// making is what "make" is asked for.
type making struct {
	Key       string   `json:"key"`       // the number it gets: 64 digits
	From      string   `json:"from"`      // on which image or step; none: on nothing
	Files     bool     `json:"files"`     // new is an archive, which comes from the standard input
	Container string   `json:"container"` // or what this one changed
	Stays     bool     `json:"stays"`     // that one is still needed
	Step      bool     `json:"step"`
	Image     ourImage `json:"image"` // what else is known about it
}

func stepFile(key string) string { return containersAt + "/steps/" + key + ".json" }

func isKey(s string) bool { return digestRule.MatchString("sha256:" + s) }

func steps() (all []*ourImage, err error) {
	files, err := filepath.Glob(containersAt + "/steps/*.json")
	for _, f := range files {
		b, e := os.ReadFile(f)
		i := &ourImage{}
		if e != nil || json.Unmarshal(b, i) != nil {
			os.Remove(f) // it can be made again
			continue
		}
		all = append(all, i)
	}
	return all, err
}

func findAny(what string) (*ourImage, error) {
	if isKey(what) {
		if b, err := os.ReadFile(stepFile(what)); err == nil {
			i := &ourImage{}
			if json.Unmarshal(b, i) == nil {
				now := time.Now()
				os.Chtimes(stepFile(what), now, now) // it is of use still
				return i, nil
			}
		}
	}
	all, err := images()
	if err != nil {
		return nil, err
	}
	return findImage(all, what)
}

func showImage(what string) error {
	i, err := findAny(what)
	if err != nil {
		return err
	}
	b, err := json.Marshal(i)
	fmt.Println(string(b))
	return err
}

func forgetSteps(older time.Duration) error {
	files, _ := filepath.Glob(containersAt + "/steps/*")
	for _, f := range files {
		if s, err := os.Stat(f); err == nil && time.Since(s.ModTime()) >= older {
			os.Remove(f)
		}
	}
	return clean()
}

func makeImage(text string) error {
	var w making
	if err := json.Unmarshal([]byte(text), &w); err != nil || !isKey(w.Key) {
		return errors.New("images make: what is this?")
	}
	i := &w.Image
	i.ID, i.Layers = w.Key, nil
	disk, there, err := volumes()
	if err != nil {
		return err
	}
	below := ""
	if w.From != "" {
		b, err := findAny(w.From)
		if err != nil {
			return err
		}
		i.Layers = slices.Clone(b.Layers)
		i.Size = b.Size
		below = b.Layers[len(b.Layers)-1]
	}
	if w.From == "" || w.Files || w.Container != "" {
		name := w.Key[:40]
		i.Layers = append(i.Layers, name)
		v := disk + ":" + mine() + "l-" + name
		if !there[v+"@0"] {
			if there[v] { // not finished
				if err := store("delete " + v); err != nil {
					return err
				}
			}
			store("unmount " + containersAt + "/images/layer") // somebody may have been interrupted here
			switch {
			case w.Files:
				err = addLayer(disk, below, name, "", os.Stdin)
			case w.Container != "":
				err = keepLayer(disk+":"+mine()+"c-"+w.Container, v, w.Stays)
			default:
				err = addLayer(disk, "", name, "", nil)
			}
			if err != nil {
				return err
			}
		}
		if n := blocksOf(v); n > 0 {
			i.Size = n * 4096
		}
	}
	if i.Created == "" {
		i.Created = time.Now().UTC().Format(time.RFC3339Nano)
	}
	if w.Step {
		if err := os.MkdirAll(containersAt+"/steps", 0o700); err != nil {
			return err
		}
		err = i.saveAs(stepFile(i.ID))
	} else {
		var all []*ourImage
		if all, err = images(); err != nil {
			return err
		}
		names := i.Names
		if k := slices.IndexFunc(all, func(o *ourImage) bool { return o.ID == i.ID }); k >= 0 {
			i.Names, i.Created = all[k].Names, all[k].Created
		} else {
			i.Names = nil
		}
		if err = i.save(); err == nil {
			for _, name := range names {
				var n imageName
				if n, err = parseName(name); err == nil {
					err = give(all, i, n.String())
				}
				if err != nil {
					break
				}
			}
		}
		if err == nil {
			err = forgetSteps(stepsStay)
		}
	}
	if err == nil {
		fmt.Println(i.ID)
	}
	return err
}

// What a container changed becomes a layer. One that is not needed any more gives its
// volume away; of another one it is a copy.
func keepLayer(from, to string, stays bool) error {
	if !stays {
		if err := store("rename " + from + " " + to); err != nil {
			return fmt.Errorf("the container's files: %w", err)
		}
		return store("snapshot " + to + " " + to + "@0")
	}
	when := from + "@" + strconv.FormatInt(time.Now().UnixNano(), 36)
	if err := store("snapshot " + from + " " + when); err != nil {
		return fmt.Errorf("the container's files: %w", err)
	}
	if err := store("copy " + when + " " + to); err != nil {
		return err
	}
	return store("snapshot " + to + " " + to + "@0")
}

func blocksOf(volume string) int64 {
	b, _ := os.ReadFile("/dev/store")
	for _, l := range strings.Split(string(b), "\n") {
		if w := strings.Fields(l); len(w) > 3 && w[1] == volume && w[2] == "used" {
			n, _ := strconv.ParseInt(w[3], 10, 64)
			return n
		}
	}
	return 0
}

// ---- what the archives of our own builds say besides ----

// Such a record in an archive is for asBuilt.
const forBuilds = "FRIDOLIN."

const (
	intoIt  = forBuilds + "into"  // if a folder is there already, it goes into it, under this name
	ifNew   = forBuilds + "ifnew" // a folder that stays as it is if it is there
	ownedBy = forBuilds + "owner" // user:group, as the container knows them
	below   = forBuilds + "below" // FOLDER and NAME: if that folder was there, it goes into it, in one of this name
	isWhole = forBuilds + "end"   // nothing is missing
)

// finish ends an archive of ours. Without this it is not taken: whoever wrote it may have
// been interrupted.
func finish(t *tar.Writer) error {
	return errors.Join(t.WriteHeader(&tar.Header{Typeflag: tar.TypeDir, Name: "./", Mode: 0o755, Format: tar.FormatPAX, PAXRecords: map[string]string{isWhole: "1"}}), t.Close())
}

// people are the users and groups of the container, as they are asked for.
type people map[string][2]int

// asBuilt says where something goes, and whose it is. "": nowhere, it is there.
func asBuilt(name string, h *tar.Header, who people) (string, error) {
	if h.PAXRecords[isWhole] != "" {
		who[isWhole] = [2]int{}
		return "", nil
	}
	if base := h.PAXRecords[intoIt]; base != "" {
		if s, err := os.Stat(name); err == nil && s.IsDir() {
			name = filepath.Join(name, filepath.Base(base))
		}
	}
	if to, base, ok := strings.Cut(h.PAXRecords[below], "\n"); ok {
		to = filepath.Clean("/" + to)
		was, asked := who[below+to]
		if !asked {
			if s, err := os.Stat(to); err == nil && s.IsDir() {
				was[0] = 1
			}
			who[below+to] = was
		}
		if was[0] == 1 {
			name = filepath.Join(to, filepath.Base(base), strings.TrimPrefix(name, to))
			if h.Typeflag == tar.TypeLink {
				h.Linkname = filepath.Join(to, filepath.Base(base), strings.TrimPrefix(filepath.Clean("/"+h.Linkname), to))
			}
		}
	}
	if h.PAXRecords[ifNew] != "" {
		if s, err := os.Stat(name); err == nil && s.IsDir() {
			return "", nil
		}
	}
	if o := h.PAXRecords[ownedBy]; o != "" {
		ids, ok := who[o]
		if !ok {
			var err error
			if ids, err = whoIs(o); err != nil {
				return "", err
			}
			who[o] = ids
		}
		h.Uid, h.Gid = ids[0], ids[1]
	}
	return name, nil
}

func whoIs(o string) (ids [2]int, err error) {
	user, group, both := strings.Cut(o, ":")
	line := func(file, name string) []string {
		b, _ := os.ReadFile(file)
		for _, l := range strings.Split(string(b), "\n") {
			if w := strings.Split(l, ":"); len(w) > 2 && (w[0] == name || w[2] == name) {
				return w
			}
		}
		return nil
	}
	if n, e := strconv.Atoi(user); e == nil {
		ids = [2]int{n, n}
	} else if w := line("/etc/passwd", user); len(w) > 3 {
		ids[0], _ = strconv.Atoi(w[2])
		ids[1], _ = strconv.Atoi(w[3])
	} else if user != "" {
		return ids, fmt.Errorf("there is no user %q in there", user)
	}
	if !both {
		return ids, nil
	}
	if n, e := strconv.Atoi(group); e == nil {
		ids[1] = n
	} else if w := line("/etc/group", group); w != nil {
		ids[1], _ = strconv.Atoi(w[2])
	} else {
		return ids, fmt.Errorf("there is no group %q in there", group)
	}
	return ids, nil
}

// ---- files of a container ----

// passFiles lets a cell do it that sees nothing but the container's files.
func passFiles(w []string) error {
	to, kind := "/", "ro-bind"
	if w[0] == "put" {
		to, kind = "/to", "bind"
	}
	words := []string{kind, w[1], to}
	rest := w[2:]
	for len(rest) > 3 && rest[0] == "-place" {
		words = append(words, kind, rest[1], filepath.Join(to, rest[2]))
		rest = rest[3:]
	}
	if w[0] == "put" {
		_, err := asPeople(os.Stdin, append(words, "ro-bind", "/proc/self/exe", "/images", "--", "/images", "images", "unpack", "whole")...)
		return err
	}
	words = append(words, "ro-bind", "/proc/self/exe", "/.images", "--", "/.images", "images", "give")
	return runInCell(nil, os.Stdout, append(words, rest...)...)
}

// giveFiles writes what the patterns mean into an archive: a file under its name, a
// folder with all that is in it. "/." at the end: only what is in it.
func giveFiles(patterns []string, out io.Writer) error {
	t := tar.NewWriter(out)
	for _, p := range patterns {
		inner := strings.HasSuffix(p, "/.")
		found, err := filepath.Glob(filepath.Clean("/" + p))
		if err != nil {
			return err
		}
		if len(found) == 0 {
			return fmt.Errorf("%s: it is not there", p)
		}
		for _, f := range found {
			top := filepath.Base(f)
			if f, err = filepath.EvalSymlinks(f); err != nil {
				return err
			}
			if inner || top == "/" {
				top = "."
			}
			if err := packTree(t, f, top, nil); err != nil {
				return err
			}
		}
	}
	return t.Close()
}

// packTree adds a file or a folder to an archive, as "top". each may change what is said
// about a file, or leave it out.
func packTree(t *tar.Writer, from, top string, each func(rel string, h *tar.Header) bool) error {
	linked := map[[2]uint64]string{}
	return filepath.WalkDir(from, func(p string, e fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if p == "/.images" || p == "/proc" || p == "/dev" || p == "/sys" {
			return skip(e)
		}
		i, err := e.Info()
		if err != nil {
			return err
		}
		rel, err := filepath.Rel(from, p)
		if err != nil {
			return err
		}
		link := ""
		if i.Mode()&fs.ModeSymlink != 0 {
			if link, err = os.Readlink(p); err != nil {
				return err
			}
		} else if i.Mode()&(fs.ModeSocket|fs.ModeDevice|fs.ModeNamedPipe) != 0 {
			return nil
		}
		h, err := tar.FileInfoHeader(i, link)
		if err != nil {
			return err
		}
		name := top // "." stays in front: whoever unpacks this sees that it is what is in a folder
		if rel != "." {
			name += "/" + rel
		}
		h.Name, h.Format, h.Uname, h.Gname = name, tar.FormatPAX, "", ""
		if i.IsDir() {
			h.Name += "/"
		}
		h.AccessTime, h.ChangeTime = time.Time{}, time.Time{}
		if s, ok := i.Sys().(*syscall.Stat_t); ok && i.Mode().IsRegular() && s.Nlink > 1 {
			id := [2]uint64{uint64(s.Dev), s.Ino}
			if first, ok := linked[id]; ok {
				h.Typeflag, h.Linkname, h.Size = tar.TypeLink, first, 0
			} else {
				linked[id] = h.Name
			}
		}
		if each != nil && !each(rel, h) {
			return skip(e)
		}
		if err := t.WriteHeader(h); err != nil || h.Typeflag != tar.TypeReg {
			return err
		}
		f, err := os.Open(p)
		if err != nil {
			return err
		}
		defer f.Close()
		n, err := io.Copy(t, io.LimitReader(f, h.Size))
		if err == nil && n < h.Size {
			err = fmt.Errorf("%s became shorter meanwhile", p)
		}
		return err
	})
}

func skip(e fs.DirEntry) error {
	if e.IsDir() {
		return fs.SkipDir
	}
	return nil
}
