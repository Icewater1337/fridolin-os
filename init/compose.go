package main

import (
	"bufio"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"os/signal"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"go.yaml.in/yaml/v3"
)

// "docker compose" and "containers compose": several containers that belong together, as
// files describe them (init/composefile.go, docs/CONTAINERS.md). What belongs to a project
// is known by its labels, which are those of Docker.

const composeVersion = "2.33.0"
const composeLabel = "com.docker.compose."

type compose struct {
	*project
	given, envFiles, profiles []string
	folderGiven, nameGiven    string
}

const composeHelp = `Several containers that belong together, as compose files describe them (docs/CONTAINERS.md).

  up, down, stop, start, restart, kill, rm, create, scale    the whole project, or the services named
  ps, logs, top, images, port, config, ls, wait, version     look at it
  exec, run, cp                                              go into it
  build, pull                                                its images

Before these: -f FILE, -p NAME, --project-directory FOLDER, --profile NAME, --env-file FILE`

func composeMain(args []string) int {
	c := &compose{project: &project{}}
	f := newFlags("compose")
	f.list("f file", &c.given)
	f.list("env-file", &c.envFiles)
	f.list("profile", &c.profiles)
	f.text("project-directory workdir", &c.folderGiven)
	f.text("p project-name", &c.nameGiven)
	var ignored string
	var version, help, all, dry bool
	f.text("ansi progress parallel", &ignored)
	f.flag("compatibility verbose", new(bool))
	f.flag("all-resources", &all)
	f.flag("dry-run", &dry)
	f.flag("v version", &version)
	f.flag("h help", &help)
	l, err := f.parse(args, true)
	if err == nil && dry {
		err = errors.New("--dry-run does not exist here")
	}
	if err != nil {
		return exitWith(err)
	}
	if version {
		l = []string{"version"}
	}
	if help || len(l) == 0 {
		l = []string{"help"}
	}
	c.folder = c.folderGiven
	do := map[string]func([]string) error{
		"up": c.up, "create": c.create, "down": c.down, "ps": c.ps, "logs": c.logs, "config": c.config, "convert": c.config, "build": c.build, "pull": c.pull, "exec": c.exec, "run": c.run,
		"stop": c.stop, "start": c.start, "restart": c.restart, "kill": c.kill, "rm": c.rm, "images": c.images, "port": c.port, "top": c.top, "cp": c.cp, "ls": c.ls, "wait": c.wait, "scale": c.scale,
		"version": func(w []string) error {
			f := newFlags("version")
			var short bool
			var format string
			f.flag("short", &short)
			f.text("f format", &format)
			if _, err := f.parse(w, false); err != nil {
				return err
			}
			switch {
			case short:
				fmt.Println(composeVersion)
			case format == "json":
				fmt.Printf("{\"version\":\"v%s\"}\n", composeVersion)
			default:
				fmt.Printf("Docker Compose version v%s, or rather that of fridolin-os, whose commands are like those\n", composeVersion)
			}
			return nil
		},
		"help": func([]string) error { fmt.Println(composeHelp); return nil },
	}[l[0]]
	if do == nil {
		return complain(fmt.Sprintf("there is no command \"compose %s\" here. \"compose help\" lists them", l[0]))
	}
	return exitWith(do(l[1:]))
}

// open reads the files. Without any, a name is enough for what goes by labels.
func (c *compose) open(names []string, filesNeeded bool) error {
	err := c.load(c.given, c.envFiles, c.profiles, names, c.nameGiven)
	if errors.Is(err, errNoFile) && !filesNeeded && (c.nameGiven != "" || os.Getenv("COMPOSE_PROJECT_NAME") != "") {
		if c.name = c.nameGiven; c.name == "" {
			c.name = os.Getenv("COMPOSE_PROJECT_NAME")
		}
		return nil
	}
	return err
}

func tellf(how string, a ...any) { fmt.Fprintf(os.Stderr, " "+how+"\n", a...) }

// ---- what there is ----

func (x *container) service() string { return x.Config.Labels[composeLabel+"service"] }
func (x *container) number() int {
	n, _ := strconv.Atoi(x.Config.Labels[composeLabel+"container-number"])
	return n
}
func (x *container) oneoff() bool   { return x.Config.Labels[composeLabel+"oneoff"] == "True" }
func (x *container) called() string { return strings.TrimPrefix(x.Name, "/") }

func (c *compose) containers() ([]*container, error) {
	for try := 0; ; try++ {
		out, err := containersOut("ps", "-a", "-q", "--no-trunc", "--filter", "label="+composeLabel+"project="+c.name)
		if err != nil {
			return nil, err
		}
		l, err := inspectAll(strings.Fields(out))
		if err != nil && try < 5 { // one went away in between
			time.Sleep(100 * time.Millisecond)
			continue
		}
		slices.SortFunc(l, func(a, b *container) int {
			if d := strings.Compare(a.service(), b.service()); d != 0 {
				return d
			}
			return a.number() - b.number()
		})
		return l, err
	}
}

// of picks the containers of these services, or all. Only what "run" made is left out.
func (c *compose) of(names []string) ([]*container, error) {
	l, err := c.containers()
	if err != nil {
		return nil, err
	}
	for _, n := range names {
		if c.all != nil && c.all[n] == nil {
			return nil, fmt.Errorf("no such service: %s", n)
		}
	}
	return slices.DeleteFunc(l, func(x *container) bool { return x.oneoff() || len(names) > 0 && !slices.Contains(names, x.service()) }), nil
}

func (c *compose) one(service string, index int) (*container, error) {
	l, err := c.of([]string{service})
	if err != nil {
		return nil, err
	}
	for _, x := range l {
		if index == 0 && x.State.Running || index == x.number() {
			return x, nil
		}
	}
	return nil, fmt.Errorf("service %q is not running", service)
}

func callAll(words []string, l []*container) error {
	if len(l) == 0 {
		return nil
	}
	for _, x := range l {
		words = append(words, x.ID)
	}
	_, err := containersOut(words...)
	return err
}

// ---- one container ----

// extras are what "run" says besides.
type extras struct {
	command, entrypoint, env, ports, volumes, labels []string
	hasEntrypoint, tty, input, servicePorts, remove  bool
	user, dir, name                                  string
}

func spanOf(v any) (time.Duration, error) {
	s := textOf(v)
	if n, err := strconv.ParseFloat(s, 64); err == nil {
		return time.Duration(n * float64(time.Second)), nil
	}
	return time.ParseDuration(strings.ReplaceAll(s, " ", ""))
}

func (c *compose) imageOf(n string) string {
	if i := textOf(c.all[n]["image"]); i != "" {
		return i
	}
	return c.name + "-" + n
}

// environment: what files say, and over it what the service says itself.
func (c *compose) environment(s tree) (map[string]string, error) {
	env := map[string]string{}
	for _, x := range listOf(s["env_file"]) {
		t := x.(tree)
		f := textOf(t["path"])
		if !exists(f) && !yesOr(t["required"], true) {
			continue
		}
		l, err := readEnv(f, func(n string) (string, bool) { v, ok := c.env[n]; return v, ok })
		if err != nil {
			return nil, err
		}
		for _, e := range l {
			if e.has {
				env[e.name] = e.value
			}
		}
	}
	m, _ := s["environment"].(tree)
	for k, v := range m {
		if v != nil {
			env[k] = textOf(v)
		} else if v, ok := c.env[k]; ok {
			env[k] = v
		} else {
			delete(env, k)
		}
	}
	return env, nil
}

