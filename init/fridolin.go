package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"os/user"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// Called "fridolin-update", this brings fridolin to another version (docs/NODE.md).
// One came with the system. Others are fridolin's own published package, unchanged: an
// image, as Docker would take it. Its layers are fetched like those of containers
// (images.go), by a user who has nothing else to do here. Then two places of the image
// lie over those of the system, and only to be read: nothing of the system is replaced.
//
//	fridolin-update                 the newest published version
//	fridolin-update VERSION         that one
//	fridolin-update back            the one before
//	fridolin-update status
//	fridolin-update asked           the one that the core asked this node for: what the
//	                                service of that name does
//
// A version is on trial first. If fridolin does not work with it, the one before comes
// back by itself, and at the next start if the machine was switched off meanwhile.

const (
	packagesUser = 10005
	packagesAt   = "/data/packages"
	versionsAt   = "/run/fridolin" // where the disk's volumes with versions are seen
	versionsFile = "/data/system/fridolin.json"
	nodeAt       = "/data/node"
	scriptsAt    = "/usr/lib/fridolin-os/fridolin/"
)

// What of an image is used. The rest is a Debian like the one in this system.
var fromPackage = []string{"/opt/fridolin", "/usr/local/bin", "/usr/local/lib"}

// What that Debian has and this one does not need: our own takes their place.
var notNeeded = []string{"bubblewrap", "tini"}

type fridolinVersion struct {
	Version string   `json:"version"`
	Image   string   `json:"image"` // by its digest
	ID      string   `json:"id"`
	Env     []string `json:"env"`
}

// None is the version that came with the system.
type fridolinVersions struct {
	Now    *fridolinVersion `json:"now"`
	Before *fridolinVersion `json:"before"`
	Trial  *fridolinVersion `json:"trial"`
}

func (v *fridolinVersion) String() string {
	if v == nil {
		return "the version that came with the system"
	}
	return "version " + v.Version
}
func (v *fridolinVersion) volume() string { return strconv.Itoa(packagesUser) + ".p-" + v.ID[:40] }
func (v *fridolinVersion) place() string  { return versionsAt + "/" + v.ID[:12] }

func readVersions() (s fridolinVersions, err error) {
	b, err := os.ReadFile(versionsFile)
	if errors.Is(err, os.ErrNotExist) {
		return s, nil
	}
	if err == nil {
		err = json.Unmarshal(b, &s)
	}
	for _, v := range []*fridolinVersion{s.Now, s.Before, s.Trial} {
		if v != nil && !digestRule.MatchString("sha256:"+v.ID) {
			return fridolinVersions{}, errors.New(versionsFile + " says something strange")
		}
	}
	return s, err
}
func (s fridolinVersions) save() error {
	b, err := json.MarshalIndent(s, "", " ")
	if err == nil {
		err = writeWhole(versionsFile, append(b, '\n'), 0o600)
	}
	return err
}

// writeWhole gives a file new contents: after a power cut it has these or the old ones.
func writeWhole(name string, b []byte, mode os.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(name), 0o755); err != nil {
		return err
	}
	f, err := os.OpenFile(name+".new", os.O_CREATE|os.O_TRUNC|os.O_WRONLY, mode)
	if err != nil {
		return err
	}
	_, err = f.Write(b)
	if err = errors.Join(err, f.Sync(), f.Close()); err != nil {
		return err
	}
	return os.Rename(name+".new", name)
}

// ---- putting a version in its place ----

// mount makes the files of a version visible at its own place.
func (v *fridolinVersion) mount() error {
	if mounted(v.place()) {
		return nil
	}
	disk, _, err := volumes()
	if err == nil {
		err = os.MkdirAll(v.place(), 0o755)
	}
	if err == nil {
		err = store("mount " + disk + ":" + v.volume() + " " + v.place())
	}
	return err
}

