package main

import (
	"crypto/rand"
	"encoding/binary"
	"errors"
	"net"
	"os"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unsafe"
)

// The time, from servers on the network (SNTP, RFC 5905 section 14). Several
// are asked, and the middle answer counts, so a wrong one does no harm.

var timeKnown = make(chan struct{})

func timeServers() []string {
	if b, err := os.ReadFile("/etc/time-servers"); err == nil {
		var l []string
		for _, s := range strings.Split(string(b), "\n") {
			if s = strings.TrimSpace(s); s != "" && s[0] != '#' {
				l = append(l, s)
			}
		}
		return l
	}
	return []string{"time.cloudflare.com", "ntp.metas.ch", "ptbtime1.ptb.de"}
}
func keepTime() {
	<-online
	first := true
	for {
		d, n := ask3(timeServers())
		switch {
		case n == 0:
			stoodStill(10 * time.Second)
			continue
		case !first && n < 2 && d.Abs() > time.Minute:
			say("a time server says the clock is wrong by %v. Not believed: it is alone", d.Round(time.Second))
		case d.Abs() > 5*time.Millisecond:
			if err := setClock(time.Now().Add(d)); err != nil {
				say("the clock cannot be set: %v", err)
			} else if first || d.Abs() > time.Second {
				say("the clock was wrong by %v, now it is right", d.Round(time.Millisecond))
			}
		}
		if first {
			first = false
			close(timeKnown)
		}
		stoodStill(20 * time.Minute)
	}
}

// stoodStill waits that long, or less if a virtual machine stood still, because
// its computer slept. Its clock did too, but not the one in the hardware: ours
// goes on by the difference at once, and then the servers know it exactly.
func stoodStill(most time.Duration) {
	began := time.Now()
	apart := func() (int64, bool) {
		b, err := os.ReadFile("/sys/class/rtc/rtc0/since_epoch")
		t, err2 := strconv.ParseInt(strings.TrimSpace(string(b)), 10, 64)
		return t - int64(time.Since(began)/time.Second), err == nil && err2 == nil
	}
	first, ok := apart()
	for time.Since(began) < most {
		time.Sleep(min(5*time.Second, most))
		if now, ok2 := apart(); ok && ok2 && now-first > 3 {
			if err := setClock(time.Now().Add(time.Duration(now-first) * time.Second)); err == nil {
				say("the machine stood still for about %d s, the clock is right again", now-first)
			}
			return
		}
	}
}
func setClock(t time.Time) error {
	ts := syscall.NsecToTimespec(t.UnixNano())
	if _, _, e := syscall.Syscall(syscall.SYS_CLOCK_SETTIME, 0, uintptr(unsafe.Pointer(&ts)), 0); e != 0 {
		return e
	}
	return nil
}

// ask3 returns by how much the clock is wrong, and how many servers said so.
func ask3(servers []string) (time.Duration, int) {
	var mu sync.Mutex
	var all []time.Duration
	var wait sync.WaitGroup
	for _, s := range servers {
		wait.Add(1)
		go func() {
			defer wait.Done()
			for range 3 {
				if d, err := askTime(s); err == nil {
					mu.Lock()
					all = append(all, d)
					mu.Unlock()
					return
				}
			}
		}()
	}
	wait.Wait()
	if len(all) == 0 {
		return 0, 0
	}
	slices.Sort(all)
	return all[len(all)/2], len(all)
}
func askTime(server string) (time.Duration, error) {
	c, err := net.DialTimeout("udp", net.JoinHostPort(server, "123"), 3*time.Second)
	if err != nil {
		return 0, err
	}
	defer c.Close()
	c.SetDeadline(time.Now().Add(2 * time.Second))
	q := make([]byte, 48)
	q[0] = 4<<3 | 3 // version 4, a client
	rand.Read(q[40:])
	sent := time.Now()
	if _, err := c.Write(q); err != nil {
		return 0, err
	}
	b := make([]byte, 512)
	for {
		n, err := c.Read(b)
		if err != nil {
			return 0, err
		}
		took := time.Since(sent)
		// The answer repeats our number: nobody else can know it.
		if n < 48 || !slices.Equal(b[24:32], q[40:48]) || b[0]&7 != 4 {
			continue
		}
		if b[0]>>6 == 3 || b[1] == 0 || b[1] > 15 {
			return 0, errors.New("the server does not know the time itself")
		}
		at := func(o int) time.Time {
			s, f := int64(binary.BigEndian.Uint32(b[o:])), int64(binary.BigEndian.Uint32(b[o+4:]))
			if s < 1<<31 {
				s += 1 << 32 // from 2036 on
			}
			return time.Unix(s-2208988800, f*1e9>>32)
		}
		got, answered := at(32), at(40)
		if answered.Before(got) || answered.Year() < 2026 {
			return 0, errors.New("nonsense")
		}
		there := got.Add(answered.Sub(got) / 2)
		here := sent.Add(took / 2)
		return time.Duration(there.UnixNano() - here.UnixNano()), nil
	}
}
