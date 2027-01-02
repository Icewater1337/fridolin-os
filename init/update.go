package main

import (
	"bytes"
	"errors"
	"fmt"
	"hash/crc32"
	"io"
	"net/http"
	"os"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"
	"time"

	"fridolin-os/parts"
)

// Updates of the system. It lies in one of two slots of the disk; an update goes
// into the other one and is on trial at the next start. When it has proved well
// the slot counts from then on, else the loader goes back to the one before. The
// fine print is in parts/.

// option gives a word of the kernel's command line: name=value, or "" if it is missing.
func option(name string) string {
	line, _ := os.ReadFile("/proc/cmdline")
	for _, w := range strings.Fields(string(line)) {
		if v, ok := strings.CutPrefix(w, name+"="); ok {
			return v
		}
	}
	return ""
}
func seconds(name string, usual int) time.Duration {
	if n, err := strconv.Atoi(option(name)); err == nil {
		usual = n
	}
	return time.Duration(usual) * time.Second
}

// ownSlot is the one we were started from, -1 if there are none.
func ownSlot() int {
	switch option("slot") {
	case "a":
		return 0
	case "b":
		return 1
	}
	return -1
}

// fromStick: all of the system is in memory, and no disk is ours to use.
func fromStick() bool {
	line, _ := os.ReadFile("/proc/cmdline")
	return slices.Contains(strings.Fields(string(line)), "stick")
}

const ours = "/dev/ours/"

var slotNames = [2]string{"system-a", "system-b"}

func archNumber() uint32 {
	if runtime.GOARCH == "arm64" {
		return 183
	}
	return 62
}

var standing atomic.Value // how that went, for people

// proveWell notes that this start went well: all services that are wanted have run
// for a while, and the data is there. A version on trial that does not get that
// far in time goes.
func proveWell() {
	me := ownSlot()
	if me < 0 {
		return
	}
	standing.Store(", just started")
	f, err := os.OpenFile(ours+"state", os.O_RDWR, 0)
	if err != nil {
		say("the state of the system: %v", err)
		return
	}
	defer f.Close()
	keepWords(f)
	s, err := parts.ReadState(f)
	if err != nil {
		say("%v; a new one is made", err)
		s = parts.State{Trial: -1, Failed: -1}
	}
	if s.Trial == me {
		standing.Store(", on trial")
	}
	if s.Failed < 0 && s.Current != me && s.Trial != me {
		// The loader gave up on it: it did not get this far several times in a row.
		s.Failed = s.Current
	}
	failed := s.Failed
	if failed >= 0 {
		say("the version in slot %c did not work. This is the one before", "ab"[failed&1])
	}
	long, most := seconds("well", 30), seconds("trial", 600)
	began, since := time.Now(), time.Now()
	for time.Since(since) < long {
		time.Sleep(time.Second)
		if wrong := notWell(); wrong != "" {
			since = time.Now()
			if s.Trial == me && time.Since(began) > most {
				say("this new version does not work here: %s. Back to the one before", wrong)
				s.Trial, s.Failed = -1, me
				if parts.WriteState(f, s) == nil && f.Sync() == nil {
					shutDown(0, true)
				}
				return
			}
		}
	}
	if s.Trial == me {
		say("the new version works")
	}
	// Meanwhile an update may have put a new version on trial.
	if lock, err := updating(true); err == nil {
		defer lock.Close()
	}
	if now, err := parts.ReadState(f); err == nil {
		s = now
	}
	if s.Trial == me {
		s.Trial = -1
	}
	if s.Trial < 0 {
		s.Failed = failed
	}
	s.Current, s.Starts = me, 0
	if err := errors.Join(parts.WriteState(f, s), f.Sync()); err != nil {
		say("the state of the system: %v", err)
		return
	}
	standing.Store(", works")
}

// notCounted takes back that this start counts, for as long as it waits for somebody:
// power cuts meanwhile do not speak against this version. It gives what makes the start
// count again.
func notCounted() func() {
	me := ownSlot()
	f, err := os.OpenFile(ours+"state", os.O_RDWR, 0)
	if err != nil || me < 0 {
		return func() {}
	}
	change := func(n int) {
		s, err := parts.ReadState(f)
		if err != nil {
			return
		}
		if s.Trial == me {
			s.Tries = max(0, s.Tries-n)
		} else {
			s.Starts = max(0, s.Starts+n)
		}
		parts.WriteState(f, s)
		f.Sync()
	}
	change(-1)
	return func() { change(1); f.Close() }
}

