// check runs the steps of tests/steps.txt, each in a virtual machine of its
// own, several at once, and ends with status 0 if all of them pass.
package main

import (
	"bufio"
	"cmp"
	"debug/elf"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
)

type step struct {
	name, command string
	seconds, cpus int
	disk          string // none, "disk" or "cutdisk"
	options       string // for the kernel
	chip          string // of the network card
	mem           string
	far           bool // a second machine at the other end of a cable
	machines      bool // it starts virtual machines of its own
}

func main() {
	arch := flag.String("arch", "amd64", "amd64 or arm64")
	runs := flag.Int("runs", 3, "runs of Claude Code in a row")
	jobs := flag.Int("j", 0, "machines at once, 0 for as many as fill half the processors")
	cpus := flag.Int("cpus", 2, "processors of each machine that does not say otherwise")
	mem := flag.String("mem", "2G", "memory of each machine")
	cuts := flag.Int("cuts", 200, "power cuts for the disk to survive")
	more := flag.String("append", "", "more options for the kernel")
	flag.Parse()
	only := flag.Args()
	if *jobs < 1 {
		*jobs = max(1, (runtime.NumCPU()/2+*cpus-1) / *cpus)
	}

	f, err := os.Open("tests/steps.txt")
	if err != nil {
		fail(err)
	}
	var steps []step
	r := strings.NewReplacer("@ARCH@", *arch, "@RUNS@", strconv.Itoa(*runs), "@TIME@", strconv.Itoa(90+15**runs),
		"@CUTS@", strconv.Itoa(*cuts), "@CUTTIME@", strconv.Itoa(60+*cuts/4))
	for s := bufio.NewScanner(f); s.Scan(); {
		w := strings.Fields(r.Replace(s.Text()))
		if len(w) < 3 || w[0][0] == '#' {
			continue
		}
		n, err := strconv.Atoi(w[1])
		if err != nil {
			fail(fmt.Errorf("steps.txt: %s: %w", w[0], err))
		}
		if len(only) == 0 || slices.Contains(only, w[0]) {
			own, disk, options, size, far, here, machines, chip := *cpus, "", *more, *mem, false, true, false, ""
			for ; len(w) > 2; w = append(w[:2], w[3:]...) {
				if c, ok := strings.CutPrefix(w[2], "cpus="); ok {
					if own, err = strconv.Atoi(c); err != nil {
						fail(fmt.Errorf("steps.txt: %s: %w", w[0], err))
					}
				} else if o, ok := strings.CutPrefix(w[2], "kernel:"); ok {
					options += " " + o
				} else if m, ok := strings.CutPrefix(w[2], "mem="); ok {
					size = m
				} else if c, ok := strings.CutPrefix(w[2], "chip="); ok {
					chip = c
				} else if w[2] == "amd64" || w[2] == "arm64" {
					here = w[2] == *arch
				} else if w[2] == "machines" {
					machines, here = true, here && *arch == "amd64"
				} else if w[2] == "far" {
					far = true
				} else if w[2] == "disk" || w[2] == "cutdisk" {
					disk = w[2]
				} else {
					break
				}
			}
			if !here {
				continue
			}
			// Shortly before its time is up, it says what everybody is doing.
			options += " dump=" + strconv.Itoa(max(n-8, 5))
			steps = append(steps, step{w[0], strings.Join(w[2:], " "), n, own, disk, options, chip, size, far, machines})
		}
	}
	if len(steps) == 0 {
		fail(fmt.Errorf("no such check: %v", only))
	}
	logs := filepath.Join("out", "check-"+*arch)
	if err := os.MkdirAll(logs, 0o755); err != nil {
		fail(err)
	}
	fmt.Printf("%d checks on %s, %d at once with %d processors each, logs in %s\n", len(steps), *arch, *jobs, *cpus, logs)
	var wait sync.WaitGroup
	var lock sync.Mutex
	slots := make(chan bool, *jobs)
	bad, not := 0, 0 // that failed, that this computer cannot do
	begin := time.Now()
	for _, s := range steps {
		wait.Add(1)
		places := 1
		if s.far {
			places = min(2, *jobs)
		}
		for range places {
			slots <- true
		}
		go func() {
			defer func() {
				for range places {
					<-slots
				}
				wait.Done()
			}()
			t := time.Now()
			name := filepath.Join(logs, s.name+".log")
			log, err := os.Create(name)
			if err != nil {
				fail(err)
			}
			defer log.Close()
			args := []string{"-arch", *arch, "-mem", s.mem, "-cpus", strconv.Itoa(s.cpus), "-append", s.options, "-time", strconv.Itoa(s.seconds), "-job", s.command}
			if s.disk == "cutdisk" {
				args = append(args, "-cutdisk", "64")
			} else if s.disk != "" {
				// An empty one each time.
				d := filepath.Join(logs, s.name+".disk")
				if err := os.Truncate(d, 0); err == nil {
					err = os.Truncate(d, 4<<30)
				}
				args = append(args, "-disk", d)
			}
			if s.machines {
				args = append(args, "-machines")
			}
			if s.chip != "" {
				args = append(args, "-chip", s.chip)
			}
			if s.far {
				args = append(args, "-cable", "perfect", "-peer", "python3 /tests/net.py far")
			}
			c := exec.Command("out/vm", args...)
			if own, ok := strings.CutPrefix(s.command, "host: "); ok {
				// Ends with an error of its own when it takes too long.
				a := strings.Fields(own)
				c = exec.Command(a[0], a[1:]...)
			}
			c.Stdout, c.Stderr = log, log
			err = c.Run()
			lock.Lock()
			defer lock.Unlock()
			took := time.Since(t).Seconds()
			if err == nil && summary(name) == "" {
				err = errors.New("no word of success")
			}
			if err == nil {
				how := ""
				if b, _ := os.ReadFile(name); strings.Contains(string(b), "vm: emulated") {
					how = " (emulated)"
				}
				fmt.Printf("ok    %-16s %5.0f s  %s%s\n", s.name, took, summary(name), how)
				return
			}
			var x *exec.ExitError
			if errors.As(err, &x) && x.ExitCode() == 77 {
				_, why, _ := strings.Cut(strings.TrimSpace(read(name)), "HERE: ")
				fmt.Printf("not   %-16s %5s    possible here: %s\n", s.name, "", why)
				not++
				return
			}
			bad++
			fmt.Printf("FAIL  %-16s %5.0f s  %v, see %s\n", s.name, took, err, name)
			// Its end, for where the file is not at hand.
			b, _ := os.ReadFile(name)
			l := strings.Split(strings.TrimSpace(string(b)), "\n")
			from := max(0, len(l)-120)
			for _, x := range l[:from] { // and before that, how far it came
				if regexp.MustCompile(`^(ok|FAIL|round|---) `).MatchString(x) {
					fmt.Printf("      | %.150s\n", x)
				}
			}
			for _, x := range l[from:] {
				fmt.Printf("      | %.300s\n", x)
			}
			names(string(b), *arch)
		}()
	}
	wait.Wait()
	if bad > 0 {
		fmt.Printf("CHECK FAIL: %d of %d\n", bad, len(steps))
		os.Exit(1)
	}
	if not == len(steps) {
		fmt.Println("CHECK FAIL: nothing of this is possible here")
		os.Exit(1)
	}
	rest := ""
	if not > 0 {
		rest = fmt.Sprintf(", %d NOT POSSIBLE HERE", not)
	}
	fmt.Printf("CHECK PASS: %d of %d in %.0f s%s\n", len(steps)-not, len(steps), time.Since(begin).Seconds(), rest)
}

