// mkimage writes a program image: the file tree the kernel starts with.
// It reads tar files and folders; later ones replace files of earlier ones.
//
//	mkimage -o out/root.img tree.tar tests=/tests
//	mkimage -flat kernel -o out/kernel    turns a kernel into a flat file
//	mkimage -lean kernel -o out/lean      leaves out what is only for debugging
//	mkimage -efi loader -o out/loader.efi turns the loader into a program for the firmware
//	mkimage -system kernel -version v1 -options 'init=/sbin/init' -o out/system root.img
//	                                      kernel and image in one file, as a slot has it
//	mkimage -stick out/loader.efi -o out/stick.img out/system
//	                                      what goes onto a stick to start that
//	mkimage -disk out/loader.efi -size 8 -o out/disk out/system
//	                                      a disk of so many GB with that installed
//	mkimage -update key -o out/update out/system
//	                                      signed and compressed, for "sys update"
//	mkimage -newkey -o key                a new key for that; says its public half
//
// The layout is described in kernel/src/fs/image.rs, which reads it.
package main

import (
	"archive/tar"
	"bufio"
	"bytes"
	"debug/elf"
	"encoding/binary"
	"flag"
	"hash/crc32"
	"io"
	"io/fs"
	"log"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

const page = 4096

// flat writes the parts of a program file as they lie in memory. That is the
// form in which ARM machines start a kernel.
func flat(from, to string) {
	f, err := elf.Open(from)
	check(err)
	var out []byte
	base := f.Progs[0].Vaddr
	for _, p := range f.Progs {
		if p.Type == elf.PT_LOAD && p.Filesz > 0 {
			b := make([]byte, p.Filesz)
			_, err := p.ReadAt(b, 0)
			check(err)
			out = append(out, make([]byte, int(p.Vaddr-base)-len(out))...)
			out = append(out, b...)
		}
	}
	if old, err := os.ReadFile(to); err != nil || !bytes.Equal(old, out) {
		check(os.WriteFile(to, out, 0o644))
	}
}

// lean keeps a program file as it is, without all that never gets into memory.
func lean(from, to string) {
	b, err := os.ReadFile(from)
	check(err)
	f, err := elf.NewFile(bytes.NewReader(b))
	check(err)
	end := uint64(64 + 56*len(f.Progs))
	for _, p := range f.Progs {
		end = max(end, p.Off+p.Filesz)
	}
	b = b[:end]
	clear(b[40:48]) // the table of sections: where, and how many
	clear(b[58:64])
	if old, err := os.ReadFile(to); err != nil || !bytes.Equal(old, b) {
		check(os.WriteFile(to, b, 0o755))
	}
}

type entry struct {
	kind       byte // d folder, f file, l link, h hard link, n device
	mode       uint32
	uid, gid   uint32
	mtime      int64
	size       uint64
	offset     uint64
	dev        uint64
	target     string
	file       string // where the contents are ...
	fileOffset int64  // ... and where they start in it
}

var tree = map[string]*entry{}

func parents(p string) {
	for d := path.Dir(p); d != "." && d != "/"; d = path.Dir(d) {
		if tree[d] == nil {
			tree[d] = &entry{kind: 'd', mode: 0o755}
		}
	}
}

// real follows links in the folders of a path: /sbin/init is /usr/sbin/init.
func real(p string) string {
	at := ""
	for i, c := range strings.Split(p, "/") {
		at = path.Join(at, c)
		if i == strings.Count(p, "/") {
			break
		}
		for n := 0; tree[at] != nil && tree[at].kind == 'l' && n < 10; n++ {
			t := tree[at].target
			if !path.IsAbs(t) {
				t = path.Join(path.Dir("/"+at), t)
			}
			at = strings.Trim(path.Clean(t), "/")
		}
	}
	return at
}

type counter struct {
	r io.Reader
	n int64
}

func (c *counter) Read(b []byte) (int, error) {
	n, err := c.r.Read(b)
	c.n += int64(n)
	return n, err
}

func addTar(name string) {
	f, err := os.Open(name)
	check(err)
	defer f.Close()
	// Without a buffer the position after a header is where the file starts.
	c := &counter{r: f}
	t := tar.NewReader(c)
	for {
		h, err := t.Next()
		if err == io.EOF {
			return
		}
		check(err)
		p := strings.Trim(path.Clean("/"+h.Name), "/")
		if p == "" {
			continue
		}
		e := &entry{mode: uint32(h.Mode) & 0o7777, uid: uint32(h.Uid), gid: uint32(h.Gid), mtime: h.ModTime.Unix()}
		switch h.Typeflag {
		case tar.TypeDir:
			e.kind = 'd'
		case tar.TypeReg:
			e.kind, e.size, e.file, e.fileOffset = 'f', uint64(h.Size), name, c.n
		case tar.TypeSymlink:
			e.kind, e.target = 'l', h.Linkname
		case tar.TypeLink:
			e.kind, e.target = 'h', strings.Trim(path.Clean("/"+h.Linkname), "/")
		case tar.TypeChar:
			e.kind, e.mode, e.dev = 'n', e.mode|0o020000, uint64(h.Devmajor)<<8|uint64(h.Devminor)
		default:
			continue
		}
		parents(p)
		tree[p] = e
	}
}

func addPath(from, to string) {
	check(filepath.WalkDir(from, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.Name() == ".DS_Store" || d.Name() == "__pycache__" {
			if d.IsDir() {
				return filepath.SkipDir
			}
			return nil
		}
		rel, _ := filepath.Rel(from, p)
		at := strings.Trim(path.Join(to, filepath.ToSlash(rel)), "/")
		if at == "" {
			return nil
		}
		at = real(at)
		i, err := d.Info()
		if err != nil {
			return err
		}
		e := &entry{mode: uint32(i.Mode().Perm()), mtime: i.ModTime().Unix()}
		switch {
		case d.IsDir():
			if old := tree[at]; old != nil && old.kind != 'f' {
				return nil
			}
			e.kind, e.mode = 'd', 0o755
		case i.Mode()&fs.ModeSymlink != 0:
			e.kind = 'l'
			if e.target, err = os.Readlink(p); err != nil {
				return err
			}
		case i.Mode().IsRegular():
			e.kind, e.size, e.file = 'f', uint64(i.Size()), p
		default:
			return nil
		}
		parents(at)
		tree[at] = e
		return nil
	}))
}

