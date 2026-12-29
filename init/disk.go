package main

import (
	"errors"
	"os"
	"strings"
	"syscall"
)

// The data disk: the first one there is. It has one volume, "data", at /data.
const dataDisk = "vda"

func store(command string) error {
	return os.WriteFile("/dev/store", []byte(command), 0)
}

func openData() {
	if _, err := os.Stat("/dev/" + dataDisk); err != nil {
		say("no disk: everything is gone after switching off")
		return
	}
	err := store("open " + dataDisk)
	if err != nil {
		// Only a disk with nothing on it is formatted; the kernel makes sure.
		switch e := store("format " + dataDisk); {
		case errors.Is(e, syscall.EEXIST):
			say("the disk holds something that is not ours, or is damaged. It is left alone (%v)", err)
			return
		case e != nil:
			say("the disk cannot be formatted: %v", e)
			return
		}
		say("the empty disk is formatted")
		if err = store("open " + dataDisk); err != nil {
			say("the disk cannot be opened: %v", err)
			return
		}
	}
	if err := store("create " + dataDisk + ":data"); err != nil && !errors.Is(err, syscall.EEXIST) {
		say("no volume on the disk: %v", err)
	}
	os.MkdirAll("/data", 0o755)
	if err := store("mount " + dataDisk + ":data /data"); err != nil {
		say("the disk cannot be used: %v", err)
	}
}

func closeData() {
	if !mounted("/data") {
		return
	}
	os.Chdir("/")
	if err := store("unmount /data"); err != nil {
		say("the disk is still in use: %v", err)
	}
	if err := store("close " + dataDisk); err != nil {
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