// words are the options for "containers create" that make a container of a service, its
// image, and its command. All that matters about it is in there, so that they also tell
// whether one that is there is still right.
func (c *compose) words(n string, x *extras) ([]string, error) {
	s := c.all[n]
	var w []string
	add := func(l ...string) { w = append(w, l...) }
	has := func(k string) bool { return s[k] != nil && textOf(s[k]) != "" }
	env, err := c.environment(s)
	if err != nil {
		return nil, err
	}
	if x != nil {
		for _, e := range x.env {
			k, v, ok := strings.Cut(e, "=")
			if !ok {
				if v, ok = os.LookupEnv(k); !ok {
					continue
				}
			}
			env[k] = v
		}
	}
	for _, k := range slices.Sorted(maps.Keys(env)) {
		add("--env", k+"="+env[k])
	}
	for _, o := range [][2]string{{"working_dir", "workdir"}, {"user", "user"}, {"hostname", "hostname"}, {"stop_signal", "stop-signal"}, {"pids_limit", "pids-limit"}} {
		v := textOf(s[o[0]])
		if x != nil && o[0] == "working_dir" && x.dir != "" {
			v = x.dir
		}
		if x != nil && o[0] == "user" && x.user != "" {
			v = x.user
		}
		if v != "" && !(o[0] == "pids_limit" && v == "-1") {
			add("--"+o[1], v)
		}
	}
	if has("stop_grace_period") {
		d, err := spanOf(s["stop_grace_period"])
		if err != nil {
			return nil, err
		}
		add("--stop-timeout", strconv.Itoa(int((d+time.Second-1)/time.Second)))
	}
	if yesOr(s["init"], false) {
		add("--init")
	}
	if yesOr(s["read_only"], false) {
		add("--read-only")
	}
	if x == nil && yesOr(s["tty"], false) || x != nil && x.tty {
		add("--tty")
	}
	if x == nil && yesOr(s["stdin_open"], false) || x != nil && x.input {
		add("--interactive")
	}
	for _, o := range [][2]string{{"cap_add", "cap-add"}, {"cap_drop", "cap-drop"}, {"dns", "dns"}, {"group_add", "group-add"}} {
		for _, v := range texts(s[o[0]]) {
			add("--"+o[1], v)
		}
	}
	hosts, _ := s["extra_hosts"].(tree)
	for _, h := range slices.Sorted(maps.Keys(hosts)) {
		add("--add-host", h+":"+textOf(hosts[h]))
	}
	// How much, how often.
	deploy, _ := s["deploy"].(tree)
	resources, _ := deploy["resources"].(tree)
	limits, _ := resources["limits"].(tree)
	memory := textOf(s["mem_limit"])
	if memory == "" {
		memory = textOf(limits["memory"])
	}
	if memory != "" && memory != "0" {
		add("--memory", memory)
	}
	if v := textOf(limits["pids"]); v != "" && !has("pids_limit") {
		add("--pids-limit", v)
	}
	restart := textOf(s["restart"])
	if policy, _ := deploy["restart_policy"].(tree); restart == "" && policy != nil {
		switch textOf(policy["condition"]) {
		case "on-failure":
			if restart = "on-failure"; policy["max_attempts"] != nil {
				restart += ":" + textOf(policy["max_attempts"])
			}
		case "any", "":
			restart = "always"
		}
	}
	if x == nil && restart != "" && restart != "no" && restart != "false" {
		add("--restart", restart)
	}
	if h, _ := s["healthcheck"].(tree); h != nil {
		test := texts(h["test"])
		if yesOr(h["disable"], false) || len(test) > 0 && test[0] == "NONE" {
			add("--no-healthcheck")
		} else {
			if len(test) > 1 && test[0] == "CMD" {
				b, _ := json.Marshal(test[1:])
				add("--health-words", string(b))
			} else if len(test) > 1 && test[0] == "CMD-SHELL" {
				add("--health-cmd", test[1])
			} else if len(test) > 0 {
				return nil, errors.New("healthcheck: test needs to begin with CMD, CMD-SHELL or NONE")
			}
			for _, k := range []string{"interval", "timeout", "start_period"} {
				if h[k] != nil {
					d, err := spanOf(h[k])
					if err != nil {
						return nil, err
					}
					add("--health-"+strings.ReplaceAll(k, "_", "-"), strconv.Itoa(int(d/time.Millisecond))+"ms")
				}
			}
			if h["retries"] != nil {
				add("--health-retries", textOf(h["retries"]))
			}
		}
	}
	// Files.
	places, err := c.places(s, x)
	if err != nil {
		return nil, err
	}
	add(places...)
	// Networks.
	switch mode := textOf(s["network_mode"]); {
	case mode == "none" || mode == "host" || mode == "bridge":
		add("--network", mode)
	case mode != "":
		return nil, fmt.Errorf("network_mode: %s does not exist here", mode)
	default:
		nets, _ := s["networks"].(tree)
		names := []string{n}
		if x != nil {
			names = nil
		}
		for _, k := range slices.Sorted(maps.Keys(nets)) {
			t, _ := c.networks[k].(tree)
			add("--network", textOf(t["name"]))
			if o, _ := nets[k].(tree); o != nil {
				names = append(names, texts(o["aliases"])...)
				if o["ipv4_address"] != nil || o["ipv6_address"] != nil {
					c.warn("fixed addresses have no effect here: containers find each other by their names")
				}
			}
		}
		for i, a := range names {
			if !slices.Contains(names[:i], a) {
				add("--network-alias", a)
			}
		}
	}
	if x == nil || x.servicePorts {
		for _, p := range listOf(s["ports"]) {
			t, _ := p.(tree)
			if proto := textOf(t["protocol"]); proto != "tcp" {
				c.warn("service %s: port %v/%s does not lead into the container: only TCP does so far", n, t["target"], proto)
				continue
			}
			from, _, _ := strings.Cut(textOf(t["published"]), "-")
			v := from + ":" + textOf(t["target"])
			if ip := textOf(t["host_ip"]); ip != "" {
				v = ip + ":" + v
			} else if from == "" {
				v = textOf(t["target"])
			}
			add("--publish", v)
		}
	}
	// What it is called by others.
	labels := map[string]string{}
	for _, f := range texts(s["label_file"]) {
		l, err := readEnv(absolute(c.folder, f), func(string) (string, bool) { return "", false })
		if err != nil {
			return nil, err
		}
		for _, e := range l {
			labels[e.name] = e.value
		}
	}
	m, _ := s["labels"].(tree)
	for k, v := range m {
		labels[k] = textOf(v)
	}
	for _, k := range slices.Sorted(maps.Keys(labels)) {
		add("--label", k+"="+labels[k])
	}
	entry, isSet := texts(s["entrypoint"]), s["entrypoint"] != nil
	command := texts(s["command"])
	if x != nil {
		if x.hasEntrypoint {
			entry, isSet, command = x.entrypoint, true, nil
		}
		if len(x.command) > 0 {
			command = x.command
		}
	}
	if isSet {
		if len(entry) == 0 {
			add("--entrypoint", "")
		} else {
			add("--entrypoint", entry[0])
			command = append(slices.Clone(entry[1:]), command...)
		}
	}
	add(c.imageOf(n))
	return append(w, command...), nil
}

func (c *compose) places(s tree, x *extras) (w []string, err error) {
	for _, v := range listOf(s["volumes"]) {
		t, _ := v.(tree)
		from, to, mode := textOf(t["source"]), textOf(t["target"]), ""
		if yesOr(t["read_only"], false) {
			mode = ":ro"
		}
		switch textOf(t["type"]) {
		case "bind":
			b, _ := t["bind"].(tree)
			if !exists(from) && !yesOr(b["create_host_path"], false) {
				return nil, fmt.Errorf("invalid mount config for type \"bind\": bind source path does not exist: %s", from)
			}
			if strings.ContainsRune(from+to, ':') {
				return nil, fmt.Errorf("%s: a path with a colon is not possible here", from)
			}
			w = append(w, "--volume", from+":"+to+mode)
		case "volume":
			if o, _ := t["volume"].(tree); o["subpath"] != nil {
				return nil, errors.New("volumes: subpath does not exist here")
			}
			if from == "" {
				w = append(w, "--volume", to)
				continue
			}
			d, _ := c.volumes[from].(tree)
			w = append(w, "--volume", textOf(d["name"])+":"+to+mode)
		case "tmpfs":
			w = append(w, "--tmpfs", to)
		default:
			return nil, fmt.Errorf("volumes: the type %s does not exist here", textOf(t["type"]))
		}
	}
	for _, t := range texts(s["tmpfs"]) {
		w = append(w, "--tmpfs", t)
	}
	if x != nil {
		for _, v := range x.volumes {
			w = append(w, "--volume", v)
		}
	}
	for _, kind := range []string{"secrets", "configs"} {
		all := map[string]tree{"secrets": c.secrets, "configs": c.configs}[kind]
		for _, v := range listOf(s[kind]) {
			t, _ := v.(tree)
			name := textOf(t["source"])
			d, ok := all[name].(tree)
			if !ok {
				return nil, fmt.Errorf("refers to undefined %s %s: invalid compose project", strings.TrimSuffix(kind, "s"), name)
			}
			from, err := c.fileOf(kind, name, d)
			if err != nil {
				return nil, err
			}
			to := textOf(t["target"])
			if kind == "secrets" && !strings.HasPrefix(to, "/") {
				if to == "" {
					to = name
				}
				to = "/run/secrets/" + to
			} else if to == "" {
				to = "/" + name
			}
			w = append(w, "--volume", from+":"+to+":ro")
		}
	}
	return w, nil
}

