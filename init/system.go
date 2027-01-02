package main

import (
	"cmp"
	"compress/gzip"
	"encoding/json"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"
	"unsafe"
)

// The system of a bucket is its own: what root installs in there stays. It lies on
// the bucket's disk, in the volume "system", and takes hardly any room, as its files
// have the contents of those of the system outside (kernel/src/fs/store/file.rs) until
// somebody changes them. Nothing is copied, and all buckets still share the memory for
// programs.
//
// After an update the system outside is another one. Then what nobody has touched in
// here becomes the new one's, and what somebody changed, added or deleted stays so.
// For that there is a list of what was put there.

const (
	systemVolume = "system"
	laidList     = "/var/lib/fridolin-os/laid" // in the bucket

	kinds = syscall.S_IFMT

	lend = 0xf701 // ioctl: this file gets the contents of a file of the system outside
	lent = 0xf702 // whose contents it has: the image, and the first page in there
)

// laid is one thing that was put there.
type laid struct {
	Path string    `json:"p"`
	Mode uint32    `json:"m"` // and what it is
	User uint32    `json:"u,omitempty"`
	Team uint32    `json:"g,omitempty"`
	Time int64     `json:"t,omitempty"`
	Link string    `json:"l,omitempty"` // where a symbolic link leads; for a file, the other name that it has
	Page [2]uint32 `json:"n,omitempty"` // of a file: as with lent
	Size int64     `json:"s,omitempty"`
	Dev  uint64    `json:"d,omitempty"`
}

// ownSystem makes the system on the bucket's disk the root of everything. Without one
// the bucket runs with that in memory, where every change is gone after a restart.
func ownSystem() {
	const at = "/system"
	if !mounted(at) {
		return
	}
	began := time.Now()
	news, err := layAll(at)
	if err == nil {
		err = store("root " + at)
	}
	if err != nil {
		say("the bucket has no system of its own: %v", err)
		return
	}
	for i := range places {
		if places[i].at == at {
			places[i].at = "/"
		}
	}
	if news != "" {
		say("%s in %d ms", news, time.Since(began).Milliseconds())
	}
}

// layAll has everything of the system outside below at, which a former start may have
// done. It returns what there was to do.
func layAll(at string) (string, error) {
	now := lentTo("/sbin/init")
	if now == [2]uint32{} {
		return "", errors.New("the system has no image")
	}
	old, err := readLaid(at + laidList)
	fresh := errors.Is(err, os.ErrNotExist)
	if err != nil && !fresh {
		say("the list of the system's files: %v", err) // then what is there counts as changed
	}
	if len(old) > 0 && old[0].Page[0] == now[0] {
		return "", nil
	}
	all, err := systemTree()
	if err != nil {
		return "", err
	}
	all[0].Page = now // the folder itself stands for the whole
	l := layer{at: at, old: byPath(old), new: byPath(all), fresh: fresh, now: now[0]}
	if err := l.renew(all); err != nil {
		return "", err
	}
	syscall.Sync()
	if err := writeLaid(at+laidList, all); err != nil {
		return "", err
	}
	if l.fresh {
		return "a system of its own is laid", nil
	}
	return "its system is now the new one", nil
}

// systemTree lists the system outside, folders before what they hold.
func systemTree() (all []laid, err error) {
	var here syscall.Stat_t // the disk, so to say
	if err := syscall.Lstat("/", &here); err != nil {
		return nil, err
	}
	names := map[uint64]string{} // files with several
	err = filepath.WalkDir("/", func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		var st syscall.Stat_t
		if err := syscall.Lstat(p, &st); err != nil {
			return err
		}
		if p == "/system" {
			return fs.SkipDir
		}
		x := laid{Path: p, Mode: st.Mode, User: st.Uid, Team: st.Gid, Time: st.Mtim.Nano()}
		if st.Dev != here.Dev { // something else is mounted there
			x.Mode = syscall.S_IFDIR | 0o755
			all = append(all, x)
			return fs.SkipDir
		}
		switch st.Mode & kinds {
		case syscall.S_IFLNK:
			x.Link, err = os.Readlink(p)
		case syscall.S_IFREG:
			if st.Nlink > 1 {
				if x.Link = names[st.Ino]; x.Link == "" {
					names[st.Ino] = p
				}
			}
			x.Size = st.Size
			if st.Size > 0 && x.Link == "" {
				x.Page = lentTo(p)
				if x.Page == [2]uint32{} {
					return nil // made since the start, so none of the system's
				}
			}
		case syscall.S_IFCHR, syscall.S_IFBLK:
			x.Dev = uint64(st.Rdev)
		case syscall.S_IFIFO, syscall.S_IFSOCK:
			return nil
		}
		all = append(all, x)
		return err
	})
	return all, err
}

