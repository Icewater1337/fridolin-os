package main

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"os"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"unsafe"

	"fridolin-os/parts"
)

// The installer: what runs on the console when the system comes from a stick. All
// of it is in memory then, so the stick is not needed any more.
func installMain() int {
	in := bufio.NewReader(os.Stdin)
	ask := func(what string) string {
		fmt.Print(what)
		s, err := in.ReadString('\n')
		if err != nil {
			return "3"
		}
		return strings.TrimSpace(s)
	}
	for {
		layout, all := layouts()
		fmt.Printf("\nfridolin-os %s\n\nNothing on this computer has been changed.\n\n  1  install it on this computer\n  2  only look at it: a shell. Everything is gone after switching off\n  3  switch off\n  4  another keyboard layout, now %s\n\n", version(), layout)
		switch ask("> ") {
		case "1":
			err := install(ask, func() (string, error) { return newPassword(os.Stdin, in) })
			if err == nil {
				ask("\nThe system is installed. Take the stick out and press Enter: the computer starts anew. ")
				return 1 // what called us starts anew
			}
			fmt.Printf("\nNot installed: %v\n", err)
		case "2":
			return 2
		case "3":
			return 0
		case "4":
			if os.WriteFile("/dev/keys", []byte(ask("\nWhich one: "+strings.Join(all, ", ")+"? ")), 0) != nil {
				fmt.Println("That is none of them.")
			}
		}
	}
}

type found struct {
	name  string
	size  int64
	parts []parts.Part
}

// disks finds all that something can be installed on.
func disks() (l []found) {
	b, _ := os.ReadFile("/dev/store")
	var last string
	for _, x := range strings.Split(string(b), "\n") {
		f := strings.Fields(x)
		if len(f) < 4 || f[0] != "disk" {
			continue
		}
		// A partition has the name of its disk and a number.
		if last != "" && strings.HasPrefix(f[1], last) {
			continue
		}
		last = f[1]
		d := found{name: f[1]}
		n, _ := strconv.ParseInt(f[3], 10, 64)
		d.size = n * parts.Page
		if f, err := os.Open("/dev/" + d.name); err == nil {
			d.parts, _ = parts.ReadTable(f, d.size)
			f.Close()
		}
		// Not what we came from, should it be visible.
		if len(d.parts) == 2 && d.parts[1].Kind == parts.KindSystem {
			continue
		}
		l = append(l, d)
	}
	return l
}
func (d *found) has() string {
	if d.parts == nil {
		return "nothing that is known here"
	}
	var l []string
	for _, p := range d.parts {
		n := p.Name
		if n == "" {
			n = "without a name"
		}
		l = append(l, fmt.Sprintf("%s (%d MB)", n, p.Length>>20))
	}
	return strings.Join(l, ", ")
}

func install(ask func(string) string, secret func() (string, error)) error {
	l := disks()
	if len(l) == 0 {
		return errors.New("no disk is found")
	}
	fmt.Println("\nDisks:")
	for i, d := range l {
		fmt.Printf("  %d  %s, %d GB. On it: %s\n", i+1, d.name, d.size/1e9, d.has())
	}
	n, err := strconv.Atoi(ask("\nOn which one? (Enter: on none) "))
	if err != nil || n < 1 || n > len(l) {
		return errors.New("no disk was chosen")
	}
	d := l[n-1]
	system, err := os.Open("/dev/system")
	if err != nil {
		return err
	}
	defer system.Close()
	s, err := parts.ReadSystem(system)
	if err != nil {
		return err
	}
	keep := slices.ContainsFunc(d.parts, func(p parts.Part) bool { return p.Kind == parts.KindData })
	if keep {
		fmt.Print("\nfridolin-os is on this disk already.\n\n  1  only put the system there anew, and keep the data\n  2  erase everything\n\n")
		switch ask("> ") {
		case "1":
		case "2":
			keep = false
		default:
			return errors.New("nothing was chosen")
		}
	}
	password := ""
	if !keep {
		if ask(fmt.Sprintf("\nEverything on %s will be gone for ever. To go on, write ERASE: ", d.name)) != "ERASE" {
			return errors.New("it was not confirmed")
		}
		if d.parts, err = parts.ForDisk(d.size, s.Length); err != nil {
			return err
		}
	}
	if !keep {
		fmt.Print("\nThe data can be encrypted: then nobody can read it who takes the disk, or the\ncomputer. For that, somebody has to type a password here after every start, also\nafter a power cut. Until then nothing runs. Without the password the data is lost.\n\n  1  encrypt it\n  2  do not\n\n")
		for password == "" {
			w := ask("> ")
			if w == "2" {
				break
			}
			if w == "1" {
				if password, err = secret(); err != nil {
					return err
				}
			}
		}
	}
	return put(d, s, system, keep, password)
}

