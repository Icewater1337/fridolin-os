package main

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"unsafe"
)

// Called by its third name, bwrap, this puts a program into a cell of the
// kernel. The name and the options are those of bubblewrap, the usual tool for
// that on Linux, because programs know it: fridolin starts its brains with it.
// What the options describe is the same. Only the walls are others: the kernel
// has the cells built in, so a single call replaces all the steps bubblewrap
// needs, and no setup is ever half done. docs/CELLS.md has the rest.
//
// An option that is not known here is an error. A wall somebody asked for must
// not be missing without a word.

const cellCall = 20307 // kernel/src/cell.rs

// How many words follow an option. Those that every cell has anyway do nothing.
var cellOptions = map[string]int{
	"bind": 2, "bind-try": 2, "ro-bind": 2, "ro-bind-try": 2, "symlink": 2,
	"tmpfs": 1, "proc": 1, "dev": 1, "dir": 1, "remount-ro": 1, "uid": 1, "gid": 1, "chdir": 1,
	"setenv": 2, "unsetenv": 1, "clearenv": 0,
	"die-with-parent": 0, "unshare-net": 0, "share-net": 0, "unshare-all": 0,
	"unshare-user": 0, "unshare-user-try": 0, "disable-userns": 0, "assert-userns-disabled": 0,
	"unshare-pid": 0, "unshare-ipc": 0, "unshare-uts": 0, "unshare-cgroup": 0, "unshare-cgroup-try": 0,
	"new-session": 0, "as-pid-1": 0, "cap-drop": 1,
	// Ours.
	"tasks": 1, "memory": 1,
}

func enterCell(args []string) error {
	var spec, said []string // what the kernel gets, and where it comes from
	say := func(from string, words ...string) {
		spec, said = append(spec, strings.Join(words, "\x00")), append(said, from)
	}
	env := os.Environ()
	drop := func(name string) {
		var left []string
		for _, e := range env {
			if !strings.HasPrefix(e, name+"=") {
				left = append(left, e)
			}
		}
		env = left
	}
	net, chdir, user := true, "", ""
	for len(args) > 0 && strings.HasPrefix(args[0], "-") {
		name := strings.TrimPrefix(args[0], "--")
		if name == "" {
			args = args[1:]
			break
		}
		n, ok := cellOptions[name]
		if !ok || !strings.HasPrefix(args[0], "--") {
			return fmt.Errorf("unknown option %s", args[0])
		}
		if len(args) <= n {
			return fmt.Errorf("%s takes %d words", args[0], n)
		}
		v := args[1 : n+1]
		from := strings.Join(args[:n+1], " ")
		args = args[n+1:]
		switch name {
		case "setenv":
			drop(v[0])
			env = append(env, v[0]+"="+v[1])
			if v[0] == "USER" {
				user = v[1]
			}
		case "unsetenv":
			drop(v[0])
		case "clearenv":
			env = nil
		case "unshare-net", "unshare-all":
			net = false
		case "share-net":
			net = true
		case "die-with-parent":
			say(from, "with-parent")
		case "chdir":
			chdir = v[0]
		default:
			if n > 0 && name != "cap-drop" {
				say(from, append([]string{name}, v...)...)
			}
		}
	}
	if len(args) == 0 {
		return fmt.Errorf("no program to run")
	}
	if !net {
		say("--unshare-net", "no-net")
	}
	if chdir != "" {
		say("--chdir "+chdir, "chdir", chdir)
		drop("PWD")
		env = append(env, "PWD="+chdir)
	} else {
		if d := os.Getenv("HOME"); d != "" {
			say("HOME", "chdir-try", d)
		}
		if d, err := os.Getwd(); err == nil {
			say("the folder", "chdir-try", d)
		}
	}
	if user == "" {
		user = filepath.Base(args[0])
	}
	say("the name", "name", user)

	// Go raises the limit of open files for itself. The program gets the usual.
	var l syscall.Rlimit
	if syscall.Getrlimit(syscall.RLIMIT_NOFILE, &l) == nil {
		l.Cur = min(1024, l.Max)
		syscall.Setrlimit(syscall.RLIMIT_NOFILE, &l)
	}
	wrong, e := callCell(spec, args[0], args, env)
	switch {
	case e == syscall.EPERM:
		return fmt.Errorf("this is a cell already, and there are none within cells")
	case int(wrong) < len(said):
		return fmt.Errorf("%s: %v", said[wrong], e)
	}
	return fmt.Errorf("%s: %v", args[0], e)
}

// The call itself. It only comes back if it did not work, and then says which word
// was the wrong one.
func callCell(spec []string, program string, args, env []string) (uint32, error) {
	wrong := ^uint32(0)
	text := []byte(strings.Join(spec, "\x00") + "\x00")
	path, err := syscall.BytePtrFromString(program)
	if err != nil {
		return wrong, err
	}
	argv, err := syscall.SlicePtrFromStrings(args)
	if err != nil {
		return wrong, err
	}
	envp, err := syscall.SlicePtrFromStrings(env)
	if err != nil {
		return wrong, err
	}
	runtime.LockOSThread()
	_, _, e := syscall.RawSyscall6(cellCall, uintptr(unsafe.Pointer(&text[0])), uintptr(len(text)), uintptr(unsafe.Pointer(path)),
		uintptr(unsafe.Pointer(&argv[0])), uintptr(unsafe.Pointer(&envp[0])), uintptr(unsafe.Pointer(&wrong)))
	return wrong, e
}

func cellMain(args []string) int {
	if len(args) == 1 && args[0] == "--version" {
		fmt.Println("bubblewrap 0.11.0 (cells of fridolin-os)")
		return 0
	}
	fmt.Fprintf(os.Stderr, "bwrap: %v\n", enterCell(args))
	return 1
}