// lentTo gives the image whose contents a file has, and the page in it. Nothing if it
// has its own.
func lentTo(p string) (l [2]uint32) {
	f, err := os.OpenFile(p, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return l
	}
	defer f.Close()
	syscall.Syscall(syscall.SYS_IOCTL, f.Fd(), lent, uintptr(unsafe.Pointer(&l)))
	return l
}

type layer struct {
	at       string
	old, new map[string]laid
	fresh    bool // nobody has used what is there
	now      uint32
}

func byPath(l []laid) map[string]laid {
	m := make(map[string]laid, len(l))
	for _, x := range l {
		m[x.Path] = x
	}
	return m
}

// renew brings what is there from the old list to the new one. After a power cut in the
// middle it does the rest.
func (l *layer) renew(all []laid) error {
	// What the new system does not have any more; folders after what they hold.
	var gone []string
	for p := range l.old {
		if _, ok := l.new[p]; !ok {
			gone = append(gone, p)
		}
	}
	slices.SortFunc(gone, func(a, b string) int { return len(b) - len(a) }) // a folder is shorter than what it holds
	for _, p := range gone {
		if there, same := l.look(p); there && same {
			os.Remove(l.at + p) // a folder with something in it stays
		}
	}
	var folders []laid
	for _, x := range all {
		if !l.fresh {
			if there, same := l.look(x.Path); there && !same || !there && l.old[x.Path].Path != "" {
				continue // changed in here, or deleted
			}
		}
		if err := l.lay(x); errors.Is(err, syscall.ENOTEMPTY) {
			say("%s stays a folder, as something is in there", x.Path)
		} else if err != nil {
			return &os.PathError{Op: "lay", Path: x.Path, Err: err}
		}
		if x.Mode&kinds == syscall.S_IFDIR {
			folders = append(folders, x)
		}
	}
	for _, x := range folders { // what was put into them has changed their times
		setTimes(l.at+x.Path, time.Unix(0, x.Time))
	}
	if l.fresh {
		return nil
	}
	return l.strays()
}

// look says whether something is at a place, and whether it is as it was laid: nobody
// needs it as it is now.
func (l *layer) look(p string) (there, same bool) {
	var st syscall.Stat_t
	if syscall.Lstat(l.at+p, &st) != nil {
		return false, false
	}
	x, ok := l.old[p]
	if !ok || x.Mode != st.Mode || x.User != st.Uid || x.Team != st.Gid {
		return true, false
	}
	switch st.Mode & kinds {
	case syscall.S_IFLNK:
		to, _ := os.Readlink(l.at + p)
		return true, to == x.Link
	case syscall.S_IFREG:
		of := lentTo(l.at + p)
		// Of another image than the list's: laid before the power went.
		return true, of == l.page(x) && (of != [2]uint32{} || st.Size == 0) || of[0] == l.now
	}
	return true, true
}

// page is that of a file, also under its other names.
func (l *layer) page(x laid) [2]uint32 {
	if x.Link != "" {
		return l.old[x.Link].Page
	}
	return x.Page
}