// put lays a version over the one that came with the system. Programs that run keep
// what they have.
func (v *fridolinVersion) put() (err error) {
	var env strings.Builder
	if v != nil {
		if err := v.mount(); err != nil {
			return fmt.Errorf("%s: %w", v, err)
		}
		for _, e := range v.Env {
			name, value, _ := strings.Cut(e, "=")
			fmt.Fprintf(&env, "export %s='%s'\n", name, strings.ReplaceAll(value, "'", `'\''`))
		}
	}
	for _, p := range fromPackage {
		for store("hide "+p) == nil {
		}
	}
	if v != nil {
		for _, p := range fromPackage {
			if err = store("show " + v.place() + p + " " + p); err != nil {
				err = fmt.Errorf("%s: %s: %w", v, p, err)
				break
			}
		}
		if err != nil {
			for _, p := range fromPackage {
				store("hide " + p)
			}
			env.Reset()
		}
	}
	return errors.Join(err, writeWhole(versionsAt+"/env", []byte(env.String()), 0o644))
}

// startFridolin is for the first program, before the services start.
func startFridolin() {
	s, err := readVersions()
	if s.Trial != nil {
		say("fridolin: %s was on trial when the machine was switched off. %s is back", s.Trial.Version, s.Now)
		s.Trial = nil
		err = s.save()
	}
	if err == nil && s.Now != nil {
		err = s.Now.put()
	}
	if err != nil {
		say("fridolin: %v. What came with the system is used", err)
	}
}

// endFridolin is for the end, when nothing runs any more.
func endFridolin() {
	for _, p := range fromPackage {
		for store("hide "+p) == nil {
		}
	}
	all, _ := filepath.Glob(versionsAt + "/*")
	for _, p := range all {
		if mounted(p) {
			store("unmount " + p)
		}
	}
}

// ---- getting one ----

// asPackages runs the part that fetches images as the user who has them.
func asPackages(show io.Writer, words ...string) (string, error) {
	if err := os.MkdirAll(packagesAt, 0o700); err != nil {
		return "", err
	}
	if err := os.Chown(packagesAt, packagesUser, packagesUser); err != nil {
		return "", err
	}
	var out, bad strings.Builder
	c := exec.Command("/proc/self/exe", words...)
	c.Args[0] = "images"
	c.Dir, c.Env = packagesAt, []string{"PATH=" + path}
	c.Stdout, c.Stderr = &out, &bad
	if show != nil {
		c.Stdout = show
	}
	c.SysProcAttr = &syscall.SysProcAttr{Credential: &syscall.Credential{Uid: packagesUser, Gid: packagesUser}}
	err := c.Run()
	if s := strings.TrimSpace(bad.String()); err != nil && s != "" {
		err = errors.New(s)
	}
	return strings.TrimSpace(out.String()), err
}

// asFridolin runs a program as fridolin, with the settings it always has here.
func asFridolin(name string, words ...string) (string, int, error) {
	u, err := user.Lookup("fridolin")
	if err != nil {
		return "", -1, err
	}
	uid, _ := strconv.Atoi(u.Uid)
	gid, _ := strconv.Atoi(u.Gid)
	var out, bad strings.Builder
	c := exec.Command(name, words...)
	c.Dir, c.Env = "/", []string{"PATH=" + path, "HOME=" + u.HomeDir, "USER=fridolin"}
	c.Stdout, c.Stderr = &out, &bad
	c.SysProcAttr = &syscall.SysProcAttr{Credential: &syscall.Credential{Uid: uint32(uid), Gid: uint32(gid)}}
	err = c.Run()
	if s := strings.TrimSpace(bad.String()); err != nil && s != "" {
		err = errors.New(s)
	}
	return strings.TrimSpace(out.String()), c.ProcessState.ExitCode(), err
}

