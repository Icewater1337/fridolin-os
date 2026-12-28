// init is the first program. In milestone 0 it runs one job, prints how it
// ended and switches the machine off:
//
//	init=/sbin/init args=run,/tests/check.sh     run a program
//	init=/sbin/init args=job,ZWNobyBoaQo=        run a shell command, in base64
//	init=/sbin/init                              a shell on the console
package main

import (
	"encoding/base64"
	"fmt"
	"os"
	"os/signal"
	"syscall"
)

func main() {
	env := []string{"PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "HOME=/root", "USER=root", "LANG=C.UTF-8", "TERM=xterm-256color"}
	args := os.Args[1:]
	run := len(args) > 1
	if run && args[0] == "job" {
		b, err := base64.StdEncoding.DecodeString(args[1])
		if err != nil {
			fmt.Println("init: job:", err)
			off(1)
		}
		args = []string{"/bin/bash", "-c", string(b)}
	} else if run {
		args = args[1:]
	} else {
		args = []string{"/bin/bash", "-l"}
	}
	// Ctrl-C belongs to the job. Caught, not ignored: the job would inherit that.
	signal.Notify(make(chan os.Signal, 1), syscall.SIGINT, syscall.SIGQUIT, syscall.SIGTSTP, syscall.SIGHUP)
	con, err := os.OpenFile("/dev/console", os.O_RDWR|syscall.O_NOCTTY, 0)
	if err != nil {
		con = os.Stdin
	}
	dir := "/root"
	if _, err := os.Stat(dir); err != nil {
		dir = "/"
	}
	p, err := os.StartProcess(args[0], args, &os.ProcAttr{
		Dir: dir, Env: env, Files: []*os.File{con, con, con},
		Sys: &syscall.SysProcAttr{Setsid: true, Setctty: true},
	})
	if err != nil {
		fmt.Println("init:", err)
		off(1)
	}
	for {
		var st syscall.WaitStatus
		pid, err := syscall.Wait4(-1, &st, 0, nil)
		if err == syscall.EINTR {
			continue
		}
		if err != nil {
			fmt.Println("init: wait:", err)
			off(1)
		}
		if pid != p.Pid {
			continue // an orphan
		}
		code := st.ExitStatus()
		if st.Signaled() {
			code = 128 + int(st.Signal())
		}
		if run {
			fmt.Printf("\nRESULT %d\n", code)
		}
		off(code)
	}
}

func off(code int) {
	const magic1, magic2, powerOff = 0xfee1dead, 672274793, 0x4321fedc
	syscall.RawSyscall6(syscall.SYS_REBOOT, magic1, magic2, powerOff, uintptr(code&0x7f), 0, 0)
	select {}
}
