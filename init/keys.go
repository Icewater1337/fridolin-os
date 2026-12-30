package main

import (
	"fmt"
	"io"
	"os"
	"strings"

	"fridolin-os/parts"
)

// layouts gives the keyboard layout that is used, and all there are.
func layouts() (now string, all []string) {
	b, _ := os.ReadFile("/dev/keys")
	if l := strings.Fields(string(b)); len(l) > 0 {
		return l[0], l[1:]
	}
	return "", nil
}

// setOption keeps an option for the kernel on the disk: it counts from the next
// start on.
func setOption(state interface {
	io.ReaderAt
	io.WriterAt
}, name, value string) error {
	l := strings.Fields(parts.ReadOptions(state))
	n := 0
	for _, w := range l {
		if !strings.HasPrefix(w, name+"=") {
			l[n] = w
			n++
		}
	}
	return parts.WriteOptions(state, strings.Join(append(l[:n], name+"="+value), " "))
}

// keysMain is "sys keys": says or changes the layout, now and for later starts.
func keysMain(w []string) error {
	if len(w) == 0 {
		now, all := layouts()
		fmt.Printf("%s, of %s\n", now, strings.Join(all, ", "))
		return nil
	}
	if err := os.WriteFile("/dev/keys", []byte(w[0]), 0); err != nil {
		_, all := layouts()
		return fmt.Errorf("there are the layouts %s", strings.Join(all, ", "))
	}
	if ownSlot() < 0 {
		return nil // no disk to keep it on
	}
	state, _, err := openPart(ours + "state")
	if err != nil {
		return err
	}
	defer state.Close()
	if err := setOption(state, "keys", w[0]); err != nil {
		return err
	}
	return state.Sync()
}
