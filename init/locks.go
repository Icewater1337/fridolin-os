package main

import (
	"bufio"
	"errors"
	"fmt"
	"os"
	"strings"
	"syscall"
	"time"
	"unsafe"

	"fridolin-os/parts"
)

// Encrypted data: the password is asked for at the console, before anything else
// happens. See parts/locks.go.

// hidden asks for something that is not shown while it is typed.
func hidden(f *os.File, in *bufio.Reader, what string) (string, error) {
	var t syscall.Termios
	mode := func(do uintptr) syscall.Errno {
		_, _, e := syscall.Syscall(syscall.SYS_IOCTL, f.Fd(), do, uintptr(unsafe.Pointer(&t)))
		return e
	}
	if mode(syscall.TCGETS) == 0 {
		was := t.Lflag
		t.Lflag &^= syscall.ECHO
		mode(syscall.TCSETS)
		defer func() {
			t.Lflag = was
			mode(syscall.TCSETS)
			fmt.Println()
		}()
	}
	fmt.Print(what)
	s, err := in.ReadString('\n')
	return strings.TrimRight(s, "\r\n"), err
}

// newPassword asks until it gets the same one twice.
func newPassword(f *os.File, in *bufio.Reader) (string, error) {
	for {
		a, err := hidden(f, in, "The new password, at least 8 characters: ")
		if err != nil {
			return "", err
		}
		if len([]rune(a)) < 8 {
			fmt.Println("That is too short.")
			continue
		}
		b, err := hidden(f, in, "And once more: ")
		if err != nil {
			return "", err
		}
		if a == b {
			return a, nil
		}
		fmt.Println("They were not the same.")
	}
}

// unlock gives the disk with the data itself: the same one if it is not encrypted.
func unlock(disk string) (string, error) {
	f, _, err := openPart("/dev/" + disk)
	if err != nil {
		return "", err
	}
	defer f.Close()
	l, err := parts.ReadLocks(f)
	if l == nil || err != nil {
		return disk, err
	}
	con, err := os.OpenFile("/dev/console", os.O_RDWR|syscall.O_NOCTTY, 0)
	if err != nil {
		return "", err
	}
	defer con.Close()
	in := bufio.NewReader(con)
	counts := notCounted()
	for {
		word, err := hidden(con, in, "\nThe data is encrypted. Password: ")
		if err != nil {
			// Ctrl-D, or no console for now. There is no way past this.
			time.Sleep(time.Second)
			continue
		}
		key, _, err := l.Key(word)
		if err == parts.ErrPassword {
			fmt.Println("That is not it.")
			continue
		}
		if err != nil {
			return "", err
		}
		counts()
		return disk + "-clear", openLocks(disk, l, key)
	}
}
func openLocks(disk string, l *parts.Locks, key []byte) error {
	return store(fmt.Sprintf("unlock %s %d %x", disk, l.First(), key))
}

// lock makes a part of a disk an encrypted one, with a new key. What was there is lost.
func lock(disk, password string) error {
	f, _, err := openPart("/dev/" + disk)
	if err != nil {
		return err
	}
	defer f.Close()
	store("lock " + disk) // from an attempt before
	// Nor may something of before look like locks.
	if _, err := f.WriteAt(make([]byte, parts.LocksLength), 0); err != nil {
		return err
	}
	if password == "" {
		return f.Sync()
	}
	l, key, err := parts.NewLocks()
	if err != nil {
		return err
	}
	return errors.Join(l.Set(0, password, key), l.Write(f, f.Sync), openLocks(disk, l, key))
}

// passwordMain is "sys password": another one, or one more.
func passwordMain(w []string) error {
	add := len(w) == 1 && w[0] == "add"
	if len(w) > 0 && !add {
		return errors.New(usage)
	}
	f, _, err := openPart("/dev/" + dataDisk)
	if err != nil {
		return err
	}
	defer f.Close()
	l, err := parts.ReadLocks(f)
	if err != nil {
		return err
	}
	if l == nil {
		return errors.New("the data is not encrypted. The installer can do that, on an empty disk")
	}
	in := bufio.NewReader(os.Stdin)
	word, err := hidden(os.Stdin, in, "The password up to now: ")
	if err != nil {
		return err
	}
	key, i, err := l.Key(word)
	if err != nil {
		return err
	}
	if add {
		if i = l.Free(); i < 0 {
			return errors.New("there are 8 passwords already")
		}
	}
	if word, err = newPassword(os.Stdin, in); err != nil {
		return err
	}
	return errors.Join(l.Set(i, word, key), l.Write(f, f.Sync))
}
