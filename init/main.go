// init is the first program. It brings the system up and keeps it running:
// the data disk, the network, the clock, the services and the console.
//
//	init=/sbin/init                              the whole system, and a shell on the console
//	init=/sbin/init args=up,job,ZWNobyBoaQo=     the whole system, then a shell command in base64; off with its result
//	init=/sbin/init args=job,ZWNobyBoaQo=        only that command: what most checks use
//	init=/sbin/init args=shell                   only a shell
//	init=/sbin/init args=bucket                  the inside of a bucket
//
// Called by another name it is something else: sys tells the running one what to
// do, bwrap starts a program in a cell, machine is one bucket, buckets the
// service that keeps them, sbx the command for that, sudo only works in one.
package main

import (
	"encoding/base64"
	"fmt"
	"net"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"
)

func main() {
	switch filepath.Base(os.Args[0]) {
	case "bwrap":
		os.Exit(cellMain(os.Args[1:]))
	case "machine":
		os.Exit(machineMain(os.Args[1:]))
	case "pc":
		os.Exit(pcMain(os.Args[1:]))
	case "pcs":
		os.Exit(pcsMain(os.Args[1:]))
	case "pc-machine":
		os.Exit(pcMachineMain(os.Args[1:]))
	case "buckets":
		os.Exit(bucketsMain(os.Args[1:]))
	case "sbx":
		os.Exit(sbxMain(os.Args[1:]))
	case "as-bucket":
		os.Exit(asBucketMain(os.Args[1:]))
	case "sudo":
		os.Exit(sudoMain(os.Args[1:]))
	case "images":
		os.Exit(imagesMain(os.Args[1:]))
	case "docker":
		os.Exit(dockerMain(os.Args[1:]))
	case "docker-compose":
		os.Exit(composeMain(os.Args[1:]))
	case "fridolin-update":
		os.Exit(fridolinUpdateMain(os.Args[1:]))
	case "install":
		os.Exit(installMain())
	}
	if os.Getpid() != 1 || filepath.Base(os.Args[0]) == "sys" {
		os.Exit(ask(os.Args[1:]))
	}
	// Ctrl-C belongs to the job. Caught, not ignored: what we start would
	// inherit that.
	signal.Notify(make(chan os.Signal, 1), syscall.SIGINT, syscall.SIGQUIT, syscall.SIGTSTP, syscall.SIGHUP)
	args := os.Args[1:]
	whole := len(args) == 0 || args[0] == "up"
	if len(args) > 0 && args[0] == "up" {
		args = args[1:]
	}
	home := "/root"
	go reap()
	if len(args) > 0 && args[0] == "bucket" {
		bucketInside()
	}
	if whole {
		syscall.Sethostname([]byte("fridolin"))
		// Also while it waits for a password.
		term := make(chan os.Signal, 1)
		signal.Notify(term, syscall.SIGTERM, syscall.SIGINT)
		go func() { shutDown(0, <-term == syscall.SIGINT) }()
		if !fromStick() {
			openData()
		}
		if mounted("/data") {
			if os.MkdirAll("/data/root", 0o700) == nil {
				home = "/data/root"
			}
			startFridolin()
		}
		go network()
		go windows()
		go keepTime()
		if !fromStick() {
			startServices()
		}
		go listen()
		go proveWell()
	}
	if _, err := os.Stat(home); err != nil {
		home = "/"
	}
	env := []string{"PATH=" + path, "HOME=" + home, "USER=root", "LANG=C.UTF-8", "TERM=xterm-256color"}
	if len(args) > 1 {
		if args[0] == "job" {
			b, err := base64.StdEncoding.DecodeString(args[1])
			if err != nil {
				say("job: %v", err)
				off(1, false)
			}
			args = []string{"/bin/bash", "-c", string(b)}
		} else {
			args = args[1:]
		}
		code := onConsole(args, env, home)
		fmt.Printf("\nRESULT %d\n", code)
		shutDown(code, false)
	}
	if whole {
		say("switch off with: sys off")
	}
	for whole && fromStick() {
		switch code := onConsole([]string{"/usr/lib/fridolin-os/install"}, env, home); code {
		case 0, 1:
			shutDown(0, code == 1)
		}
		onConsole([]string{"/bin/bash", "-l"}, env, home)
	}
	for {
		began := time.Now()
		code := onConsole([]string{"/bin/bash", "-l"}, env, home)
		if !whole {
			off(code, false)
		}
		// Services go on without anybody at the console.
		if time.Since(began) < time.Second {
			time.Sleep(time.Second)
		}
	}
}