func (l *layer) lay(x laid) error {
	p, kind := l.at+x.Path, x.Mode&kinds
	is, err := os.Lstat(p)
	if err == nil && is.IsDir() != (kind == syscall.S_IFDIR) {
		err = os.Remove(p)
	}
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	if kind == syscall.S_IFDIR {
		if err := os.Mkdir(p, 0o755); err != nil && !errors.Is(err, os.ErrExist) {
			return err
		}
		return errors.Join(os.Lchown(p, int(x.User), int(x.Team)), syscall.Chmod(p, x.Mode&0o7777))
	}
	// Whole at another place, and there in one step: what is missing after a power cut
	// would count as deleted by somebody in here.
	n := l.at + "/.laid"
	os.Remove(n)
	defer os.Remove(n) // as another name of the same file it is still there
	if err := l.make(n, x); err != nil {
		return err
	}
	return os.Rename(n, p)
}
func (l *layer) make(n string, x laid) error {
	switch x.Mode & kinds {
	case syscall.S_IFLNK:
		if err := os.Symlink(x.Link, n); err != nil {
			return err
		}
		setTimes(n, time.Unix(0, x.Time))
		return os.Lchown(n, int(x.User), int(x.Team))
	case syscall.S_IFREG:
		if x.Link != "" {
			if of := lentTo(l.at + x.Link); of[0] != 0 && of == l.new[x.Link].Page && os.Link(l.at+x.Link, n) == nil {
				return nil
			}
			x.Path = x.Link // changed in here, or gone
		}
		f, err := os.OpenFile(n, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
		if err != nil {
			return err
		}
		defer f.Close()
		if x.Size > 0 {
			if err := lendTo(f, x.Path); err != nil {
				return err
			}
		}
	default:
		if err := syscall.Mknod(n, x.Mode, int(x.Dev)); err != nil {
			return err
		}
	}
	// The owner first: with a new one the special rights go.
	err := errors.Join(os.Lchown(n, int(x.User), int(x.Team)), syscall.Chmod(n, x.Mode&0o7777))
	setTimes(n, time.Unix(0, x.Time))
	return err
}

func lendTo(f *os.File, from string) error {
	s, err := os.Open(from)
	if err != nil {
		return err
	}
	defer s.Close()
	if _, _, e := syscall.Syscall(syscall.SYS_IOCTL, f.Fd(), lend, s.Fd()); e != 0 {
		return e
	}
	return nil
}

// strays looks for files that still have the contents of the old image: with other
// rights, or at another place than where they were laid. They get those of the new one.
func (l *layer) strays() error {
	places := map[[2]uint32]string{}
	for p, x := range l.old {
		if x.Page != [2]uint32{} && p != "/" {
			places[x.Page] = p
		}
	}
	return filepath.WalkDir(l.at, func(p string, d fs.DirEntry, err error) error {
		if err != nil || !d.Type().IsRegular() {
			return err
		}
		of := lentTo(p)
		if of == [2]uint32{} || of[0] == l.now {
			return nil
		}
		x, ok := l.new[cmp.Or(places[of], strings.TrimPrefix(p, l.at))]
		if x.Link != "" && x.Mode&kinds == syscall.S_IFREG {
			x = l.new[x.Link]
		}
		if !ok || x.Size == 0 || x.Mode&kinds != syscall.S_IFREG {
			say("%s was a file of the system before the update, and there is no such file any more", strings.TrimPrefix(p, l.at))
			return os.Remove(p)
		}
		f, err := os.OpenFile(p, os.O_WRONLY|syscall.O_NOFOLLOW, 0)
		if err != nil {
			return err
		}
		defer f.Close()
		err = lendTo(f, x.Path)
		setTimes(p, time.Unix(0, x.Time))
		return err
	})
}

func readLaid(p string) (l []laid, err error) {
	f, err := os.Open(p)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	z, err := gzip.NewReader(f)
	if err == nil {
		err = json.NewDecoder(z).Decode(&l)
	}
	return l, err
}
func writeLaid(p string, l []laid) error {
	if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
		return err
	}
	f, err := os.CreateTemp(filepath.Dir(p), ".laid")
	if err != nil {
		return err
	}
	defer f.Close()
	z, _ := gzip.NewWriterLevel(f, gzip.BestSpeed)
	if err := errors.Join(json.NewEncoder(z).Encode(l), z.Close(), f.Sync()); err != nil {
		return err
	}
	return os.Rename(f.Name(), p)
}

// trust has a certificate among those that programs in here believe, in place of the one
// of the last start.
func trust(cert string) {
	const begin, end = "\n# of this bucket, new with each start\n", "# the end of it\n"
	b, err := os.ReadFile(ownBundle)
	if err != nil {
		return
	}
	s := string(b)
	if i := strings.Index(s, begin); i >= 0 {
		if j := strings.Index(s[i:], end); j >= 0 {
			s = s[:i] + s[i+j+len(end):]
		}
	}
	if os.WriteFile(ownBundle+".new", []byte(s+begin+strings.TrimSpace(cert)+"\n"+end), 0o644) == nil {
		os.Rename(ownBundle+".new", ownBundle)
	}
}

// asBucketMain is "as-bucket": it runs a command in such a system, without a machine
// around it. For tests, also where no machine in the machine is possible.
// usage: as-bucket [-disk NAME] COMMAND…
func asBucketMain(args []string) int {
	if len(args) > 1 && args[0] == "-disk" {
		dataDisk, dataStore, args = args[1], args[1], args[2:]
	}
	if len(args) == 0 || os.Getuid() != 0 {
		return complain("as-bucket [-disk NAME] COMMAND…, as root")
	}
	mountHome()
	settle(wish{Name: "bucket", CA: "none"})
	name, err := find(args[0], []string{"PATH=" + path})
	if err == nil {
		go reap()
		startInside()
		var end chan int
		if end, _, err = startAs(name, args, &os.ProcAttr{Env: os.Environ(), Files: []*os.File{os.Stdin, os.Stdout, os.Stderr}}); err == nil {
			code := <-end
			stopServices()
			return code
		}
	}
	return complain("as-bucket: " + err.Error())
}