func read(name string) string {
	b, _ := os.ReadFile(name)
	return string(b)
}

// summary picks the line in which the step itself says how it went.
func summary(name string) string {
	b, _ := os.ReadFile(name)
	last := ""
	for _, l := range strings.Split(string(b), "\n") {
		if strings.Contains(l, " PASS") || strings.HasPrefix(l, "Total tests:") || strings.HasPrefix(l, "Ran ") {
			last = strings.TrimSpace(l)
		}
	}
	return last
}

// names says where in the kernel the addresses are that a break has left.
func names(log, arch string) {
	f, err := elf.Open(cmp.Or(os.Getenv("FOS_OUT"), "out") + "/kernel-" + arch)
	if err != nil {
		return
	}
	defer f.Close()
	all, _ := f.Symbols()
	seen := map[uint64]bool{}
	for _, m := range regexp.MustCompile("0xffff[0-9a-f]{12}").FindAllString(log, -1) {
		a, _ := strconv.ParseUint(m, 0, 64)
		if seen[a] || len(seen) == 60 {
			continue
		}
		seen[a] = true
		for _, s := range all {
			if a >= s.Value && a < s.Value+s.Size {
				fmt.Printf("      > %s  %s + %#x\n", m, s.Name, a-s.Value)
				break
			}
		}
	}
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "check:", err)
	os.Exit(1)
}