// fileOf is the file of a secret or a config. One that stands in the compose file or in
// the environment gets one in the home folder of whoever starts it.
func (c *compose) fileOf(kind, name string, d tree) (string, error) {
	if f := textOf(d["file"]); f != "" {
		if !exists(f) {
			return "", fmt.Errorf("%s: %s does not exist", name, f)
		}
		return f, nil
	}
	text, ok := textOf(d["content"]), d["content"] != nil
	if e := textOf(d["environment"]); e != "" {
		if text, ok = c.env[e]; !ok {
			return "", fmt.Errorf("%s: the variable %s is not set", name, e)
		}
	}
	if !ok {
		return "", fmt.Errorf("%s: it needs a file, and external ones do not exist here", name)
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	dir := filepath.Join(home, ".local/state/compose", c.name)
	if err := os.MkdirAll(dir, 0o711); err != nil {
		return "", err
	}
	// The name says what is in it: a container that runs keeps the one that it has.
	f := filepath.Join(dir, kind+"-"+sum(name, text)[:32])
	if exists(f) {
		return f, nil
	}
	return f, os.WriteFile(f, []byte(text), 0o644)
}

func (c *compose) labelsOf(n string, number int, oneoff bool) []string {
	s := c.all[n]
	var deps []string
	m, _ := s["depends_on"].(tree)
	for _, d := range slices.Sorted(maps.Keys(m)) {
		t, _ := m[d].(tree)
		deps = append(deps, d+":"+textOf(t["condition"])+":"+strconv.FormatBool(yesOr(t["restart"], false)))
	}
	l := []string{"project=" + c.name, "service=" + n, "oneoff=" + map[bool]string{false: "False", true: "True"}[oneoff], "version=" + composeVersion,
		"project.working_dir=" + c.folder, "project.config_files=" + strings.Join(c.files, ","), "depends_on=" + strings.Join(deps, ",")}
	if !oneoff {
		l = append(l, "container-number="+strconv.Itoa(number))
	}
	var w []string
	for _, x := range l {
		w = append(w, "--label", composeLabel+x)
	}
	return w
}

// ---- up ----

type upOptions struct {
	detach, build, noBuild, noDeps, force, never, orphans, noStart, wait, fresh, abort, quiet, noPrefix, stamps, noColor bool
	pull, exitFrom                                                                                                       string
	timeout                                                                                                              string
	scales                                                                                                               []string
	waitMost                                                                                                             string
}

func (c *compose) up(args []string) error {
	var o upOptions
	f := newFlags("up")
	f.flag("d detach", &o.detach)
	f.flag("build", &o.build)
	f.flag("no-build", &o.noBuild)
	f.flag("no-deps", &o.noDeps)
	f.flag("force-recreate", &o.force)
	f.flag("no-recreate", &o.never)
	f.flag("remove-orphans", &o.orphans)
	f.flag("no-start", &o.noStart)
	f.flag("wait", &o.wait)
	f.flag("V renew-anon-volumes", &o.fresh)
	f.flag("abort-on-container-exit abort-on-container-failure", &o.abort)
	f.flag("quiet-pull quiet-build", &o.quiet)
	f.flag("no-log-prefix", &o.noPrefix)
	f.flag("timestamps", &o.stamps)
	f.flag("no-color", &o.noColor)
	f.flag("always-recreate-deps y yes menu w watch", new(bool))
	f.text("pull", &o.pull)
	f.text("exit-code-from", &o.exitFrom)
	f.text("t timeout", &o.timeout)
	f.text("wait-timeout", &o.waitMost)
	f.list("scale", &o.scales)
	f.list("attach no-attach attach-dependencies", new([]string))
	names, err := f.parse(args, false)
	if err != nil {
		return err
	}
	if f.given["w"] || f.given["watch"] {
		return errors.New("--watch does not exist here")
	}
	return c.raise(o, names)
}

func (c *compose) create(args []string) error {
	o := upOptions{noStart: true}
	f := newFlags("create")
	f.flag("build", &o.build)
	f.flag("no-build", &o.noBuild)
	f.flag("force-recreate", &o.force)
	f.flag("no-recreate", &o.never)
	f.flag("remove-orphans", &o.orphans)
	f.flag("quiet-pull", &o.quiet)
	f.flag("y yes", new(bool))
	f.text("pull", &o.pull)
	f.list("scale", &o.scales)
	names, err := f.parse(args, false)
	if err != nil {
		return err
	}
	return c.raise(o, names)
}

func (c *compose) scale(args []string) error {
	o := upOptions{detach: true, never: true}
	f := newFlags("scale")
	f.flag("no-deps", &o.noDeps)
	l, err := f.parse(args, false)
	if err != nil {
		return err
	}
	var names []string
	for _, x := range l {
		n, _, ok := strings.Cut(x, "=")
		if !ok {
			return fmt.Errorf("invalid scale specifier: %s", x)
		}
		names, o.scales = append(names, n), append(o.scales, x)
	}
	return c.raise(o, names)
}

func (c *compose) countOf(n string, scales []string) (int, error) {
	s := c.all[n]
	v := textOf(s["scale"])
	if d, _ := s["deploy"].(tree); v == "" && d != nil {
		v = textOf(d["replicas"])
	}
	for _, x := range scales {
		if k, y, _ := strings.Cut(x, "="); k == n {
			v = y
		}
	}
	if v == "" {
		return 1, nil
	}
	i, err := strconv.Atoi(v)
	if err != nil || i < 0 {
		return 0, fmt.Errorf("service %s: %q is no number of containers", n, v)
	}
	if i > 1 && s["container_name"] != nil {
		return 0, fmt.Errorf("the service %s has a container_name, so there can be only one container of it", n)
	}
	return i, nil
}

func (c *compose) raise(o upOptions, names []string) error {
	began := time.Now()
	if err := c.open(names, true); err != nil {
		return err
	}
	list, err := c.wanted(names, o.noDeps)
	if err != nil {
		return err
	}
	if o.exitFrom != "" {
		if o.abort = true; !slices.Contains(list, o.exitFrom) {
			return fmt.Errorf("no such service: %s", o.exitFrom)
		}
	}
	if err := c.ready(list, o); err != nil {
		return err
	}
	if err := c.around(list); err != nil {
		return err
	}
	there, err := c.containers()
	if err != nil {
		return err
	}
	var orphans []*container
	for _, x := range there {
		if c.all[x.service()] == nil && !x.oneoff() {
			orphans = append(orphans, x)
		}
	}
	if len(orphans) > 0 && o.orphans {
		if err := c.remove(orphans, o.timeout, false); err != nil {
			return err
		}
	} else if len(orphans) > 0 {
		c.warn("Found orphan containers (%s) for this project. --remove-orphans takes them away.", orphans[0].called())
	}
	// First all are made, then they start: each knows the names of the others from the
	// beginning.
	made := map[string][]string{} // names of the containers of a service
	anew := map[string]bool{}
	for _, n := range list {
		count, err := c.countOf(n, o.scales)
		if err != nil {
			return err
		}
		old := slices.DeleteFunc(slices.Clone(there), func(x *container) bool { return x.service() != n || x.oneoff() })
		if made[n], anew[n], err = c.make(n, count, old, o); err != nil {
			return fmt.Errorf("service %s: %w", n, err)
		}
	}
	if o.noStart {
		return nil
	}
	running := map[string]bool{}
	for _, x := range there {
		running[x.called()] = x.State.Running && !anew[x.service()]
	}
	for _, n := range list {
		if err := c.await(n); err != nil {
			return err
		}
		again := false
		deps, _ := c.all[n]["depends_on"].(tree)
		for d, how := range deps {
			if t, _ := how.(tree); yesOr(t["restart"], false) && anew[d] {
				again = true
			}
		}
		for _, x := range made[n] {
			what := "start"
			if again && !anew[n] {
				what = "restart"
			}
			if _, err := containersOut(what, x); err != nil {
				return fmt.Errorf("container %s: %w", x, err)
			}
			if running[x] && what == "start" {
				tellf("Container %s  Running", x)
			} else {
				tellf("Container %s  Started", x)
			}
		}
	}
	if o.wait {
		most := 365 * 24 * time.Hour
		if o.waitMost != "" {
			if most, err = spanOf(o.waitMost); err != nil {
				return err
			}
		}
		for _, n := range list {
			for _, x := range made[n] {
				if err := waitFor(x, "service_started_or_healthy", time.Now().Add(most)); err != nil {
					return err
				}
			}
		}
	}
	if o.detach || o.wait {
		return nil
	}
	var all []string
	for _, n := range list {
		all = append(all, made[n]...)
	}
	return c.follow(all, began, o)
}

// make brings the containers of a service to what they should be. Their names, and
// whether some are new.
func (c *compose) make(n string, count int, old []*container, o upOptions) (names []string, anew bool, err error) {
	words, err := c.words(n, nil)
	if err != nil {
		return nil, false, err
	}
	hash := sum(words...)
	image, err := (&builder{}).known(c.imageOf(n))
	if err != nil {
		return nil, false, err
	}
	for i := 1; i <= count; i++ {
		name := textOf(c.all[n]["container_name"])
		if name == "" {
			name = fmt.Sprintf("%s-%s-%d", c.name, n, i)
		}
		names = append(names, name)
		var keep []string
		if k := slices.IndexFunc(old, func(x *container) bool { return x.number() == i }); k >= 0 {
			x := old[k]
			old = slices.Delete(old, k, k+1)
			same := x.Config.Labels[composeLabel+"config-hash"] == hash && x.Image == "sha256:"+image.ID && x.called() == name
			if o.never || same && !o.force {
				continue
			}
			if !o.fresh {
				// What is in volumes without a name goes on to the new one.
				for _, m := range x.Mounts {
					if m.Type == "volume" && len(m.Name) == 64 {
						keep = append(keep, "--volume", m.Name+":"+m.Destination)
					}
				}
			}
			if err := c.remove([]*container{x}, o.timeout, false); err != nil {
				return nil, false, err
			}
		}
		anew = true
		w := append([]string{"create", "--name", name, "--label", composeLabel + "config-hash=" + hash, "--label", composeLabel + "image=sha256:" + image.ID}, c.labelsOf(n, i, false)...)
		if _, err := containersOut(append(append(w, keep...), words...)...); err != nil {
			return nil, false, err
		}
		tellf("Container %s  Created", name)
	}
	if o.never && len(o.scales) == 0 {
		return names, anew, nil
	}
	return names, anew, c.remove(old, o.timeout, false)
}

func (c *compose) remove(l []*container, timeout string, volumes bool) error {
	if len(l) == 0 {
		return nil
	}
	w := []string{"stop"}
	if timeout != "" {
		w = append(w, "--timeout", timeout)
	}
	if err := callAll(w, l); err != nil {
		return err
	}
	w = []string{"rm", "--force"}
	if volumes {
		w = append(w, "--volumes")
	}
	// Those of "run --rm" are gone once they ended.
	l = slices.DeleteFunc(slices.Clone(l), func(x *container) bool { _, err := inspect(x.ID); return err != nil })
	if err := callAll(w, l); err != nil {
		return err
	}
	for _, x := range l {
		tellf("Container %s  Removed", x.called())
	}
	return nil
}

// await waits until what a service depends on is so far.
func (c *compose) await(n string) error {
	deps, _ := c.all[n]["depends_on"].(tree)
	for _, d := range slices.Sorted(maps.Keys(deps)) {
		t, _ := deps[d].(tree)
		how := textOf(t["condition"])
		if how == "service_started" || c.services[d] == nil {
			continue
		}
		l, err := c.of([]string{d})
		if err != nil {
			return err
		}
		for _, x := range l {
			if err := waitFor(x.called(), how, time.Time{}); err != nil {
				if !yesOr(t["required"], true) {
					c.warn("optional dependency %q failed to start: %v", d, err)
					continue
				}
				return fmt.Errorf("dependency failed to start: %w", err)
			}
		}
	}
	return nil
}

func waitFor(name, how string, until time.Time) error {
	for wait := 50 * time.Millisecond; ; wait = min(wait*3/2, time.Second) {
		x, err := inspect(name)
		if err != nil {
			return err
		}
		health := ""
		if x.State.Health != nil {
			health = x.State.Health.Status
		}
		ended := x.State.Status == "exited"
		switch how {
		case "service_completed_successfully":
			if ended && x.State.ExitCode != 0 {
				return fmt.Errorf("container %s didn't complete successfully: exit %d", name, x.State.ExitCode)
			}
			if ended {
				return nil
			}
		case "service_healthy", "service_started_or_healthy":
			switch {
			case health == "healthy":
				return nil
			case health == "unhealthy":
				return fmt.Errorf("container %s is unhealthy", name)
			case ended && (x.State.ExitCode != 0 || how == "service_healthy"):
				return fmt.Errorf("container %s exited (%d)", name, x.State.ExitCode)
			case how == "service_started_or_healthy" && (ended || health == "" && x.State.Running):
				return nil
			case health == "" && x.State.Running:
				return fmt.Errorf("container %s has no healthcheck configured", name)
			}
		default:
			return fmt.Errorf("depends_on: what is the condition %q?", how)
		}
		if !until.IsZero() && time.Now().After(until) {
			return fmt.Errorf("container %s: this took too long", name)
		}
		time.Sleep(wait)
	}
}

func (c *compose) needed(list []string) (needNets, needVolumes map[string]bool) {
	needNets, needVolumes = map[string]bool{}, map[string]bool{}
	for _, n := range list {
		nets, _ := c.all[n]["networks"].(tree)
		for k := range nets {
			needNets[k] = true
		}
		for _, v := range listOf(c.all[n]["volumes"]) {
			if t, _ := v.(tree); t["type"] == "volume" && t["source"] != nil {
				needVolumes[textOf(t["source"])] = true
			}
		}
	}
	return needNets, needVolumes
}

// around makes the networks and volumes that the services need.
func (c *compose) around(list []string) error {
	needNets, needVolumes := c.needed(list)
	for _, kind := range []string{"network", "volume"} {
		need, all := needNets, c.networks
		if kind == "volume" {
			need, all = needVolumes, c.volumes
		}
		if len(need) == 0 {
			continue
		}
		out, err := containersOut(kind, "ls", "-q")
		if err != nil {
			return err
		}
		there := strings.Split(out, "\n")
		for _, k := range slices.Sorted(maps.Keys(need)) {
			t, _ := all[k].(tree)
			name := textOf(t["name"])
			if slices.Contains(there, name) {
				continue
			}
			if yesOr(t["external"], false) {
				return fmt.Errorf("%s %s declared as external, but could not be found", kind, name)
			}
			w := []string{kind, "create", "--label", composeLabel + "project=" + c.name, "--label", composeLabel + kind + "=" + k, "--label", composeLabel + "version=" + composeVersion}
			labels, _ := t["labels"].(tree)
			for _, l := range slices.Sorted(maps.Keys(labels)) {
				w = append(w, "--label", l+"="+textOf(labels[l]))
			}
			if d := textOf(t["driver"]); d != "" && d != "local" && d != "bridge" && d != "default" {
				return fmt.Errorf("%s %s: the driver %s does not exist here", kind, k, d)
			}
			if kind == "network" && yesOr(t["internal"], false) {
				c.warn("network %s: internal has no effect here", k)
			}
			if t["driver_opts"] != nil {
				c.warn("%s %s: driver_opts have no effect here", kind, k)
			}
			if _, err := containersOut(append(w, name)...); err != nil {
				return err
			}
			tellf("%s %s  Created", strings.ToUpper(kind[:1])+kind[1:], name)
		}
	}
	return nil
}

// ---- images ----

// ready gets the images that are missing.
func (c *compose) ready(list []string, o upOptions) error {
	done := map[string]bool{}
	for _, n := range list {
		s, name := c.all[n], c.imageOf(n)
		if done[name] {
			continue
		}
		done[name] = true
		policy := textOf(s["pull_policy"])
		if o.pull != "" && (s["build"] == nil || policy != "build") {
			policy = o.pull
		}
		_, err := (&builder{}).known(name)
		missing := err != nil
		switch {
		case s["build"] != nil && !o.noBuild && (o.build || policy == "build" || missing):
			if err := c.buildOne(n, buildOptions{quiet: o.quiet}); err != nil {
				return fmt.Errorf("service %s: %w", n, err)
			}
		case s["build"] != nil && !missing:
		case missing && policy == "never":
			return fmt.Errorf("No such image: %s", name)
		case missing || policy == "always":
			if s["build"] != nil {
				return fmt.Errorf("service %s: its image %s is not built", n, name)
			}
			if err := pullOne(name, o.quiet); err != nil {
				return fmt.Errorf("service %s: %w", n, err)
			}
		}
	}
	return nil
}

func pullOne(name string, quiet bool) error {
	tellf("%s  Pulling", name)
	p := containersCmd("pull", name)
	p.Stderr = os.Stderr
	if !quiet {
		p.Stdout = os.Stderr
	}
	if err := p.Run(); err != nil {
		return fmt.Errorf("the image %s could not be fetched", name)
	}
	tellf("%s  Pulled", name)
	return nil
}

func (c *compose) buildOne(n string, o buildOptions) error {
	b, _ := c.all[n]["build"].(tree)
	o.folder = textOf(b["context"])
	if f := textOf(b["dockerfile"]); f != "" {
		if o.file = f; !filepath.IsAbs(f) {
			o.file = filepath.Join(o.folder, f)
		}
		if f == "Dockerfile" && !exists(o.file) {
			o.file = ""
		}
	}
	if t := textOf(b["dockerfile_inline"]); t != "" {
		f, err := os.CreateTemp("", "Dockerfile-")
		if err != nil {
			return err
		}
		defer os.Remove(f.Name())
		_, err = f.WriteString(t)
		if err = errors.Join(err, f.Close()); err != nil {
			return err
		}
		o.file = f.Name()
	}
	args, _ := b["args"].(tree)
	all := map[string]string{}
	for k, v := range args {
		if v != nil {
			all[k] = textOf(v)
		} else if v, ok := c.env[k]; ok {
			all[k] = v
		}
	}
	maps.Copy(all, o.args)
	o.args, o.extra = all, map[string]string{}
	o.names = append([]string{c.imageOf(n)}, texts(b["tags"])...)
	o.target, o.network = textOf(b["target"]), textOf(b["network"])
	o.fresh, o.pull = o.fresh || yesOr(b["no_cache"], false), o.pull || yesOr(b["pull"], false)
	labels, _ := b["labels"].(tree)
	for _, k := range slices.Sorted(maps.Keys(labels)) {
		o.labels = append(o.labels, k+"="+textOf(labels[k]))
	}
	more, _ := b["additional_contexts"].(tree)
	for k, v := range more {
		at := textOf(v)
		if s, ok := strings.CutPrefix(at, "service:"); ok {
			at = "docker-image://" + c.imageOf(s)
		} else if !strings.Contains(at, "://") {
			at = absolute(c.folder, at)
		}
		o.extra[k] = at
	}
	for _, x := range listOf(b["secrets"]) {
		t, ok := x.(tree)
		if !ok {
			t = tree{"source": textOf(x)}
		}
		name := textOf(t["source"])
		d, ok := c.secrets[name].(tree)
		if !ok {
			return fmt.Errorf("refers to undefined secret %s", name)
		}
		f, err := c.fileOf("secrets", name, d)
		if err != nil {
			return err
		}
		id := textOf(t["target"])
		if id == "" {
			id = name
		}
		o.secrets = append(o.secrets, "id="+id+",src="+f)
	}
	tellf("%s  Building", o.names[0])
	if _, err := build(o, os.Stderr); err != nil {
		return err
	}
	tellf("%s  Built", o.names[0])
	return nil
}

func (c *compose) build(args []string) error {
	o := buildOptions{args: map[string]string{}}
	var deps, push bool
	f := newFlags("build")
	f.flag("no-cache", &o.fresh)
	f.flag("pull", &o.pull)
	f.flag("q quiet", &o.quiet)
	f.flag("with-dependencies", &deps)
	f.flag("push", &push)
	f.flag("force-rm no-rm compress check print", new(bool))
	f.list("m memory progress builder ssh provenance sbom", new([]string))
	f.each("build-arg", func(v string) {
		k, v, has := strings.Cut(v, "=")
		if !has {
			v, has = os.LookupEnv(k)
		}
		if has {
			o.args[k] = v
		}
	})
	names, err := f.parse(args, false)
	if err != nil {
		return err
	}
	if push {
		return errors.New("what is built stays here: --push does not exist")
	}
	if err := c.open(names, true); err != nil {
		return err
	}
	list, err := c.wanted(names, len(names) > 0 && !deps)
	if err != nil {
		return err
	}
	for _, n := range list {
		if c.all[n]["build"] == nil {
			continue
		}
		p := o
		p.args = maps.Clone(o.args)
		if err := c.buildOne(n, p); err != nil {
			return fmt.Errorf("service %s: %w", n, err)
		}
	}
	return nil
}

func (c *compose) pull(args []string) error {
	var quiet, deps, buildable, failures bool
	var policy string
	f := newFlags("pull")
	f.flag("q quiet", &quiet)
	f.flag("include-deps", &deps)
	f.flag("ignore-buildable", &buildable)
	f.flag("ignore-pull-failures", &failures)
	f.text("policy", &policy)
	names, err := f.parse(args, false)
	if err != nil {
		return err
	}
	if err := c.open(names, true); err != nil {
		return err
	}
	list, err := c.wanted(names, len(names) > 0 && !deps)
	if err != nil {
		return err
	}
	done := map[string]bool{}
	for _, n := range list {
		name := c.imageOf(n)
		if done[name] || c.all[n]["build"] != nil && (buildable || c.all[n]["image"] == nil) {
			continue
		}
		done[name] = true
		if _, err := (&builder{}).known(name); err == nil && policy == "missing" {
			continue
		}
		if err := pullOne(name, quiet); err != nil {
			if c.all[n]["build"] != nil || failures {
				c.warn("%v", err)
				continue
			}
			return err
		}
	}
	return nil
}

func (c *compose) images(args []string) error {
	var quiet bool
	var format string
	f := newFlags("images")
	f.flag("q quiet", &quiet)
	f.text("format", &format)
	names, err := f.parse(args, false)
	if err != nil {
		return err
	}
	if err := c.open(nil, false); err != nil {
		return err
	}
	l, err := c.of(names)
	if err != nil {
		return err
	}
	rows := [][]string{{"CONTAINER", "REPOSITORY", "TAG", "IMAGE ID"}}
	docs := []map[string]string{}
	for _, x := range l {
		id := strings.TrimPrefix(x.Image, "sha256:")
		if quiet {
			fmt.Println(id)
			continue
		}
		repo, tag := x.Config.Image, "latest"
		if i := strings.LastIndexByte(repo, ':'); i > strings.LastIndexByte(repo, '/') {
			repo, tag = repo[:i], repo[i+1:]
		}
		rows = append(rows, []string{x.called(), repo, tag, id[:min(12, len(id))]})
		docs = append(docs, map[string]string{"ContainerName": x.called(), "Repository": repo, "Tag": tag, "ID": "sha256:" + id})
	}
	if format == "json" {
		return printJSON(docs)
	}
	if !quiet {
		printTable(rows)
	}
	return nil
}

func printJSON(v any) error {
	e := json.NewEncoder(os.Stdout)
	e.SetEscapeHTML(false)
	return e.Encode(v)
}
func printTable(rows [][]string) {
	width := make([]int, len(rows[0]))
	for _, r := range rows {
		for i, c := range r {
			width[i] = max(width[i], len([]rune(c)))
		}
	}
	for _, r := range rows {
		var b strings.Builder
		for i, c := range r {
			b.WriteString(c)
			if i < len(r)-1 {
				b.WriteString(strings.Repeat(" ", width[i]-len([]rune(c))+3))
			}
		}
		fmt.Println(strings.TrimRight(b.String(), " "))
	}
}

// ---- down, stop, start ----

func (c *compose) down(args []string) error {
	var volumes, orphans bool
	var timeout, images string
	f := newFlags("down")
	f.flag("v volumes", &volumes)
	f.flag("remove-orphans", &orphans)
	f.text("t timeout", &timeout)
	f.text("rmi", &images)
	names, err := f.parse(args, false)
	if err != nil {
		return err
	}
	if err := c.open(names, false); err != nil {
		return err
	}
	l, err := c.containers()
	if err != nil {
		return err
	}
	l = slices.DeleteFunc(l, func(x *container) bool {
		if len(names) > 0 {
			return !slices.Contains(names, x.service())
		}
		return c.all != nil && c.all[x.service()] == nil && !orphans && !x.oneoff()
	})
	// Those that others depend on go last.
	left := slices.Clone(l)
	for len(left) > 0 {
		needed := map[string]bool{}
		for _, x := range left {
			for _, d := range strings.Split(x.Config.Labels[composeLabel+"depends_on"], ",") {
				if n, _, _ := strings.Cut(d, ":"); n != x.service() {
					needed[n] = true
				}
			}
		}
		now := slices.DeleteFunc(slices.Clone(left), func(x *container) bool { return needed[x.service()] })
		if len(now) == 0 {
			now = left
		}
		if err := c.remove(now, timeout, volumes); err != nil {
			return err
		}
		left = slices.DeleteFunc(left, func(x *container) bool { return slices.Contains(now, x) })
	}
	if images != "" {
		for _, x := range l {
			if s := c.all[x.service()]; images == "local" && (s == nil || s["image"] != nil) {
				continue
			}
			if _, err := containersOut("rmi", x.Config.Image); err == nil {
				tellf("Image %s  Removed", x.Config.Image)
			}
		}
	}
	if len(names) > 0 {
		return nil
	}
	var bad error
	for _, kind := range []string{"network", "volume"} {
		if kind == "volume" && !volumes {
			continue
		}
		out, err := containersOut(kind, "ls", "-q", "--filter", "label="+composeLabel+"project="+c.name)
		if err != nil {
			return err
		}
		for _, n := range strings.Fields(out) {
			if _, err := containersOut(kind, "rm", n); err != nil {
				bad = errors.Join(bad, err)
				continue
			}
			tellf("%s %s  Removed", strings.ToUpper(kind[:1])+kind[1:], n)
		}
	}
	return bad
}

// some is for commands that only have to do with containers that are there.
func (c *compose) some(cmd string, args []string, more func(*flags)) ([]*container, error) {
	f := newFlags(cmd)
	if more != nil {
		more(f)
	}
	names, err := f.parse(args, false)
	if err != nil {
		return nil, err
	}
	if err := c.open(names, false); err != nil {
		return nil, err
	}
	return c.of(names)
}

func (c *compose) stop(args []string) error {
	timeout := ""
	l, err := c.some("stop", args, func(f *flags) { f.text("t timeout", &timeout) })
	if err != nil {
		return err
	}
	w := []string{"stop"}
	if timeout != "" {
		w = append(w, "--timeout", timeout)
	}
	l = slices.DeleteFunc(l, func(x *container) bool { return !x.State.Running && x.State.Status != "restarting" })
	if err := callAll(w, l); err != nil {
		return err
	}
	for _, x := range l {
		tellf("Container %s  Stopped", x.called())
	}
	return nil
}

func (c *compose) start(args []string) error {
	l, err := c.some("start", args, func(f *flags) {
		f.flag("wait", new(bool))
		f.text("wait-timeout", new(string))
	})
	if err != nil {
		return err
	}
	if len(l) == 0 {
		return errors.New("there are no containers to start: \"up\" makes them")
	}
	var list []string
	for _, x := range l {
		if n := x.service(); !slices.Contains(list, n) {
			list = append(list, n)
		}
	}
	if c.all != nil {
		if list, err = c.order(list); err != nil {
			return err
		}
	}
	for _, n := range list {
		if c.all != nil {
			if err := c.await(n); err != nil {
				return err
			}
		}
		for _, x := range l {
			if x.service() != n || x.State.Running {
				continue
			}
			if err := callAll([]string{"start"}, []*container{x}); err != nil {
				return err
			}
			tellf("Container %s  Started", x.called())
		}
	}
	return nil
}

func (c *compose) restart(args []string) error {
	timeout := ""
	l, err := c.some("restart", args, func(f *flags) {
		f.text("t timeout", &timeout)
		f.flag("no-deps", new(bool))
	})
	if err != nil {
		return err
	}
	w := []string{"restart"}
	if timeout != "" {
		w = append(w, "--timeout", timeout)
	}
	if err := callAll(w, l); err != nil {
		return err
	}
	for _, x := range l {
		tellf("Container %s  Restarted", x.called())
	}
	return nil
}

func (c *compose) kill(args []string) error {
	sig := "KILL"
	l, err := c.some("kill", args, func(f *flags) {
		f.text("s signal", &sig)
		f.flag("remove-orphans", new(bool))
	})
	if err != nil {
		return err
	}
	return callAll([]string{"kill", "--signal", sig}, slices.DeleteFunc(l, func(x *container) bool { return !x.State.Running }))
}

func (c *compose) rm(args []string) error {
	var stop, volumes bool
	l, err := c.some("rm", args, func(f *flags) {
		f.flag("f force", new(bool))
		f.flag("s stop", &stop)
		f.flag("v volumes", &volumes)
	})
	if err != nil {
		return err
	}
	if !stop {
		l = slices.DeleteFunc(l, func(x *container) bool { return x.State.Running })
	}
	return c.remove(l, "", volumes)
}

func (c *compose) wait(args []string) error {
	var down bool
	l, err := c.some("wait", args, func(f *flags) { f.flag("down-project", &down) })
	if err != nil {
		return err
	}
	code := 0
	for _, x := range l {
		out, err := containersOut("wait", x.ID)
		if err != nil {
			return err
		}
		fmt.Println(out)
		if n, _ := strconv.Atoi(out); n != 0 && code == 0 {
			code = n
		}
	}
	if down {
		if err := (&compose{project: &project{folder: c.folderGiven}, given: c.given, envFiles: c.envFiles, profiles: c.profiles, nameGiven: c.name}).down(nil); err != nil {
			return err
		}
	}
	if code != 0 {
		return exitCode(code)
	}
	return nil
}

// ---- looking ----

func (c *compose) ps(args []string) error {
	var quiet, all, services bool
	var format string
	var filters, statuses []string
	f := newFlags("ps")
	f.flag("q quiet", &quiet)
	f.flag("a all", &all)
	f.flag("services", &services)
	f.flag("no-trunc orphans", new(bool))
	f.text("format", &format)
	f.list("filter", &filters)
	f.list("status", &statuses)
	names, err := f.parse(args, false)
	if err != nil {
		return err
	}
	for _, x := range filters {
		v, ok := strings.CutPrefix(x, "status=")
		if !ok {
			return fmt.Errorf("unknown filter %s", x)
		}
		statuses = append(statuses, v)
	}
	if err := c.open(names, false); err != nil {
		return err
	}
	l, err := c.of(names)
	if err != nil {
		return err
	}
	l = slices.DeleteFunc(l, func(x *container) bool {
		if len(statuses) > 0 {
			return !slices.Contains(statuses, x.State.Status)
		}
		return !all && x.State.Status != "running" && x.State.Status != "restarting"
	})
	if services {
		var seen []string
		for _, x := range l {
			if n := x.service(); !slices.Contains(seen, n) {
				seen = append(seen, n)
				fmt.Println(n)
			}
		}
		return nil
	}
	if quiet {
		for _, x := range l {
			fmt.Println(x.ID)
		}
		return nil
	}
	lines := map[string]map[string]any{} // how "ps" shows them, by number
	if len(l) > 0 {
		out, err := containersOut("ps", "-a", "--no-trunc", "--format", "json", "--filter", "label="+composeLabel+"project="+c.name)
		if err != nil {
			return err
		}
		for _, t := range strings.Split(out, "\n") {
			m := map[string]any{}
			if json.Unmarshal([]byte(t), &m) == nil {
				lines[textOf(m["ID"])] = m
			}
		}
	}
	rows := [][]string{{"NAME", "IMAGE", "COMMAND", "SERVICE", "CREATED", "STATUS", "PORTS"}}
	for _, x := range l {
		m := lines[x.ID]
		if m == nil {
			continue
		}
		if format == "" || strings.HasPrefix(format, "table") {
			cmd := []rune(strings.Trim(textOf(m["Command"]), `"`))
			if len(cmd) > 20 {
				cmd = append(cmd[:19], '…')
			}
			rows = append(rows, []string{x.called(), x.Config.Image, strconv.Quote(string(cmd)), x.service(), textOf(m["RunningFor"]), textOf(m["Status"]), textOf(m["Ports"])})
			continue
		}
		m["Name"], m["Service"], m["Project"], m["ExitCode"], m["Health"] = x.called(), x.service(), c.name, x.State.ExitCode, ""
		if x.State.Health != nil {
			m["Health"] = x.State.Health.Status
		}
		publishers := []map[string]any{}
		for _, in := range slices.Sorted(maps.Keys(x.NetworkSettings.Ports)) {
			port, proto, _ := strings.Cut(in, "/")
			target, _ := strconv.Atoi(port)
			for _, p := range x.NetworkSettings.Ports[in] {
				out, _ := strconv.Atoi(p.HostPort)
				publishers = append(publishers, map[string]any{"URL": p.HostIp, "TargetPort": target, "PublishedPort": out, "Protocol": proto})
			}
		}
		m["Publishers"] = publishers
		if format == "json" || format == "{{json .}}" {
			if err := printJSON(m); err != nil {
				return err
			}
			continue
		}
		t, err := template(format, m)
		if err != nil {
			return err
		}
		fmt.Println(t)
	}
	if format == "" || strings.HasPrefix(format, "table") {
		printTable(rows)
	}
	return nil
}

// template fills in {{.Name}}, which is all that is needed here.
func template(s string, m map[string]any) (string, error) {
	s = strings.NewReplacer(`\t`, "\t", `\n`, "\n").Replace(s)
	var b strings.Builder
	for {
		i := strings.Index(s, "{{")
		if i < 0 {
			return b.String() + s, nil
		}
		j := strings.Index(s[i:], "}}")
		name := ""
		if j > 0 {
			name = strings.TrimSpace(s[i+2 : i+j])
		}
		if !strings.HasPrefix(name, ".") || strings.ContainsAny(name, " |\"") {
			return "", fmt.Errorf("this is not understood in a template: {{%s}}", name)
		}
		b.WriteString(s[:i] + textOf(m[name[1:]]))
		s = s[i+j+2:]
	}
}

func (c *compose) logs(args []string) error {
	var follow, stamps, noPrefix, noColor bool
	var tail, since, until, index string
	l, err := c.some("logs", args, func(f *flags) {
		f.flag("f follow", &follow)
		f.flag("t timestamps", &stamps)
		f.flag("no-log-prefix", &noPrefix)
		f.flag("no-color", &noColor)
		f.text("n tail", &tail)
		f.text("since", &since)
		f.text("until", &until)
		f.text("index", &index)
	})
	if err != nil {
		return err
	}
	if until != "" {
		return errors.New("logs: --until does not exist here")
	}
	w := []string{"logs"}
	if follow {
		w = append(w, "--follow")
	}
	if stamps {
		w = append(w, "--timestamps")
	}
	if tail != "" {
		w = append(w, "--tail", tail)
	}
	if since != "" {
		w = append(w, "--since", since)
	}
	var names []string
	for _, x := range l {
		if index == "" || index == strconv.Itoa(x.number()) {
			names = append(names, x.called())
		}
	}
	p := c.printer(names, noPrefix, noColor)
	if !follow { // one after the other
		for _, n := range names {
			p.show(n, append(slices.Clone(w), n))
		}
		return nil
	}
	var all sync.WaitGroup
	for _, n := range names {
		all.Add(1)
		go func() { defer all.Done(); p.show(n, append(slices.Clone(w), n)) }()
	}
	all.Wait()
	return nil
}

// printer puts what several say into one output, line by line.
type printer struct {
	sync.Mutex
	width  int
	plain  bool
	colors map[string]int
	strip  string
}

func (c *compose) printer(names []string, noPrefix, noColor bool) *printer {
	p := &printer{plain: noPrefix, strip: c.name + "-"}
	s, err := os.Stdout.Stat()
	if err == nil && s.Mode()&os.ModeCharDevice != 0 && !noColor && os.Getenv("NO_COLOR") == "" {
		p.colors = map[string]int{}
	}
	for i, n := range names {
		p.width = max(p.width, len(strings.TrimPrefix(n, p.strip)))
		if p.colors != nil {
			p.colors[n] = []int{36, 33, 32, 35, 34, 96}[i%6]
		}
	}
	return p
}

func (p *printer) show(name string, words []string) {
	cmd := containersCmd(words...)
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true} // Ctrl-C is for us
	r, w, err := os.Pipe()
	if err != nil {
		return
	}
	cmd.Stdout, cmd.Stderr = w, w
	err = cmd.Start()
	w.Close()
	if err != nil {
		r.Close()
		return
	}
	head := ""
	if !p.plain {
		head = fmt.Sprintf("%-*s  | ", p.width, strings.TrimPrefix(name, p.strip))
		if n := p.colors[name]; n > 0 {
			head = fmt.Sprintf("\x1b[%dm%s\x1b[0m", n, head)
		}
	}
	b := bufio.NewReaderSize(r, 64<<10)
	for {
		line, err := b.ReadString('\n')
		if line != "" {
			p.Lock()
			fmt.Print(head + strings.TrimSuffix(line, "\n") + "\n")
			p.Unlock()
		}
		if err != nil {
			break
		}
	}
	r.Close()
	cmd.Wait()
}

