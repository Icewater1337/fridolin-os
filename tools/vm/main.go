// vm boots the system in QEMU and ends with the result of its job.
//
//	vm                          a shell on this terminal
//	vm -job 'command' -time 60  runs a command, 124 when time is up
package main

import (
	"bufio"
	"bytes"
	"encoding/base64"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"time"
)

func main() {
	arch := flag.String("arch", "amd64", "amd64 or arm64")
	job := flag.String("job", "", "shell command to run instead of a login shell")
	limit := flag.Int("time", 0, "seconds until the machine is stopped, 0 for never")
	cpus := flag.Int("cpus", 2, "processors of the machine")
	var disks list
	flag.Var(&disks, "disk", "file to use as a disk, made with 4 GB if missing; may be given several times")
	cutMB := flag.Int("cutdisk", 0, "megabytes of a disk whose power can be cut (see cut.go); 0 for none")
	lies := flag.Int("lies", 0, "every how manieth time that disk says that things are safe when they are not; 0 for never")
	delay := flag.Int("cutdelay", 500, "microseconds each request to that disk may take")
	mem := flag.String("mem", "3G", "memory of the machine")
	out := flag.String("out", "out", "folder with the kernel and the program image")
	more := flag.String("append", "", "more options for the kernel")
	slow := flag.Bool("emulate", false, "do not use the processor's own support for virtual machines")
	monitor := flag.String("monitor", "none", "where QEMU takes commands, such as unix:FILE,server,nowait")
	raw := flag.Bool("raw", false, "show the firmware's messages too")
	flag.Parse()

	line := "init=/sbin/init"
	if *job != "" {
		line += " args=job," + base64.StdEncoding.EncodeToString([]byte(*job))
	} else if w, h, ok := termSize(); ok {
		line += fmt.Sprintf(" term=%dx%d", w, h)
	}
	if *more != "" {
		line += " " + *more
	}
	accel, cpu := "tcg,thread=multi", "max"
	if !*slow && *arch == runtime.GOARCH {
		if runtime.GOOS == "darwin" {
			accel, cpu = "hvf", "host"
		} else if f, err := os.OpenFile("/dev/kvm", os.O_RDWR, 0); err == nil {
			f.Close()
			accel, cpu = "kvm", "host"
		}
	}
	args := []string{"-accel", accel, "-cpu", cpu, "-m", *mem, "-smp", strconv.Itoa(*cpus), "-kernel", *out + "/kernel-" + *arch, "-initrd", *out + "/root-" + *arch + ".img",
		"-append", line, "-no-reboot", "-display", "none", "-monitor", *monitor, "-nic", "none"}
	args = append(args, "-device", "virtio-rng-pci")
	end := func() error { return nil }
	if *cutMB > 0 {
		l, f, err := startCutDisk(*cutMB, *lies, time.Duration(*delay)*time.Microsecond)
		if err != nil {
			fail(err)
		}
		disks, end = append(disks, l...), f
	}
	for i, d := range disks {
		if !strings.HasPrefix(d, "nbd") {
			if _, err := os.Stat(d); errors.Is(err, os.ErrNotExist) {
				f, err := os.Create(d)
				if err == nil {
					err = f.Truncate(4 << 30) // takes no space until it is written to
					f.Close()
				}
				if err != nil {
					fail(err)
				}
			}
		}
		args = append(args, "-drive", fmt.Sprintf("if=none,id=d%d,format=raw,file=%s", i, d), "-device", fmt.Sprintf("virtio-blk-pci,drive=d%d", i))
	}
	bin := "qemu-system-x86_64"
	if *arch == "arm64" {
		bin = "qemu-system-aarch64"
		args = append(args, "-M", "virt,gic-version=3")
	} else {
		// The firmware's network boot would only cost time.
		args = append(args, "-M", "q35", "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04")
	}
	if *job == "" {
		args = append(args, "-chardev", "stdio,id=s,signal=off", "-serial", "chardev:s")
	} else {
		args = append(args, "-serial", "stdio")
	}
	c := exec.Command(bin, args...)
	c.Stderr = os.Stderr
	if *job == "" {
		c.Stdin = os.Stdin
		signal.Ignore(syscall.SIGINT, syscall.SIGQUIT, syscall.SIGTSTP)
	}
	pipe, err := c.StdoutPipe()
	if err != nil {
		fail(err)
	}
	if err := c.Start(); err != nil {
		fail(err)
	}
	expired := false
	if *limit > 0 {
		time.AfterFunc(time.Duration(*limit)*time.Second, func() {
			expired = true
			c.Process.Kill()
		})
	}
	quit := make(chan os.Signal, 1)
	signal.Notify(quit, syscall.SIGTERM, syscall.SIGHUP)
	if *job != "" {
		signal.Notify(quit, syscall.SIGINT)
	}
	go func() { <-quit; c.Process.Kill() }()

	r := bufio.NewReader(pipe)
	if *arch == "amd64" && !*raw {
		// Everything up to the kernel's first line is the firmware's.
		var head bytes.Buffer
		for !bytes.Contains(head.Bytes(), []byte("fridolin-os kernel")) {
			b, err := r.ReadByte()
			if err != nil {
				os.Stdout.Write(head.Bytes())
				break
			}
			head.WriteByte(b)
		}
		fmt.Print("fridolin-os kernel")
	}
	// ARM machines have no way to report a result, so it is read from the
	// kernel's last line.
	var tail last
	io.Copy(io.MultiWriter(os.Stdout, &tail), r)
	err = c.Wait()
	end()
	if expired {
		fmt.Printf("\nvm: stopped after %d seconds\n", *limit)
		os.Exit(124)
	}
	var e *exec.ExitError
	if errors.As(err, &e) {
		code := e.ExitCode()
		if *arch == "amd64" && code > 0 {
			code >>= 1 // the debug port reports twice the value plus one
		}
		os.Exit(code)
	}
	if err != nil {
		fail(err)
	}
	if *arch == "arm64" {
		code := 125 // it ended without a word
		if i := bytes.LastIndex(tail.b, []byte("power off (")); i >= 0 {
			fmt.Sscanf(string(tail.b[i:]), "power off (%d)", &code)
		}
		os.Exit(code)
	}
}

// last keeps the end of what is written to it.
type last struct{ b []byte }

func (l *last) Write(b []byte) (int, error) {
	l.b = append(l.b, b...)
	if n := len(l.b) - 200; n > 0 {
		l.b = append(l.b[:0], l.b[n:]...)
	}
	return len(b), nil
}

type list []string

func (l *list) String() string { return strings.Join(*l, " ") }
func (l *list) Set(s string) error {
	*l = append(*l, s)
	return nil
}

func termSize() (int, int, bool) {
	c := exec.Command("stty", "size")
	c.Stdin = os.Stdin
	b, err := c.Output()
	var h, w int
	if err != nil {
		return 0, 0, false
	}
	if n, _ := fmt.Sscan(strings.TrimSpace(string(b)), &h, &w); n != 2 || h == 0 {
		return 0, 0, false
	}
	return w, h, true
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "vm:", err)
	os.Exit(125)
}
