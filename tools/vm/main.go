// vm boots the system in QEMU and ends with the result of its job.
//
//	vm -net user -disk FILE     the whole system, with a shell on this terminal
//	vm -job 'command' -time 60  runs only a command, 124 when time is up
//	vm -up -job 'command' ...   the same in the whole system
//	vm -job ... -peer 'command' -cable loss=2
//	                            with a second machine at the other end of a
//	                            network cable that loses packets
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
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// amd says whether this is one of AMD's processors that runs virtual machines.
func amd() bool {
	b, _ := os.ReadFile("/proc/cpuinfo")
	return slices.Contains(strings.Fields(string(b)), "svm")
}

// qemuVersion is 902 for 9.2, 0 if it does not say.
func qemuVersion() int {
	b, _ := exec.Command("qemu-system-x86_64", "--version").Output()
	var major, minor int
	_, after, _ := strings.Cut(string(b), "version ")
	fmt.Sscanf(after, "%d.%d", &major, &minor)
	return major*100 + minor
}

func main() {
	arch := flag.String("arch", "amd64", "amd64 or arm64")
	job := flag.String("job", "", "shell command to run instead of a login shell")
	up := flag.Bool("up", false, "with -job: start the whole system first")
	limit := flag.Int("time", 0, "seconds until the machine is stopped, 0 for never")
	cpus := flag.Int("cpus", 2, "processors of the machine")
	var disks list
	flag.Var(&disks, "disk", "file to use as a disk, made with 4 GB if missing; may be given several times")
	cutMB := flag.Int("cutdisk", 0, "megabytes of a disk whose power can be cut (see cut.go); 0 for none")
	lies := flag.Int("lies", 0, "every how manieth time that disk says that things are safe when they are not; 0 for never")
	delay := flag.Int("cutdelay", 500, "microseconds each request to that disk may take")
	mem := flag.String("mem", "3G", "memory of the machine")
	usual := "out"
	if d := os.Getenv("FOS_OUT"); d != "" {
		usual = d // so the checks can use a copy while the next kernel is built
	}
	out := flag.String("out", usual, "folder with the kernel and the program image")
	image := flag.String("image", "", "program image, instead of the usual one in that folder")
	more := flag.String("append", "", "more options for the kernel")
	card := flag.String("net", "none", "network card: none, or as QEMU's -netdev takes it, such as user or user,hostfwd=tcp:127.0.0.1:8080-:80")
	line2 := flag.String("cable", "", "network card on a cable with these faults (see cable.go), such as perfect or loss=2,delay=10; its other end is the outside world, or the -peer")
	peer := flag.String("peer", "", "shell command that a second machine runs at the other end of the cable")
	record := flag.String("record", "", "file for all packets of the network card, for tcpdump -r")
	slow := flag.Bool("emulate", false, "do not use the processor's own support for virtual machines")
	machines := flag.Bool("machines", false, "the system starts virtual machines of its own in there")
	monitor := flag.String("monitor", "none", "where QEMU takes commands, such as unix:FILE,server,nowait")
	raw := flag.Bool("raw", false, "show the firmware's messages too")
	uefi := flag.Bool("uefi", false, "start as a real computer does, from the first disk: firmware, our loader, our system")
	nvme := flag.Bool("nvme", false, "the disks are fast ones (NVMe), not virtual ones")
	sector := flag.Int("sector", 512, "bytes in a sector of the disks")
	stick := flag.String("stick", "", "with -uefi: a file to put in as a USB stick; the machine starts from it")
	screen := flag.Bool("screen", false, "with -uefi: a screen; -monitor takes pictures of it, with: screendump FILE")
	chip := flag.String("chip", "virtio-net-pci", "the kind of the network card; igb is a real one of Intel's")
	keys := flag.Bool("keys", false, "a USB keyboard behind a USB hub; -monitor types on it, with: sendkey KEY")
	again := flag.Bool("again", false, "the machine may start anew by itself; else that ends it")
	flag.Parse()

	var ending []func() error
	line := "init=/sbin/init"
	if *job != "" {
		line += " args="
		if *up {
			line += "up,"
		}
		line += "job," + base64.StdEncoding.EncodeToString([]byte(*job))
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
	if *machines && (accel != "kvm" || !amd()) {
		// QEMU plays an AMD processor completely, but with a thread for each of
		// ours it loses its own flags now and then when an interrupt ends a
		// machine: it goes on with half of the machine's state (seen in 11.2).
		accel, cpu = "tcg,thread=single", "max"
		if qemuVersion() < 902 {
			// Until it has page tables of its own, a machine there sees the memory of
			// ours: no wall, and nothing that a check could tell.
			fmt.Fprintln(os.Stderr, "vm: NOT POSSIBLE HERE: no processor with AMD-V, and QEMU keeps its emulated machines apart only from version 9.2 on")
			os.Exit(77)
		}
		fmt.Fprintln(os.Stderr, "vm: emulated, for want of a processor that lends its support")
	}
	if *uefi {
		*image = os.DevNull
	}
	if *image == "" {
		*image = *out + "/root-" + *arch + ".img"
	}
	// QEMU puts it below 2 GB there, together with the kernel, and says nothing
	// if it does not fit.
	if f, err := os.Stat(*image); err == nil && *arch == "amd64" && f.Size() > 1950<<20 {
		fmt.Fprintf(os.Stderr, "vm: %s has %d MB, more than QEMU's x86-64 machine takes\n", *image, f.Size()>>20)
		os.Exit(2)
	}
	args := []string{"-accel", accel, "-cpu", cpu, "-m", *mem, "-smp", strconv.Itoa(*cpus), "-kernel", *out + "/kernel-" + *arch, "-initrd", *image,
		"-append", line, "-no-reboot", "-display", "none", "-monitor", *monitor, "-nic", "none"}
	if *uefi {
		args = append(args[:slices.Index(args, "-kernel")], "-display", "none", "-monitor", *monitor, "-nic", "none", line)
		if !*again {
			args = append(args, "-no-reboot")
		}
		if *stick != "" {
			args = append(args, "-device", "qemu-xhci", "-drive", "if=none,id=stick,format=raw,readonly=on,file="+*stick, "-device", "usb-storage,drive=stick,bootindex=0")
		} else if err := startsFrom(disks, line); err != nil {
			fail(err)
		}
		args = append(args, firmware(*arch)...)
	}
	args = append(args, "-device", "virtio-rng-pci")
	common, at := len(args), slices.Index(args, line)
	// No start over the network: that would only cost time.
	nic := *chip + ",netdev=n0,romfile="
	netdev := func(id, what string) []string {
		kind, rest, _ := strings.Cut(what, ",")
		return []string{"-netdev", strings.TrimSuffix(kind+",id="+id+","+rest, ",")}
	}
	var second []string
	if *line2 != "" || *peer != "" {
		ends, f, err := startCable(*line2, strings.HasPrefix(*chip, "igb") || strings.HasPrefix(*chip, "e1000"))
		if err != nil {
			fail(err)
		}
		ending = append(ending, f)
		args = append(append(args, netdev("n0", ends[0])...), "-device", nic)
		if *peer != "" {
			second = append(netdev("n0", ends[1]), "-device", nic+",mac=52:54:00:12:34:57")
		} else {
			// The far end and the world meet in a hub.
			if *card == "none" {
				*card = "user"
			}
			for i, what := range []string{ends[1], *card} {
				id := fmt.Sprintf("far%d", i)
				args = append(append(args, netdev(id, what)...), "-netdev", fmt.Sprintf("hubport,id=hub%d,hubid=0,netdev=%s", i, id))
			}
		}
	} else if *card != "none" {
		args = append(append(args, netdev("n0", *card)...), "-device", nic)
	}
	if *cutMB > 0 {
		l, f, err := startCutDisk(*cutMB, *lies, time.Duration(*delay)*time.Microsecond)
		if err != nil {
			fail(err)
		}
		disks, ending = append(disks, l...), append(ending, f)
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
		kind := fmt.Sprintf("virtio-blk-pci,drive=d%d,logical_block_size=%d,physical_block_size=%d", i, *sector, *sector)
		if *nvme {
			kind = fmt.Sprintf("nvme,serial=d%d,drive=d%d,logical_block_size=%d,physical_block_size=%d", i, i, *sector, *sector)
		}
		args = append(args, "-drive", fmt.Sprintf("if=none,id=d%d,format=raw,discard=unmap,file=%s", i, d), "-device", kind)
	}
	if *record != "" {
		args = append(args, "-object", "filter-dump,id=record,netdev=n0,file="+*record)
		if *line2 != "" && *peer == "" {
			// What arrives beyond the cable, too.
			args = append(args, "-object", "filter-dump,id=record2,netdev=far1,file="+*record+".far")
		}
	}
	bin, machine := "qemu-system-x86_64", []string{"-M", "q35", "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04"}
	if *arch == "arm64" {
		bin, machine = "qemu-system-aarch64", []string{"-M", "virt,gic-version=3"}
		if *uefi {
			machine[1] += ",acpi=off" // then the firmware gives the device tree
		}
	}
	args = append(args, machine...)
	if *screen {
		args = append(args, "-device", "VGA")
	}
	if *keys {
		if *stick == "" {
			args = append(args, "-device", "qemu-xhci")
		}
		args = append(args, "-device", "usb-hub,port=1,id=hub", "-device", "usb-kbd,port=1.2,id=keyboard")
	}
	if *uefi {
		args[at] = "-nodefaults" // that was only the place of the options
	}
	if second != nil {
		// The same system, with a job of its own and what it says marked.
		second = append(append([]string{}, args[:common]...), append(second, machine...)...)
		second[at] = "init=/sbin/init args=job," + base64.StdEncoding.EncodeToString([]byte(*peer)) + " " + *more
		c := exec.Command(bin, append(second, "-serial", "stdio")...)
		out, err := c.StdoutPipe()
		if err == nil {
			err = c.Start()
		}
		if err != nil {
			fail(err)
		}
		go func() {
			s := bufio.NewScanner(out)
			for on := *raw || *arch != "amd64"; s.Scan(); {
				if on = on || strings.Contains(s.Text(), "fridolin-os kernel"); on {
					fmt.Println("peer|", s.Text())
				}
			}
		}()
		ending = append(ending, func() error { c.Process.Kill(); return c.Wait() })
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
	if (*arch == "amd64" || *uefi) && !*raw {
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
	// The kernel's last line says how it ended. Without one the machine fell
	// over, whatever QEMU says.
	var tail last
	io.Copy(io.MultiWriter(os.Stdout, &tail), r)
	err = c.Wait()
	var e *exec.ExitError
	if errors.As(err, &e) {
		w, ok := e.Sys().(syscall.WaitStatus)
		crashed = ok && w.Signaled() && w.Signal() == syscall.SIGABRT
	}
	for _, f := range ending {
		f()
	}
	if expired {
		fmt.Printf("\nvm: stopped after %d seconds\n", *limit)
		os.Exit(124)
	}
	if e != nil {
		code := e.ExitCode()
		if *arch == "amd64" && code > 0 {
			code >>= 1 // the debug port reports twice the value plus one
		}
		os.Exit(code)
	}
	if err != nil {
		fail(err)
	}
	code := 125
	if i := bytes.LastIndex(tail.b, []byte("power off (")); i >= 0 {
		fmt.Sscanf(string(tail.b[i:]), "power off (%d)", &code)
	} else {
		fmt.Println("\nvm: the machine ended without a word")
	}
	os.Exit(code)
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