// follow shows what the containers say until they have ended, or somebody has enough.
func (c *compose) follow(names []string, began time.Time, o upOptions) error {
	tellf("Attached to %s", strings.Join(names, ", "))
	stop := make(chan os.Signal, 2)
	signal.Notify(stop, syscall.SIGINT, syscall.SIGTERM)
	p := c.printer(names, o.noPrefix, o.noColor)
	ended := make(chan string, len(names))
	for _, n := range names {
		go func() {
			w := []string{"logs", "--follow", "--since", began.UTC().Format(time.RFC3339Nano)}
			if o.stamps {
				w = append(w, "--timestamps")
			}
			for {
				p.show(n, append(slices.Clone(w), n))
				x, err := inspect(n)
				if err != nil || x.State.Status == "exited" || x.State.Status == "created" {
					break
				}
				w[3] = time.Now().UTC().Format(time.RFC3339Nano)
				time.Sleep(100 * time.Millisecond)
			}
			ended <- n
		}()
	}
	left := len(names)
	stopAll := func() {
		w := []string{"stop"}
		if o.timeout != "" {
			w = append(w, "--timeout", o.timeout)
		}
		cmd := containersCmd(append(w, names...)...)
		cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
		cmd.Run()
	}
	code := 0
	first, interrupted := "", false
	for left > 0 {
		select {
		case n := <-ended:
			left--
			x, err := inspect(n)
			if err != nil {
				continue
			}
			fmt.Printf("%s exited with code %d\n", strings.TrimPrefix(n, p.strip), x.State.ExitCode)
			if o.exitFrom != "" && x.service() == o.exitFrom && !interrupted {
				code = x.State.ExitCode
			} else if o.exitFrom == "" && first == "" && o.abort {
				code = x.State.ExitCode
			}
			if o.abort && first == "" && left > 0 {
				fmt.Println("Aborting on container exit...")
				go stopAll()
			}
			first = n
		case <-stop:
			if interrupted {
				containersCmd(append([]string{"kill"}, names...)...).Run()
				continue
			}
			interrupted, code = true, 130
			fmt.Println("Gracefully Stopping... press Ctrl+C again to force")
			go stopAll()
		}
	}
	if code != 0 {
		return exitCode(code)
	}
	return nil
}