func check(err error) {
	if err != nil {
		log.Fatal("mkimage: ", err)
	}
}

func main() {
	out := flag.String("o", "", "image to write")
	drop := flag.String("drop", "", "paths to leave out, separated by commas")
	kernel := flag.String("flat", "", "kernel to turn into a flat file, instead of an image")
	whole := flag.String("lean", "", "kernel to make smaller, instead of an image")
	efi := flag.String("efi", "", "loader to turn into a program for the firmware")
	system := flag.String("system", "", "kernel to put into one file with the image that follows")
	version := flag.String("version", "", "with -system: its version")
	made := flag.Int64("made", time.Now().Unix(), "with -system: when its source was last changed, in seconds since 1970")
	options := flag.String("options", "", "with -system: options for the kernel")
	stick := flag.String("stick", "", "loader to put onto a stick with the system that follows")
	disk := flag.String("disk", "", "loader to put onto a disk with the system that follows")
	size := flag.Int64("size", 8, "with -disk: its size in GB")
	sector := flag.Int64("sector", 512, "with -disk: its sectors, 512 or 4096 bytes")
	update := flag.String("update", "", "key to sign the system that follows with, as an update")
	newkey := flag.Bool("newkey", false, "make a key to sign updates with")
	flag.Parse()
	switch {
	case *newkey:
		check(makeKey(*out))
		return
	case *update != "":
		replace(*out, func(f *os.File) error { return makeUpdate(f, *update, flag.Arg(0)) })
		return
	case *disk != "":
		replace(*out, func(f *os.File) error { return makeDisk(f, *disk, flag.Arg(0), *size<<30, *sector) })
		return
	case *efi != "":
		b, err := portable(*efi)
		check(err)
		if old, err := os.ReadFile(*out); err != nil || !bytes.Equal(old, b) {
			check(os.WriteFile(*out, b, 0o644))
		}
		return
	case *system != "":
		replace(*out, func(f *os.File) error { return wholeSystem(f, *system, flag.Arg(0), *version, *made, *options) })
		return
	case *stick != "":
		replace(*out, func(f *os.File) error { return makeStick(f, *stick, flag.Arg(0)) })
		return
	}
	if *whole != "" {
		lean(*whole, *out)
		return
	}
	if *kernel != "" {
		flat(*kernel, *out)
		return
	}
	for _, a := range flag.Args() {
		if from, to, ok := strings.Cut(a, "="); ok {
			addPath(from, to)
		} else {
			addTar(a)
		}
	}
	for _, d := range strings.Split(*drop, ",") {
		for p := range tree {
			if d != "" && (p == d || strings.HasPrefix(p, d+"/")) {
				delete(tree, p)
			}
		}
	}
	names := make([]string, 0, len(tree))
	for p, e := range tree {
		// A hard link whose file was replaced or dropped becomes nothing.
		if e.kind == 'h' && (tree[e.target] == nil || tree[e.target].kind != 'f') {
			continue
		}
		names = append(names, p)
	}
	// Folders before what they hold, hard links after all files.
	sort.Slice(names, func(i, j int) bool {
		a, b := tree[names[i]].kind == 'h', tree[names[j]].kind == 'h'
		if a != b {
			return b
		}
		return names[i] < names[j]
	})
	head := 16
	for _, p := range names {
		e := tree[p]
		if e.kind == 'l' || e.kind == 'h' {
			e.size = uint64(len(e.target))
		}
		head += (48 + len(p) + len(e.target) + 7) &^ 7
	}
	at := (uint64(head) + page - 1) &^ (page - 1)
	for _, p := range names {
		if e := tree[p]; e.kind == 'f' && e.size > 0 {
			e.offset = at
			at = (at + e.size + page - 1) &^ (page - 1)
		}
	}
	f, err := os.Create(*out + ".new")
	check(err)
	le := binary.LittleEndian
	b := append([]byte("FOSIMG1\x00"), make([]byte, 8)...)
	le.PutUint32(b[8:], uint32(len(names)))
	for _, p := range names {
		e := tree[p]
		h := make([]byte, 48)
		h[0] = e.kind
		le.PutUint16(h[2:], uint16(len(p)))
		le.PutUint32(h[4:], e.mode)
		le.PutUint32(h[8:], e.uid)
		le.PutUint32(h[12:], e.gid)
		le.PutUint64(h[16:], uint64(e.mtime))
		le.PutUint64(h[24:], e.size)
		le.PutUint64(h[32:], e.offset)
		le.PutUint64(h[40:], e.dev)
		h = append(append(h, p...), e.target...)
		for len(h)%8 != 0 {
			h = append(h, 0)
		}
		b = append(b, h...)
	}
	sum := crc32.New(crc32.MakeTable(crc32.Castagnoli)) // over everything: which image it is
	w := bufio.NewWriterSize(io.MultiWriter(f, sum), 1<<20)
	_, err = w.Write(b)
	check(err)
	pos := uint64(len(b))
	pad := func() {
		if n := -pos & (page - 1); n > 0 {
			_, err := w.Write(make([]byte, n))
			check(err)
			pos += n
		}
	}
	pad()
	open := map[string]*os.File{}
	for _, p := range names {
		e := tree[p]
		if e.kind != 'f' || e.size == 0 {
			continue
		}
		src := open[e.file]
		if src == nil {
			src, err = os.Open(e.file)
			check(err)
			if e.fileOffset > 0 {
				open[e.file] = src
			}
		}
		n, err := io.Copy(w, io.NewSectionReader(src, e.fileOffset, int64(e.size)))
		check(err)
		if uint64(n) != e.size {
			log.Fatalf("mkimage: %s became shorter", p)
		}
		if e.fileOffset == 0 {
			src.Close()
		}
		pos += e.size
		pad()
	}
	check(w.Flush())
	_, err = f.WriteAt(le.AppendUint32(nil, max(sum.Sum32(), 1)), 12)
	check(err)
	check(f.Close())
	check(os.Rename(*out+".new", *out))
	log.SetFlags(0)
	log.Printf("%s: %d entries, %d MB", *out, len(names), pos>>20)
}
