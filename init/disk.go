package main

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
)

// The data disk: the partition for it on the disk that we were started from, else
// the first disk there is. It has one volume, "data", at /data. In a bucket it has
// others, see inside.go.
var dataDisk = "vda"
var dataStore = dataDisk // the same, or what is behind its encryption

func init() {
	if to, err := os.Readlink("/dev/ours/data"); err == nil {
		dataDisk = filepath.Base(to)
		dataStore = dataDisk
	}
}

type place struct{ volume, at string }

var places []place // what is mounted, in this order

func store(command string) error {
	return os.WriteFile("/dev/store", []byte(command), 0)
}

func openData() { openDisk([]place{{"data", "/data"}}) }
func openDisk(want []place) {
	if openStore() {
		mountAll(want)
	}
}
func openStore() bool {
	if _, err := os.Stat("/dev/" + dataDisk); err != nil {
		say("no disk: everything is gone after switching off")
		return false
	}
	var err error
	if dataStore, err = unlock(dataDisk); err != nil {
		say("the disk is left alone: %v", err)
		return false
	}
	if dataStore == dataDisk && ownSlot() >= 0 {
		say("the data is not encrypted")
	}
	err = store("open " + dataStore)
	if err != nil {
		// Only a disk with nothing on it is formatted; the kernel makes sure.
		switch e := store("format " + dataStore); {
		case errors.Is(e, syscall.EEXIST):
			say("the disk holds something that is not ours, or is damaged. It is left alone (%v)", err)
			return false
		case e != nil:
			say("the disk cannot be formatted: %v", e)
			return false
		}
		say("the empty disk is formatted")
		if err = store("open " + dataStore); err != nil {
			say("the disk cannot be opened: %v", err)
			return false
		}
	}
	return true
}
func mountAll(want []place) {
	for _, p := range want {
		v := dataStore + ":" + p.volume
		if p.volume == scratch {
			store("delete " + v) // new each time
		}
		if err := store("create " + v); err != nil && !errors.Is(err, syscall.EEXIST) {
			say("no volume on the disk: %v", err)
		}
		os.MkdirAll(p.at, 0o755)
		if err := store("mount " + v + " " + p.at); err != nil {
			say("the disk cannot be used: %v", err)
			continue
		}
		places = append(places, p)
	}
}

const scratch = "scratch" // the volume for what nobody misses

func closeData() {
	if len(places) == 0 {
		return
	}
	os.Chdir("/")
	endFridolin()
	for _, p := range slices.Backward(places) {
		if p.at == "/" { // in a bucket: what still runs is in there
			syscall.Sync()
			return
		}
		if err := store("unmount " + p.at); err != nil {
			say("the disk is still in use: %v", err)
		}
	}
	if err := store("close " + dataStore); err != nil {
		// Everything that was confirmed is safe anyway; so is the rest now.
		syscall.Sync()
		say("the disk is not closed: %v", err)
	}
}

func mounted(place string) bool {
	b, _ := os.ReadFile("/proc/mounts")
	for _, l := range strings.Split(string(b), "\n") {
		if f := strings.Fields(l); len(f) > 1 && f[1] == place {
			return true
		}
	}
	return false
}