func (c *compose) port(args []string) error {
	var index int
	f := newFlags("port")
	f.each("index", func(v string) { index, _ = strconv.Atoi(v) })
	f.text("protocol", new(string))
	l, err := f.parse(args, false)
	if err != nil {
		return err
	}
	if len(l) != 2 {
		return errors.New("\"port\" needs a service and its port")
	}
	if err := c.open(l[:1], false); err != nil {
		return err
	}
	x, err := c.one(l[0], index)
	if err != nil {
		return err
	}
	out, err := containersOut("port", x.ID, l[1])
	if err == nil {
		fmt.Println(strings.Split(out, "\n")[0])
	}
	return err
}

func (c *compose) top(args []string) error {
	l, err := c.some("top", args, nil)
	for _, x := range l {
		if x.State.Running {
			out, _ := containersOut("top", x.ID)
			fmt.Printf("%s\n%s\n\n", x.called(), out)
		}
	}
	return err
}

func (c *compose) ls(args []string) error {
	var quiet, all bool
	var format string
	f := newFlags("ls")
	f.flag("q quiet", &quiet)
	f.flag("a all", &all)
	f.text("format", &format)
	f.list("filter", new([]string))
	if _, err := f.parse(args, false); err != nil {
		return err
	}
	out, err := containersOut("ps", "-a", "-q", "--no-trunc", "--filter", "label="+composeLabel+"project")
	if err != nil {
		return err
	}
	l, err := inspectAll(strings.Fields(out))
	if err != nil {
		return err
	}
	type row struct{ Name, Status, ConfigFiles string }
	counts, files := map[string]map[string]int{}, map[string]string{}
	for _, x := range l {
		n := x.Config.Labels[composeLabel+"project"]
		if counts[n] == nil {
			counts[n] = map[string]int{}
		}
		counts[n][x.State.Status]++
		files[n] = x.Config.Labels[composeLabel+"project.config_files"]
	}
	rows, docs := [][]string{{"NAME", "STATUS", "CONFIG FILES"}}, []row{}
	for _, n := range slices.Sorted(maps.Keys(counts)) {
		if counts[n]["running"] == 0 && !all {
			continue
		}
		var s []string
		for _, k := range slices.Sorted(maps.Keys(counts[n])) {
			s = append(s, fmt.Sprintf("%s(%d)", k, counts[n][k]))
		}
		if quiet {
			fmt.Println(n)
		}
		rows = append(rows, []string{n, strings.Join(s, ", "), files[n]})
		docs = append(docs, row{n, strings.Join(s, ", "), files[n]})
	}
	if format == "json" {
		return printJSON(docs)
	}
	if !quiet {
		printTable(rows)
	}
	return nil
}