// windows: with the kernel's option window=17778:17777 what arrives at port 17778
// goes to 17777, a service that listens to nobody but this computer. For a virtual
// machine whose host lets in only itself (make fridolin), never for a real network.
func windows() {
	line, _ := os.ReadFile("/proc/cmdline")
	for _, w := range strings.Fields(string(line)) {
		from, to, ok := strings.Cut(strings.TrimPrefix(w, "window="), ":")
		if !ok || !strings.HasPrefix(w, "window=") {
			continue
		}
		l, err := net.Listen("tcp", ":"+from)
		if err != nil {
			say("%s: %v", w, err)
			continue
		}
		go func() {
			for {
				c, err := l.Accept()
				if err != nil {
					time.Sleep(100 * time.Millisecond)
					continue
				}
				go func() {
					in, err := net.Dial("tcp", "127.0.0.1:"+to)
					if err != nil {
						c.Close()
						return
					}
					splice(c, in)
				}()
			}
		}()
	}
}

const path = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

// onConsole runs a program with the console as its terminal, to its end.
func onConsole(args, env []string, dir string) int {
	con, err := os.OpenFile("/dev/console", os.O_RDWR|syscall.O_NOCTTY, 0)
	if err != nil {
		con = os.Stdin
	} else {
		defer con.Close()
	}
	end, _, err := start(args, &os.ProcAttr{
		Dir: dir, Env: env, Files: []*os.File{con, con, con},
		Sys: &syscall.SysProcAttr{Setsid: true, Setctty: true},
	})
	if err != nil {
		say("%v", err)
		return 127
	}
	return <-end
}

// ---- processes: the first program inherits all orphans, so only one place
// may wait for children ----

var children = struct {
	sync.Mutex
	ends map[int]chan int
	new  *sync.Cond
	over bool // the system switches off: nothing starts any more
}{ends: map[int]chan int{}}

func init() { children.new = sync.NewCond(&children) }

// start begins a program. Its exit status comes over the channel; killed by a
// signal counts as 128 and its number.
func start(args []string, a *os.ProcAttr) (chan int, int, error) { return startAs(args[0], args, a) }
func startAs(name string, args []string, a *os.ProcAttr) (chan int, int, error) {
	children.Lock()
	defer children.Unlock()
	for children.over {
		children.new.Wait() // for ever
	}
	p, err := os.StartProcess(name, args, a)
	if err != nil {
		return nil, 0, err
	}
	pid := p.Pid
	p.Release()
	end := make(chan int, 1)
	children.ends[pid] = end
	children.new.Signal()
	return end, pid, nil
}
func reap() {
	for {
		var st syscall.WaitStatus
		pid, err := syscall.Wait4(-1, &st, 0, nil)
		if err == syscall.EINTR {
			continue
		}
		children.Lock()
		if err != nil {
			// Nobody there. Until somebody is.
			for len(children.ends) == 0 {
				children.new.Wait()
			}
			children.Unlock()
			continue
		}
		if end, ok := children.ends[pid]; ok {
			delete(children.ends, pid)
			code := st.ExitStatus()
			if st.Signaled() {
				code = 128 + int(st.Signal())
			}
			end <- code
		}
		children.Unlock()
	}
}

// ---- the end ----

var ending sync.Mutex // taken once and never given back

// shutDown ends everything in order: services, all other programs, the disk.
func shutDown(code int, again bool) {
	ending.Lock()
	stopServices()
	// Not another shell at the console, for one: it would keep the disk busy.
	children.Lock()
	children.over = true
	children.Unlock()
	for _, s := range []syscall.Signal{syscall.SIGTERM, syscall.SIGKILL} {
		syscall.Kill(-1, s)
		for range 20 {
			if syscall.Kill(-1, 0) != nil {
				break
			}
			time.Sleep(50 * time.Millisecond)
		}
	}
	closeData()
	off(code, again)
}
func off(code int, again bool) {
	const magic1, magic2, powerOff, restart = 0xfee1dead, 672274793, 0x4321fedc, 0x01234567
	how := uintptr(powerOff)
	if again {
		how = restart
	}
	syscall.Sync()
	syscall.RawSyscall6(syscall.SYS_REBOOT, magic1, magic2, how, uintptr(code&0x7f), 0, 0)
	select {}
}

// say writes to the console.
func say(f string, a ...any) {
	fmt.Println("system: " + strings.TrimSpace(fmt.Sprintf(f, a...)))
}