// fetchVersion brings an image, named by its digest, and looks whether it fits here.
func fetchVersion(image string) (*fridolinVersion, error) {
	if _, err := asPackages(os.Stdout, "pull", image); err != nil {
		return nil, fmt.Errorf("fetching it: %w", err)
	}
	containersAt = packagesAt
	all, err := images()
	if err != nil {
		return nil, err
	}
	i, err := findImage(all, image)
	if err != nil || len(i.Layers) == 0 {
		return nil, errors.Join(errors.New("nothing was fetched"), err)
	}
	v := &fridolinVersion{Image: image, ID: i.ID}
	for _, e := range i.Env {
		// What it knows about itself. Where things are here, our scripts say.
		if n, _, _ := strings.Cut(e, "="); strings.HasPrefix(n, "FRIDOLIN_") && envRule.MatchString(n) && !slices.Contains([]string{"FRIDOLIN_HOME", "FRIDOLIN_CONFIG", "FRIDOLIN_CONTAINER"}, n) {
			v.Env = append(v.Env, e)
		}
	}
	disk, there, err := volumes()
	if err != nil {
		return nil, err
	}
	if !there[disk+":"+v.volume()] {
		from := fmt.Sprintf("%s:%d.l-%s@0", disk, packagesUser, i.Layers[len(i.Layers)-1])
		if err := store("copy " + from + " " + disk + ":" + v.volume()); err != nil {
			return nil, fmt.Errorf("its volume: %w", err)
		}
	}
	if err := errors.Join(v.mount(), v.fits()); err != nil {
		return nil, err
	}
	out, _, err := asFridolin(v.place()+"/opt/fridolin/fridolin", "version")
	if err != nil {
		return nil, fmt.Errorf("its program does not start here: %w", err)
	}
	if v.Version = out; !tagRule.MatchString(out) {
		return nil, fmt.Errorf("its program says it is version %q", out)
	}
	return v, nil
}

// fits looks whether this system has what the image's Debian has. Its programs are
// built for that.
func (v *fridolinVersion) fits() error {
	value := func(at, name string) string {
		b, _ := os.ReadFile(at + "/usr/lib/os-release")
		for _, l := range strings.Split(string(b), "\n") {
			if x, ok := strings.CutPrefix(l, name+"="); ok {
				return strings.Trim(x, `"`)
			}
		}
		return ""
	}
	if a, b := value(v.place(), "VERSION_ID"), value("", "VERSION_ID"); a != b {
		return fmt.Errorf("it is made for Debian %s, and this system has the programs of Debian %s: update the system first", a, b)
	}
	have := debianPackages("")
	if len(have) == 0 {
		return nil // a system without that list
	}
	var missing []string
	for n := range debianPackages(v.place()) {
		if !have[n] && !slices.Contains(notNeeded, n) {
			missing = append(missing, n)
		}
	}
	if slices.Sort(missing); len(missing) > 0 {
		return fmt.Errorf("it needs programs that this system does not have yet (%s): update the system first", strings.Join(missing, ", "))
	}
	return nil
}
func debianPackages(at string) map[string]bool {
	b, _ := os.ReadFile(at + "/var/lib/dpkg/status")
	all, name := map[string]bool{}, ""
	for _, l := range strings.Split(string(b), "\n") {
		if n, ok := strings.CutPrefix(l, "Package: "); ok {
			name = n
		} else if l == "Status: install ok installed" {
			all[name] = true
		}
	}
	return all
}

// tidy throws away what no version needs any more.
func (s fridolinVersions) tidy() {
	keep, known := map[string]bool{}, map[string]bool{}
	for _, v := range []*fridolinVersion{s.Now, s.Before, s.Trial} {
		if v != nil {
			keep[v.volume()], known[v.ID] = true, true
		}
	}
	containersAt = packagesAt
	if all, err := images(); err == nil {
		for _, i := range all {
			if !known[i.ID] {
				os.Remove(i.file())
			}
		}
	}
	places, _ := filepath.Glob(versionsAt + "/*")
	for _, p := range places {
		if !slices.ContainsFunc([]*fridolinVersion{s.Now, s.Before, s.Trial}, func(v *fridolinVersion) bool { return v != nil && v.place() == p }) && mounted(p) {
			if store("unmount "+p) == nil { // else somebody still works with it: until the next time
				os.Remove(p)
			}
		}
	}
	if disk, there, err := volumes(); err == nil {
		for v := range there {
			if n := strings.TrimPrefix(v, disk+":"); strings.HasPrefix(n, strconv.Itoa(packagesUser)+".p-") && !keep[n] {
				store("delete " + v)
			}
		}
	}
	asPackages(nil, "clean")
}

// ---- changing ----