// ---- going in ----

func terminalHere() bool {
	for _, f := range []*os.File{os.Stdin, os.Stdout} {
		if s, err := f.Stat(); err != nil || s.Mode()&os.ModeCharDevice == 0 {
			return false
		}
	}
	s, err := os.Stdin.Stat()
	n, err2 := os.Stat("/dev/null")
	return err == nil && err2 == nil && !os.SameFile(s, n)
}

func (c *compose) exec(args []string) error {
	var noTTY, detach, privileged bool
	var index int
	interactive := true
	w := []string{"exec"}
	f := newFlags("exec")
	f.flag("T no-TTY no-tty", &noTTY)
	f.flag("d detach", &detach)
	f.flag("i interactive", &interactive)
	f.flag("t tty", new(bool))
	f.flag("privileged", &privileged)
	f.each("index", func(v string) { index, _ = strconv.Atoi(v) })
	for _, n := range []string{"e env", "u user", "w workdir"} {
		long := strings.Fields(n)[1]
		f.each(n, func(v string) { w = append(w, "--"+long, v) })
	}
	l, err := f.parse(args, true)
	if err != nil {
		return err
	}
	if len(l) < 2 {
		return errors.New("\"exec\" needs a service and a command")
	}
	if err := c.open(l[:1], false); err != nil {
		return err
	}
	x, err := c.one(l[0], index)
	if err != nil {
		return err
	}
	if detach {
		w = append(w, "--detach")
	} else {
		if interactive {
			w = append(w, "--interactive")
		}
		if !noTTY && terminalHere() {
			w = append(w, "--tty")
		}
	}
	return exitCode(asContainers(append(append(w, x.ID), l[1:]...)))
}