// updating is held by who changes the slots or what is known about them.
func updating(wait bool) (*os.File, error) {
	os.MkdirAll("/run/system", 0o755)
	lock, err := os.OpenFile("/run/system/update", os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	how := syscall.LOCK_EX
	if !wait {
		how |= syscall.LOCK_NB
	}
	if syscall.Flock(int(lock.Fd()), how) != nil {
		lock.Close()
		return nil, errors.New("another update is under way")
	}
	return lock, nil
}
func notWell() string {
	if !mounted("/data") {
		return "the data is not there"
	}
	services.Lock()
	defer services.Unlock()
	for _, s := range services.all {
		s.mu.Lock()
		pid, wanted, since := s.pid, s.wanted && s.sleeps == "", s.since
		s.mu.Unlock()
		if wanted && (pid == 0 || time.Since(since) < 5*time.Second) {
			return s.name + " does not run"
		}
	}
	return ""
}

// keepWords puts the last words of a kernel that broke where people look, once.
func keepWords(f *os.File) {
	b := make([]byte, 8*parts.Page)
	if _, err := f.ReadAt(b, parts.RecordAt); err != nil || string(b[:8]) != "FOSCRASH" {
		return
	}
	n := int(uint32(b[8]) | uint32(b[9])<<8 | uint32(b[10])<<16 | uint32(b[11])<<24)
	sum := uint32(b[12]) | uint32(b[13])<<8 | uint32(b[14])<<16 | uint32(b[15])<<24
	if n > len(b)-16 || crc32.Checksum(b[16:16+n], crc32.MakeTable(crc32.Castagnoli)) != sum {
		return
	}
	say("the kernel broke before this start; see: sys log crash")
	if mounted("/data") {
		if l, err := openLogAt(logPlace("crash")); err == nil {
			l.copy(io.MultiReader(strings.NewReader("found at "+time.Now().UTC().Format(time.DateTime)+"\n"), bytes.NewReader(b[16:16+n]), strings.NewReader("\n")))
			l.Close()
		} else {
			return
		}
		f.WriteAt(make([]byte, parts.Page), parts.RecordAt)
		f.Sync()
	}
}

// A device takes no order to write everything at a certain place, so each write is
// whole pages, and Sync asks the disk to keep them.
type part struct{ *os.File }

func openPart(name string) (part, int64, error) {
	f, err := os.OpenFile(name, os.O_RDWR, 0)
	if err != nil {
		return part{}, 0, err
	}
	n, err := f.Seek(0, io.SeekEnd)
	return part{f}, n, err
}

// updateMain is "sys update": it works in the program that was called and only then
// asks for a new start.
func updateMain(w []string) error {
	me := ownSlot()
	if me < 0 {
		return errors.New("this system does not come from a disk with two slots")
	}
	var from string
	var since int64
	var unsigned, later, older bool
	for _, x := range w {
		switch {
		case x == "unsigned":
			unsigned = true
		case x == "later":
			later = true
		case x == "older":
			older = true
		case from == "":
			from = x
		default:
			return errors.New(usage)
		}
	}
	if from == "" {
		return errors.New(usage)
	}
	lock, err := updating(false)
	if err != nil {
		return err
	}
	defer lock.Close()
	var r io.ReadCloser
	if strings.HasPrefix(from, "http://") || strings.HasPrefix(from, "https://") {
		a, err := http.Get(from)
		if err != nil {
			return err
		}
		if a.StatusCode != 200 {
			return fmt.Errorf("%s: %s", from, a.Status)
		}
		r = a.Body
	} else if r, err = os.Open(from); err != nil {
		return err
	}
	defer r.Close()
	state, _, err := openPart(ours + "state")
	if err != nil {
		return err
	}
	defer state.Close()
	other, room, err := openPart(ours + slotNames[1-me])
	if err != nil {
		return err
	}
	defer other.Close()
	if own, err := os.Open(ours + slotNames[me]); err == nil && !older {
		if s, err := parts.ReadSystem(own); err == nil {
			since = s.Made
		}
		own.Close()
	}
	// All of it is looked at before the other slot loses what is in it: that is the way
	// back until then.
	file, whole := r.(*os.File)
	if i, err := file.Stat(); !whole || err != nil || !i.Mode().IsRegular() {
		if file, err = fetch(r, room); err != nil {
			return err
		}
		defer file.Close()
	}
	slots := [2]parts.Slot{other, other} // the one in use is not touched
	keys, _ := os.ReadFile("/etc/system/update-keys")
	more, _ := os.ReadFile("/data/system/update-keys")
	rules := parts.Rules{Arch: archNumber(), Room: room, Keys: parts.Keys(string(keys) + "\n" + string(more)), Unsigned: unsigned, Since: since}
	if _, err := parts.Check(file, rules); err != nil {
		return err
	}
	if _, err := file.Seek(0, io.SeekStart); err != nil {
		return err
	}
	rules.Tell = progress()
	s, err := parts.Update(state, slots, me, file, rules, 2)
	if err != nil {
		return err
	}
	fmt.Printf("version %s is on trial from the next start on\n", s.Version)
	if later {
		return nil
	}
	fmt.Println("the machine starts anew")
	os.Exit(ask([]string{"reboot"}))
	return nil
}

// fetch puts an update into a file, next to the data.
func fetch(r io.Reader, most int64) (*os.File, error) {
	os.MkdirAll("/data/system", 0o755)
	f, err := os.CreateTemp("/data/system", "update-")
	if err != nil {
		return nil, err
	}
	os.Remove(f.Name()) // it goes with whoever has it open
	n, err := io.Copy(f, io.LimitReader(r, most+1))
	if err == nil && n > most {
		err = errors.New("that is too long for an update")
	}
	if err == nil {
		_, err = f.Seek(0, io.SeekStart)
	}
	if err != nil {
		f.Close()
		return nil, err
	}
	fmt.Printf("%d MB are here\n", n>>20)
	return f, nil
}

// progress says every now and then how far it is.
func progress() func(*parts.System, int64) {
	last := int64(-1)
	return func(s *parts.System, done int64) {
		if n := done * 10 / s.Length; n != last {
			last = n
			fmt.Printf("version %s: %d %% of %d MB\n", s.Version, n*10, s.Length>>20)
		}
	}
}

// version is what runs: the version in the slot, or none.
func version() string {
	name := "/dev/system"
	if me := ownSlot(); me >= 0 {
		name = ours + slotNames[me]
	}
	f, err := os.Open(name)
	if err != nil {
		return "from no disk"
	}
	defer f.Close()
	s, err := parts.ReadSystem(f)
	if err != nil {
		return "unknown"
	}
	if me := ownSlot(); me >= 0 {
		return fmt.Sprintf("%s in slot %c", s.Version, "ab"[me])
	}
	return s.Version + ", from a stick"
}