// What of fridolin runs here as a service: the node, with the core in it if it is here,
// or a core by itself.
func fridolinService() string {
	if _, err := os.Stat(nodeAt + "/node.json"); err == nil {
		return "node"
	}
	return "fridolin"
}
func serviceIsOn(name string) bool {
	s, err := askQuietly("status")
	if err != nil {
		return false
	}
	for _, l := range strings.Split(s, "\n") {
		if f := strings.Fields(l); len(f) > 1 && f[0] == name {
			return !strings.HasPrefix(f[1], "off")
		}
	}
	return false
}

// change stops fridolin, puts a version in its place and starts it again.
func change(to *fridolinVersion, service string, on bool) error {
	if on {
		if _, err := askQuietly("stop", service); err != nil {
			return err
		}
	}
	err := to.put()
	if on {
		_, e := askQuietly("start", service)
		err = errors.Join(err, e)
	}
	return err
}

// works waits until fridolin works with this version, or says what is wrong.
func (v *fridolinVersion) works(service string, began time.Time) (err error) {
	long := seconds("fridolin-trial", 300)
	good := 0
	for end := time.Now().Add(long); time.Now().Before(end); time.Sleep(time.Second) {
		if service == "node" {
			err = nodeIsConnected(v.Version, began)
		} else {
			err = coreAnswers()
		}
		if err != nil {
			good = 0
		} else if good++; good == 3 { // not only for a moment
			return nil
		}
	}
	return fmt.Errorf("%s does not work within %v: %w", v, long, err)
}
func nodeIsConnected(version string, began time.Time) error {
	var s struct {
		Connected bool
		Version   string
		At        time.Time
	}
	b, err := os.ReadFile(nodeAt + "/box-status.json")
	if err == nil {
		err = json.Unmarshal(b, &s)
	}
	if err != nil || !s.Connected || s.Version != version || s.At.Before(began) {
		return errors.New("the node is not connected to its core")
	}
	return nil
}
func coreAnswers() error {
	var c struct {
		Listen string `json:"http_listen"`
	}
	b, err := os.ReadFile("/data/fridolin/config.json")
	if err == nil {
		err = json.Unmarshal(b, &c)
	}
	if err != nil {
		return err
	}
	_, port, _ := net.SplitHostPort(c.Listen)
	if port == "" {
		port = "8765"
	}
	web := http.Client{Timeout: 5 * time.Second}
	a, err := web.Get("http://127.0.0.1:" + port + "/health")
	if err != nil {
		return errors.New("the core does not answer")
	}
	a.Body.Close()
	if a.StatusCode != 200 {
		return fmt.Errorf("the core says %s", a.Status)
	}
	return nil
}

// try changes to a version and goes back if it does not work.
func (s *fridolinVersions) try(v *fridolinVersion) error {
	service := fridolinService()
	on := serviceIsOn(service)
	s.Trial = v
	if err := s.save(); err != nil {
		return err
	}
	fmt.Printf("%s is on trial\n", v)
	began := time.Now()
	err := change(v, service, on)
	if err == nil && on {
		err = v.works(service, began)
	}
	if s.Trial = nil; err == nil {
		s.Before, s.Now = s.Now, v
		if err = s.save(); err == nil {
			s.tidy()
			return nil
		}
		s.Now = s.Before
	}
	fmt.Printf("%v. Back to %s\n", err, s.Now)
	back := change(s.Now, service, on)
	if e := s.save(); e != nil || back != nil {
		err = errors.Join(err, fmt.Errorf("going back: %w", errors.Join(back, e)))
	} else {
		err = fmt.Errorf("%w; back on %s", err, s.Now)
	}
	s.tidy()
	return err
}