func (c *compose) run(args []string) error {
	x := &extras{}
	var o upOptions
	var detach, noTTY bool
	interactive := true
	f := newFlags("run")
	f.flag("d detach", &detach)
	f.flag("T no-TTY no-tty", &noTTY)
	f.flag("i interactive", &interactive)
	f.flag("t tty", new(bool))
	f.flag("rm", &x.remove)
	f.flag("P service-ports", &x.servicePorts)
	f.flag("no-deps", &o.noDeps)
	f.flag("build", &o.build)
	f.flag("quiet-pull quiet-build q quiet", &o.quiet)
	f.flag("remove-orphans use-aliases", new(bool))
	f.list("e env", &x.env)
	f.list("env-from-file", new([]string))
	f.list("p publish", &x.ports)
	f.list("v volume", &x.volumes)
	f.list("l label", &x.labels)
	f.list("cap-add cap-drop", new([]string))
	f.text("u user", &x.user)
	f.text("w workdir", &x.dir)
	f.text("name", &x.name)
	f.text("pull", &o.pull)
	f.each("entrypoint", func(v string) {
		x.hasEntrypoint = true
		x.entrypoint, _ = shellWords(v)
	})
	l, err := f.parse(args, true)
	if err != nil {
		return err
	}
	if len(l) == 0 {
		return errors.New("\"run\" needs a service")
	}
	if err := c.open(l[:1], true); err != nil {
		return err
	}
	n := l[0]
	x.command = l[1:]
	list, err := c.wanted([]string{n}, o.noDeps)
	if err != nil {
		return err
	}
	deps := slices.DeleteFunc(list, func(d string) bool { return d == n })
	if len(deps) > 0 {
		sub := &compose{project: &project{folder: c.folderGiven}, given: c.given, envFiles: c.envFiles, profiles: c.profiles, nameGiven: c.name}
		if err := sub.raise(upOptions{detach: true, quiet: o.quiet, build: o.build, pull: o.pull}, deps); err != nil {
			return err
		}
	}
	if err := c.ready([]string{n}, o); err != nil {
		return err
	}
	if err := c.around([]string{n}); err != nil {
		return err
	}
	if err := c.await(n); err != nil {
		return err
	}
	x.input = interactive && !detach
	x.tty = !noTTY && !detach && terminalHere()
	words, err := c.words(n, x)
	if err != nil {
		return err
	}
	if x.name == "" {
		b := make([]byte, 6)
		rand.Read(b)
		x.name = c.name + "-" + n + "-run-" + hex.EncodeToString(b)
	}
	w := append([]string{"run", "--name", x.name}, c.labelsOf(n, 0, true)...)
	if x.remove {
		w = append(w, "--rm")
	}
	if detach {
		w = append(w, "--detach")
	}
	for _, v := range x.labels {
		w = append(w, "--label", v)
	}
	for _, v := range x.ports {
		w = append(w, "--publish", v)
	}
	return exitCode(asContainers(append(w, words...)))
}