// put writes the system to a disk.
func put(d found, s *parts.System, system io.Reader, keep bool, password string) error {
	w, _, err := openPart("/dev/" + d.name)
	if err != nil {
		return err
	}
	defer w.Close()
	sector, err := number(w.File, 0x1268)
	if err != nil {
		return err
	}
	var loader, state, slot *parts.Part
	var data string
	for i, p := range d.parts {
		switch {
		case p.Kind == parts.KindESP && loader == nil:
			loader = &d.parts[i]
		case p.Kind == parts.KindState:
			state = &d.parts[i]
		case p.Kind == parts.KindSystem && slot == nil:
			slot = &d.parts[i]
		case p.Kind == parts.KindData:
			data = d.name + strconv.Itoa(i+1)
			if c := d.name[len(d.name)-1]; c >= '0' && c <= '9' {
				data = d.name + "p" + strconv.Itoa(i+1)
			}
		}
	}
	if loader == nil || state == nil || slot == nil || data == "" {
		return errors.New("the disk is divided in a way that is not ours")
	}
	b, err := os.ReadFile("/usr/lib/fridolin-os/loader.efi")
	if err != nil {
		return err
	}
	if !keep {
		// First nothing is there, then everything.
		if err := clearEnds(w, d.size); err != nil {
			return err
		}
		if err := parts.WriteTable(w, d.size, int64(sector), d.parts); err != nil {
			return err
		}
		// Options and versions of before lie where the new ones will: they must not come back.
		if _, err := w.WriteAt(make([]byte, state.Length), state.Start); err != nil {
			return err
		}
		if err := w.Sync(); err != nil {
			return err
		}
		if _, err := number(w.File, 0x125f); err != nil {
			return fmt.Errorf("the new partitions are not seen: %w", err)
		}
		if err := lock(data, password); err != nil {
			return fmt.Errorf("the place for the data cannot be encrypted: %w", err)
		}
		if password != "" {
			data += "-clear"
		}
		if err := store("format " + data + " erase"); err != nil {
			return fmt.Errorf("the place for the data cannot be made: %w", err)
		}
	}
	into := func(p *parts.Part) piece { return piece{w, p.Start} }
	if err := parts.WriteState(into(state), parts.State{Trial: -1, Failed: -1}); err != nil {
		return err
	}
	if err := parts.WriteState(into(state), parts.State{Number: 1, Trial: -1, Failed: -1}); err != nil {
		return err
	}
	options := ""
	if layout, all := layouts(); len(all) > 0 {
		options = "keys=" + layout
		if keep && layout == all[0] { // nobody chose one now
			for _, x := range strings.Fields(parts.ReadOptions(into(state))) {
				if strings.HasPrefix(x, "keys=") {
					options = x
				}
			}
		}
	}
	if err := parts.WriteOptions(into(state), options); err != nil {
		return err
	}
	if _, err := parts.PutSystem(into(slot), system, parts.Rules{Arch: archNumber(), Room: slot.Length, Unsigned: true, Tell: progress()}); err != nil {
		return err
	}
	for i, p := range d.parts {
		if p.Kind == parts.KindSystem && &d.parts[i] != slot {
			if _, err := w.WriteAt(make([]byte, parts.Page), p.Start); err != nil {
				return err
			}
		}
	}
	if err := parts.WriteESP(w, *loader, int64(sector), parts.LoaderName(s.Arch), b); err != nil {
		return err
	}
	return w.Sync()
}

// A piece of a disk.
type piece struct {
	disk part
	at   int64
}

func (p piece) ReadAt(b []byte, at int64) (int, error)  { return p.disk.ReadAt(b, p.at+at) }
func (p piece) WriteAt(b []byte, at int64) (int, error) { return p.disk.WriteAt(b, p.at+at) }
func (p piece) Sync() error                             { return p.disk.Sync() }

func clearEnds(w part, size int64) error {
	b := make([]byte, 1<<20)
	if _, err := w.WriteAt(b, 0); err != nil {
		return err
	}
	_, err := w.WriteAt(b, size&^(parts.Page-1)-int64(len(b)))
	return err
}

// number asks a disk something that has a number for an answer.
func number(f *os.File, what uintptr) (int, error) {
	n := uint32(0)
	_, _, e := syscall.Syscall(syscall.SYS_IOCTL, f.Fd(), what, uintptr(unsafe.Pointer(&n)))
	if e != 0 {
		return 0, e
	}
	return int(n), nil
}