func fridolinUpdateMain(w []string) int {
	if err := fridolinUpdate(w); err != nil {
		fmt.Fprintln(os.Stderr, "fridolin-update:", strings.ReplaceAll(strings.TrimSpace(err.Error()), "\n", "; "))
		return 1
	}
	return 0
}
func fridolinUpdate(w []string) error {
	const usage = "usage: fridolin-update [VERSION | back | status]"
	if len(w) > 1 || len(w) == 1 && !tagRule.MatchString(w[0]) {
		return errors.New(usage)
	}
	if os.Getuid() != 0 {
		return errors.New("only as root")
	}
	if !mounted("/data") {
		return errors.New("this machine has no disk to keep that on")
	}
	what := "main"
	if len(w) == 1 {
		what = w[0]
	}
	if what == "status" {
		s, err := readVersions()
		if err != nil {
			return err
		}
		out, _, err := asFridolin("/opt/fridolin/fridolin", "version")
		fmt.Printf("fridolin %s: %s\nbefore: %s\n", out, s.Now, s.Before)
		return err
	}
	os.MkdirAll("/run/system", 0o755)
	lock, err := os.OpenFile("/run/system/fridolin-update", os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return err
	}
	defer lock.Close()
	if syscall.Flock(int(lock.Fd()), syscall.LOCK_EX|syscall.LOCK_NB) != nil {
		if what != "asked" {
			return errors.New("another update is under way")
		}
		syscall.Flock(int(lock.Fd()), syscall.LOCK_EX)
	}
	s, err := readVersions()
	if err != nil {
		return err
	}
	if s.Trial != nil { // whoever tried it was killed
		service := fridolinService()
		s.Trial = nil
		if err := errors.Join(change(s.Now, service, serviceIsOn(service)), s.save()); err != nil {
			return err
		}
	}
	switch what {
	case "asked":
		return s.asked()
	case "back":
		if s.Now == nil {
			return errors.New("there is no version before this one")
		}
		service := fridolinService()
		if err := change(s.Before, service, serviceIsOn(service)); err != nil {
			return err
		}
		s.Now, s.Before = s.Before, s.Now
		if s.Now == nil && s.Before != nil {
			fmt.Println("to come back to", s.Before, "type: fridolin-update", s.Before.Version)
		}
		fmt.Println("fridolin is", s.Now, "now")
		return s.save()
	}
	from, _, err := asFridolin("/bin/sh", "-c", ". "+scriptsAt+"env; echo $FRIDOLIN_BOX_REGISTRY")
	if err != nil {
		return err
	}
	name := from + "/fridolin-core"
	digest, err := asPackages(nil, "digest", name+":"+what)
	if err != nil {
		return err
	}
	image := name + "@" + digest
	if s.Now != nil && s.Now.Image == image {
		fmt.Println("that is here already:", s.Now)
		return nil
	}
	fmt.Println("looking who made", image)
	if _, _, err := asFridolin(scriptsAt+"start", "box", "verify", image); err != nil {
		return err
	}
	v, err := fetchVersion(image)
	if err == nil {
		err = s.try(v)
	} else {
		s.tidy()
	}
	if err == nil {
		fmt.Println("fridolin is", v, "now")
	}
	return err
}

// asked does what the core asked this node for. fridolin itself looks at the request:
// whether it is signed, and who made the image.
func (s *fridolinVersions) asked() error {
	done := func(err error) error {
		w := []string{"box", "result", "--state-dir", nodeAt, "ok"}
		if err != nil {
			fmt.Println(err)
			w = append(w[:4], "failed", strings.ReplaceAll(err.Error(), "\n", "; "))
		}
		_, _, err = asFridolin(scriptsAt+"start", w...)
		return err
	}
	if b, err := os.ReadFile(nodeAt + "/box-update.taken.json"); err == nil {
		var r struct{ Version string }
		json.Unmarshal(b, &r)
		s.tidy()
		if s.Now != nil && s.Now.Version == r.Version {
			return done(nil) // only that was missing
		}
		return done(errors.New("the machine was switched off during the update; it runs " + s.Now.String()))
	}
	out, code, err := asFridolin(scriptsAt+"start", "box", "pending", "--state-dir", nodeAt)
	if code == 3 {
		return nil
	}
	if err != nil {
		fmt.Println(err) // and it told the core
		return nil
	}
	image := ""
	for _, l := range strings.Split(out, "\n") {
		if v, ok := strings.CutPrefix(l, "NODE_IMAGE="); ok {
			image = v
		}
	}
	if n, err := parseName(image); err != nil || n.digest == "" {
		return done(fmt.Errorf("a strange image: %q", image))
	}
	v, err := fetchVersion(image)
	if err != nil {
		s.tidy()
		return done(err)
	}
	if s.Now != nil && s.Now.ID == v.ID {
		return done(nil)
	}
	return done(s.try(v))
}