func (c *compose) cp(args []string) error {
	var index int
	w := []string{}
	f := newFlags("cp")
	f.each("index", func(v string) { index, _ = strconv.Atoi(v) })
	f.flag("all", new(bool))
	for _, n := range []string{"a", "archive", "L", "follow-link"} {
		f.plain[n] = func(bool) { w = append(w, "-"+map[bool]string{true: "", false: "-"}[len(n) == 1]+n) }
	}
	l, err := f.parse(args, false)
	if err != nil {
		return err
	}
	if err := c.open(nil, false); err != nil {
		return err
	}
	for i, p := range l {
		if s, at, ok := there(p); ok {
			x, err := c.one(s, index)
			if err != nil {
				return err
			}
			l[i] = x.ID + ":" + at
		}
	}
	return copyFiles(append(w, l...))
}

// ---- config ----

func (c *compose) config(args []string) error {
	var plain, quiet, services, volumes, networks, images, profiles, environment bool
	var format, to, hash string
	f := newFlags("config")
	f.flag("no-interpolate", &plain)
	f.flag("q quiet", &quiet)
	f.flag("services", &services)
	f.flag("volumes", &volumes)
	f.flag("networks", &networks)
	f.flag("images", &images)
	f.flag("profiles", &profiles)
	f.flag("environment", &environment)
	f.flag("no-consistency no-normalize no-path-resolution no-env-resolution resolve-image-digests lock-image-digests", new(bool))
	f.text("format", &format)
	f.text("o output", &to)
	f.text("hash", &hash)
	names, err := f.parse(args, false)
	if err != nil {
		return err
	}
	c.plain = plain
	if err := c.open(names, true); err != nil {
		return err
	}
	if plain {
		c.services = c.all
		if err := c.check(); err != nil {
			return err
		}
	}
	list := slices.Sorted(maps.Keys(c.services))
	if len(names) > 0 {
		if list, err = c.wanted(names, false); err != nil {
			return err
		}
	}
	lines := func(l []string) error {
		for _, x := range l {
			fmt.Println(x)
		}
		return nil
	}
	switch {
	case quiet:
		return nil
	case services:
		l, err := c.order(list)
		return errors.Join(err, lines(l))
	case volumes:
		return lines(slices.Sorted(maps.Keys(c.volumes)))
	case networks:
		return lines(slices.Sorted(maps.Keys(c.networks)))
	case images:
		for _, n := range list {
			fmt.Println(c.imageOf(n))
		}
		return nil
	case profiles:
		all := map[string]bool{}
		for _, s := range c.all {
			for _, p := range texts(s["profiles"]) {
				all[p] = true
			}
		}
		return lines(slices.Sorted(maps.Keys(all)))
	case environment:
		for _, k := range slices.Sorted(maps.Keys(c.env)) {
			fmt.Println(k + "=" + c.env[k])
		}
		return nil
	case hash != "":
		for _, n := range list {
			if hash != "*" && !slices.Contains(strings.Split(hash, ","), n) {
				continue
			}
			w, err := c.words(n, nil)
			if err != nil {
				return err
			}
			fmt.Println(n, sum(w...))
		}
		return nil
	}
	out := tree{"name": c.name}
	all := tree{}
	for _, n := range list {
		s := copied(c.all[n]).(tree)
		if !plain {
			env, err := c.environment(c.all[n])
			if err != nil {
				return err
			}
			delete(s, "env_file")
			if delete(s, "environment"); len(env) > 0 {
				s["environment"] = env
			}
		}
		for _, k := range []string{"command", "entrypoint"} {
			if s[k] == nil {
				s[k] = nil
			}
		}
		all[n] = s
	}
	out["services"] = all
	if !plain {
		c.onlyUsed(list)
	}
	for k, v := range map[string]tree{"networks": c.networks, "volumes": c.volumes, "secrets": c.secrets, "configs": c.configs} {
		if len(v) > 0 {
			out[k] = v
		}
	}
	if !plain {
		dollars(out)
	}
	w := io.Writer(os.Stdout)
	if to != "" {
		f, err := os.Create(to)
		if err != nil {
			return err
		}
		defer f.Close()
		w = f
	}
	if format == "json" {
		e := json.NewEncoder(w)
		e.SetIndent("", "  ")
		e.SetEscapeHTML(false)
		return e.Encode(out)
	}
	e := yaml.NewEncoder(w)
	e.SetIndent(2)
	return errors.Join(e.Encode(out), e.Close())
}

// onlyUsed forgets networks and volumes that none of these services has.
func (c *compose) onlyUsed(list []string) {
	nets, volumes := c.needed(list)
	maps.DeleteFunc(c.networks, func(k string, _ any) bool { return !nets[k] })
	maps.DeleteFunc(c.volumes, func(k string, _ any) bool { return !volumes[k] })
}

// dollars: what comes out can go in again.
func dollars(v any) any {
	switch x := v.(type) {
	case string:
		return strings.ReplaceAll(x, "$", "$$")
	case tree:
		for k := range x {
			x[k] = dollars(x[k])
		}
	case map[string]string:
		for k := range x {
			x[k] = strings.ReplaceAll(x[k], "$", "$$")
		}
	case []any:
		for i := range x {
			x[i] = dollars(x[i])
		}
	}
	return v
}
