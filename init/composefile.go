package main

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"

	"go.yaml.in/yaml/v3"
)

// Reading compose files (docs/CONTAINERS.md). Every file is read, filled in from the
// environment and brought into one form, in which everything is a map or a list of maps.
// Only then files are laid over each other. That form is also what "compose config" shows.

type tree = map[string]any

// project is all that the files say.
type project struct {
	name, folder string
	files        []string
	env          map[string]string // what the files are filled in from
	plain        bool              // nothing is filled in (--no-interpolate)
	services     map[string]tree
	all          map[string]tree // also those whose profile is not asked for
	networks     tree
	volumes      tree
	secrets      tree
	configs      tree
	warned       map[string]bool
}

// resets marks what a later file takes back (!reset), and instead what it replaces as a
// whole (!override).
type resets struct{}
type instead struct{ v any }

func fromYAML(n *yaml.Node, depth int) (any, error) {
	if depth > 200 {
		return nil, errors.New("too deep")
	}
	switch n.Tag {
	case "!reset":
		return resets{}, nil
	case "!override":
		c := *n
		c.Tag = ""
		v, err := fromYAML(&c, depth+1)
		return instead{v}, err
	}
	switch n.Kind {
	case yaml.DocumentNode:
		if len(n.Content) == 0 {
			return nil, nil
		}
		return fromYAML(n.Content[0], depth+1)
	case yaml.AliasNode:
		return fromYAML(n.Alias, depth+1)
	case yaml.SequenceNode:
		l := make([]any, 0, len(n.Content))
		for _, c := range n.Content {
			v, err := fromYAML(c, depth+1)
			if err != nil {
				return nil, err
			}
			l = append(l, v)
		}
		return l, nil
	case yaml.MappingNode:
		m := tree{}
		var merged []tree
		for i := 0; i+1 < len(n.Content); i += 2 {
			k := n.Content[i]
			v, err := fromYAML(n.Content[i+1], depth+1)
			if err != nil {
				return nil, err
			}
			if k.Kind == yaml.ScalarNode && k.Value == "<<" && k.Style == 0 {
				l, ok := v.([]any)
				if !ok {
					l = []any{v}
				}
				for _, x := range l {
					if t, ok := x.(tree); ok {
						merged = append(merged, t)
					}
				}
				continue
			}
			if _, twice := m[k.Value]; twice {
				return nil, fmt.Errorf("line %d: %q is there twice", k.Line, k.Value)
			}
			m[k.Value] = v
		}
		for _, t := range merged {
			for k, v := range t {
				if _, own := m[k]; !own {
					m[k] = v
				}
			}
		}
		return m, nil
	}
	var v any
	if err := n.Decode(&v); err != nil {
		return nil, fmt.Errorf("line %d: %w", n.Line, err)
	}
	switch v.(type) {
	case time.Time, float64:
		return n.Value, nil // 2024-01-01 and 1.10 are what they look like
	}
	return v, nil
}

// fill puts in the variables, everywhere but in names.
func (p *project) fill(v any) (any, error) {
	switch x := v.(type) {
	case string:
		if !strings.Contains(x, "$") {
			return x, nil
		}
		return p.filled(x)
	case []any:
		for i := range x {
			var err error
			if x[i], err = p.fill(x[i]); err != nil {
				return nil, err
			}
		}
	case tree:
		for _, k := range slices.Sorted(maps.Keys(x)) {
			y, err := p.fill(x[k])
			if err != nil {
				return nil, fmt.Errorf("%s: %w", k, err)
			}
			x[k] = y
		}
	case instead:
		y, err := p.fill(x.v)
		return instead{y}, err
	}
	return v, nil
}

func (p *project) filled(s string) (string, error) {
	var b strings.Builder
	for i := 0; i < len(s); {
		if s[i] != '$' {
			b.WriteByte(s[i])
			i++
			continue
		}
		if strings.HasPrefix(s[i:], "$$") {
			b.WriteByte('$')
			i += 2
			continue
		}
		missing := ""
		v, n, err := variable(s[i:], func(name string) (string, bool) {
			v, ok := p.env[name]
			if !ok {
				missing = name
			}
			return v, ok
		})
		if err != nil {
			return "", err
		}
		if t := s[i : i+n]; missing != "" && (t == "$"+missing || t == "${"+missing+"}") {
			p.warn("The %q variable is not set. Defaulting to a blank string.", missing)
		}
		b.WriteString(v)
		i += n
	}
	return b.String(), nil
}

func (p *project) warn(how string, a ...any) {
	t := fmt.Sprintf(how, a...)
	if !p.warned[t] {
		p.warned[t] = true
		fmt.Fprintln(os.Stderr, "WARN:", t)
	}
}

// ---- finding them ----

var usualNames = []string{"compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"}

func (p *project) find(given []string) error {
	if len(given) == 0 && p.env["COMPOSE_FILE"] != "" {
		by := p.env["COMPOSE_PATH_SEPARATOR"]
		if by == "" {
			by = ":"
		}
		given = strings.Split(p.env["COMPOSE_FILE"], by)
	}
	for _, f := range given {
		if f != "-" {
			var err error
			if f, err = filepath.Abs(f); err != nil {
				return err
			}
		}
		p.files = append(p.files, f)
	}
	if len(given) > 0 {
		return nil
	}
	dir := p.folder
	if dir == "" {
		dir, _ = os.Getwd()
	}
	for {
		for _, n := range usualNames {
			if f := filepath.Join(dir, n); exists(f) {
				p.files = []string{f}
				ext := filepath.Ext(n)
				for _, e := range []string{ext, ".yml", ".yaml"} {
					if o := strings.TrimSuffix(f, ext) + ".override" + e; exists(o) {
						p.files = append(p.files, o)
						break
					}
				}
				return nil
			}
		}
		up := filepath.Dir(dir)
		if up == dir || p.folder != "" {
			return errNoFile
		}
		dir = up
	}
}

var errNoFile = errors.New("no configuration file provided: not found")

// load reads everything. named are the services that somebody asked for by name.
func (p *project) load(given, envFiles, profiles, named []string, name string) error {
	p.warned, p.env = map[string]bool{}, map[string]string{}
	for _, e := range os.Environ() {
		k, v, _ := strings.Cut(e, "=")
		p.env[k] = v
	}
	if p.folder != "" {
		p.folder, _ = filepath.Abs(p.folder)
	}
	// The file .env may say which files to take.
	if p.folder == "" {
		d := ""
		if len(given) > 0 && given[0] != "-" {
			d = filepath.Dir(given[0])
		}
		p.dotEnv(envFiles, d)
	} else {
		p.dotEnv(envFiles, p.folder)
	}
	if err := p.find(given); err != nil {
		return err
	}
	if p.folder == "" {
		p.folder, _ = os.Getwd()
		if p.files[0] != "-" {
			p.folder = filepath.Dir(p.files[0])
		}
	}
	if err := p.dotEnv(envFiles, p.folder); err != nil {
		return err
	}
	whole := tree{}
	for _, f := range p.files {
		t, err := p.read(f, p.folder, 0)
		if err != nil {
			return fmt.Errorf("%s: %w", f, err)
		}
		lay(whole, t, "")
	}
	settled(whole)
	if name == "" {
		name = p.env["COMPOSE_PROJECT_NAME"]
	}
	if name == "" {
		name, _ = whole["name"].(string)
	}
	if name == "" {
		name = strings.TrimLeft(regexp.MustCompile(`[^-_a-z0-9]`).ReplaceAllString(strings.ToLower(filepath.Base(p.folder)), ""), "_-")
	}
	if !regexp.MustCompile(`^[a-z0-9][a-z0-9_-]*$`).MatchString(name) {
		return fmt.Errorf("invalid project name %q: must consist only of lowercase alphanumeric characters, hyphens, and underscores as well as start with a letter or number", name)
	}
	p.name = name
	part := func(n string) tree {
		t, _ := whole[n].(tree)
		if t == nil {
			t = tree{}
		}
		return t
	}
	p.networks, p.volumes, p.secrets, p.configs = part("networks"), part("volumes"), part("secrets"), part("configs")
	p.all, p.services = map[string]tree{}, map[string]tree{}
	for n, s := range part("services") {
		t, _ := s.(tree)
		if t == nil {
			return fmt.Errorf("the service %q says nothing", n)
		}
		p.all[n] = t
	}
	if len(p.all) == 0 {
		return errors.New("empty compose file: it has no services")
	}
	if len(profiles) == 0 && p.env["COMPOSE_PROFILES"] != "" {
		profiles = strings.Split(p.env["COMPOSE_PROFILES"], ",")
	}
	for _, n := range named {
		if s := p.all[n]; s != nil {
			p.services[n] = s
		}
	}
	for n, s := range p.all {
		l := texts(s["profiles"])
		if len(l) == 0 || slices.ContainsFunc(l, func(x string) bool { return slices.Contains(profiles, x) || slices.Contains(profiles, "*") }) {
			p.services[n] = s
		}
	}
	return p.check()
}

func (p *project) dotEnv(files []string, folder string) error {
	given := len(files) > 0
	if !given {
		if l := p.env["COMPOSE_ENV_FILES"]; l != "" {
			files, given = strings.Split(l, ","), true
		} else {
			files = []string{filepath.Join(folder, ".env")}
		}
	}
	own := map[string]bool{}
	for _, e := range os.Environ() {
		k, _, _ := strings.Cut(e, "=")
		own[k] = true
	}
	for _, f := range files {
		if s, err := os.Stat(f); err != nil || s.IsDir() {
			if given {
				return fmt.Errorf("couldn't find env file: %s", f)
			}
			continue
		}
		l, err := readEnv(f, func(n string) (string, bool) { v, ok := p.env[n]; return v, ok })
		if err != nil {
			return err
		}
		for _, x := range l {
			if x.has && !own[x.name] {
				p.env[x.name] = x.value
			}
		}
	}
	return nil
}

// read gives one file in the one form, with all that it takes from others.
func (p *project) read(file, folder string, depth int) (tree, error) {
	if depth > 20 {
		return nil, errors.New("files that take each other in")
	}
	var b []byte
	var err error
	if file == "-" {
		b, err = io.ReadAll(os.Stdin)
	} else {
		b, err = os.ReadFile(file)
	}
	if err != nil {
		return nil, err
	}
	whole := tree{}
	d := yaml.NewDecoder(bytes.NewReader(b))
	for {
		var n yaml.Node
		if err := d.Decode(&n); err != nil {
			if err.Error() == "EOF" {
				break
			}
			return nil, err
		}
		v, err := fromYAML(&n, 0)
		if err != nil {
			return nil, err
		}
		t, ok := v.(tree)
		if v == nil {
			continue
		}
		if !ok {
			return nil, errors.New("top-level object must be a mapping")
		}
		if !p.plain {
			if _, err := p.fill(t); err != nil {
				return nil, err
			}
		}
		if err := p.form(t, file, folder, depth); err != nil {
			return nil, err
		}
		lay(whole, t, "")
	}
	l, _ := whole["include"].([]any)
	delete(whole, "include")
	for _, x := range l {
		t, ok := x.(tree)
		if !ok {
			t = tree{"path": x}
		}
		files := texts(t["path"])
		taken := tree{}
		old := maps.Clone(p.env)
		sub := textOf(t["project_directory"])
		if sub != "" {
			sub = absolute(folder, sub)
		}
		for i, f := range files {
			f = absolute(folder, f)
			if sub == "" {
				sub = filepath.Dir(f)
			}
			if i == 0 {
				var env []string
				for _, e := range texts(t["env_file"]) {
					env = append(env, absolute(folder, e))
				}
				if err := p.dotEnv(env, sub); err != nil {
					return nil, err
				}
				for k, v := range old {
					p.env[k] = v
				}
			}
			u, err := p.read(f, sub, depth+1)
			if err != nil {
				return nil, fmt.Errorf("%s: %w", f, err)
			}
			lay(taken, u, "")
		}
		p.env = old
		delete(taken, "name")
		lay(taken, whole, "")
		whole = taken
	}
	return whole, nil
}

func absolute(folder, f string) string {
	if strings.HasPrefix(f, "~") {
		if h, err := os.UserHomeDir(); err == nil && (f == "~" || strings.HasPrefix(f, "~/")) {
			return filepath.Join(h, f[1:])
		}
	}
	if filepath.IsAbs(f) {
		return filepath.Clean(f)
	}
	return filepath.Join(folder, f)
}

// ---- one form ----

// What a service may say, and what becomes of it: + is done, - has no effect here and is
// said, . has no effect and need not be said, ! is refused, since something else would
// happen than is meant.
var serviceWords = map[string]byte{
	"image": '+', "build": '+', "command": '+', "entrypoint": '+', "environment": '+', "env_file": '+', "working_dir": '+', "user": '+', "hostname": '+',
	"ports": '+', "expose": '.', "volumes": '+', "tmpfs": '+', "networks": '+', "network_mode": '+', "depends_on": '+', "healthcheck": '+', "restart": '+',
	"deploy": '+', "scale": '+', "labels": '+', "label_file": '+', "container_name": '+', "init": '+', "tty": '+', "stdin_open": '+', "stop_signal": '+', "stop_grace_period": '+',
	"cap_add": '+', "cap_drop": '+', "read_only": '+', "extra_hosts": '+', "dns": '+', "mem_limit": '+', "pids_limit": '+', "secrets": '+', "configs": '+',
	"profiles": '+', "extends": '+', "pull_policy": '+', "group_add": '+', "links": '+', "platform": '.', "attach": '.', "logging": '.', "develop": '.', "annotations": '.',
	"security_opt": '.', "ulimits": '.', "shm_size": '.', "cpus": '-', "cpu_shares": '-', "cpuset": '-', "cpu_count": '-', "cpu_percent": '-', "cpu_period": '-', "cpu_quota": '-',
	"cpu_rt_period": '-', "cpu_rt_runtime": '-', "mem_reservation": '.', "mem_swappiness": '.', "memswap_limit": '.', "oom_kill_disable": '-', "oom_score_adj": '-',
	"sysctls": '-', "domainname": '-', "mac_address": '-', "dns_opt": '-', "dns_search": '-', "external_links": '-', "isolation": '.', "blkio_config": '-', "storage_opt": '-',
	"credential_spec": '-', "cgroup": '-', "cgroup_parent": '-', "runtime": '-', "uts": '-', "userns_mode": '-',
	"privileged": '!', "devices": '!', "device_cgroup_rules": '!', "gpus": '!', "ipc": '!', "pid": '!', "volumes_from": '!', "provider": '!', "post_start": '!', "pre_stop": '!', "models": '!', "use_api_socket": '!',
}

func (p *project) form(t tree, file, folder string, depth int) error {
	for k := range t {
		if !slices.Contains([]string{"name", "version", "services", "networks", "volumes", "secrets", "configs", "include"}, k) && !strings.HasPrefix(k, "x-") {
			return fmt.Errorf("additional properties '%s' not allowed", k)
		}
		if strings.HasPrefix(k, "x-") || k == "version" {
			delete(t, k)
		}
	}
	for _, k := range []string{"secrets", "configs"} {
		m, _ := t[k].(tree)
		for _, v := range m {
			if s, ok := v.(tree); ok && s["file"] != nil {
				s["file"] = absolute(folder, textOf(s["file"]))
			}
		}
	}
	services, ok := t["services"].(tree)
	if t["services"] != nil && !ok {
		return errors.New("services must be a mapping")
	}
	for _, n := range slices.Sorted(maps.Keys(services)) {
		s, ok := services[n].(tree)
		if !ok {
			if _, gone := services[n].(resets); gone {
				continue
			}
			return fmt.Errorf("services.%s must be a mapping", n)
		}
		if err := p.formService(s, folder); err != nil {
			return fmt.Errorf("services.%s.%w", n, err)
		}
	}
	// Only now all of them have the one form.
	for _, n := range slices.Sorted(maps.Keys(services)) {
		if s, ok := services[n].(tree); ok {
			full, err := p.extend(s, n, services, file, folder, depth)
			if err != nil {
				return fmt.Errorf("services.%s.extends: %w", n, err)
			}
			services[n] = full
		}
	}
	return nil
}

// extend puts what a service takes from another one below its own.
func (p *project) extend(s tree, name string, services tree, file, folder string, depth int) (tree, error) {
	e := s["extends"]
	if e == nil {
		return s, nil
	}
	if depth > 20 {
		return nil, errors.New("services that extend each other")
	}
	delete(s, "extends")
	m, ok := e.(tree)
	if !ok {
		m = tree{"service": e}
	}
	of := textOf(m["service"])
	if f := textOf(m["file"]); f != "" {
		f = absolute(folder, f)
		if f != file {
			t, err := p.read(f, filepath.Dir(f), depth+1)
			if err != nil {
				return nil, fmt.Errorf("%s: %w", f, err)
			}
			services, _ = t["services"].(tree)
		}
	}
	base, ok := services[of].(tree)
	if !ok {
		return nil, fmt.Errorf("there is no service %q", of)
	}
	if of == name && m["file"] == nil {
		return nil, errors.New("a service cannot extend itself")
	}
	base, err := p.extend(base, of, services, file, folder, depth+1)
	if err != nil {
		return nil, err
	}
	out := copied(base).(tree)
	lay(out, s, "")
	return out, nil
}

func copied(v any) any {
	switch x := v.(type) {
	case tree:
		t := tree{}
		for k, y := range x {
			t[k] = copied(y)
		}
		return t
	case []any:
		l := make([]any, len(x))
		for i := range x {
			l[i] = copied(x[i])
		}
		return l
	}
	return v
}

func (p *project) formService(s tree, folder string) error {
	for _, k := range slices.Sorted(maps.Keys(s)) {
		if strings.HasPrefix(k, "x-") {
			delete(s, k)
			continue
		}
		kind, known := serviceWords[k]
		if !known {
			return fmt.Errorf("%s: additional properties '%s' not allowed", k, k)
		}
		v := s[k]
		if _, gone := v.(resets); gone {
			continue
		}
		over, whole := v.(instead)
		if whole {
			v = over.v
		}
		if kind == '!' && !p.plain && v != nil && v != false && textOf(v) != "" && len(listOf(v)) > 0 {
			return fmt.Errorf("%s: this does not exist here (docs/CONTAINERS.md)", k)
		}
		if kind == '-' && v != nil && v != false {
			p.warn("%s has no effect here", k)
		}
		if v == nil {
			if k == "command" || k == "entrypoint" {
				delete(s, k)
			} else if k == "environment" || k == "build" {
				delete(s, k)
			}
			continue
		}
		var err error
		if v, err = p.formValue(k, v, folder); err != nil {
			return fmt.Errorf("%s: %w", k, err)
		}
		if whole {
			v = instead{v}
		}
		s[k] = v
	}
	return nil
}

func (p *project) formValue(k string, v any, folder string) (any, error) {
	switch k {
	case "environment", "sysctls", "annotations":
		return pairs(v)
	case "labels":
		m, err := pairs(v)
		for k, x := range m {
			if x == nil {
				m[k] = ""
			}
		}
		return m, err
	case "extra_hosts":
		if l, ok := v.([]any); ok {
			for i := range l {
				a, b, ok := strings.Cut(textOf(l[i]), "=")
				if !ok {
					a, b, _ = strings.Cut(textOf(l[i]), ":")
				}
				l[i] = a + "=" + b
			}
		}
		return pairs(v)
	case "command", "entrypoint":
		if t, ok := v.(string); ok {
			w, err := shellWords(t)
			return anyList(w), err
		}
		return anyList(texts(v)), nil
	case "build":
		b, ok := v.(tree)
		if !ok {
			b = tree{"context": textOf(v)}
		}
		c := textOf(b["context"])
		if c == "" {
			c = "."
		}
		if !strings.Contains(c, "://") && !strings.Contains(c, "$") {
			c = absolute(folder, c)
		}
		b["context"] = c
		if b["dockerfile"] == nil && b["dockerfile_inline"] == nil {
			b["dockerfile"] = "Dockerfile"
		}
		for _, n := range []string{"args", "labels", "additional_contexts", "extra_hosts"} {
			if b[n] != nil {
				m, err := pairs(b[n])
				if err != nil {
					return nil, err
				}
				b[n] = m
			}
		}
		return b, nil
	case "depends_on", "networks":
		if l, ok := v.([]any); ok {
			m := tree{}
			for _, x := range l {
				m[textOf(x)] = nil
			}
			v = m
		}
		m, ok := v.(tree)
		if !ok {
			return nil, errors.New("must be a list or a mapping")
		}
		if k == "depends_on" {
			for n, x := range m {
				t, _ := x.(tree)
				if t == nil {
					t = tree{}
				}
				if t["condition"] == nil {
					t["condition"] = "service_started"
				}
				if t["required"] == nil {
					t["required"] = true
				}
				m[n] = t
			}
		}
		return m, nil
	case "env_file":
		var l []any
		for _, x := range listOf(v) {
			t, ok := x.(tree)
			if !ok {
				t = tree{"path": textOf(x)}
			}
			t["path"] = absolute(folder, textOf(t["path"]))
			if t["required"] == nil {
				t["required"] = true
			}
			l = append(l, t)
		}
		return l, nil
	case "ports":
		var l []any
		for _, x := range listOf(v) {
			if t, ok := x.(tree); ok {
				if t["target"] != nil {
					t["target"] = numberOr(t["target"])
				}
				if t["published"] != nil {
					t["published"] = textOf(t["published"])
				}
				if t["protocol"] == nil {
					t["protocol"] = "tcp"
				}
				if t["mode"] == nil {
					t["mode"] = "ingress"
				}
				l = append(l, t)
				continue
			}
			more, err := portForms(textOf(x))
			if err != nil {
				if !p.plain {
					return nil, err
				}
				more = []any{textOf(x)}
			}
			l = append(l, more...)
		}
		return l, nil
	case "volumes":
		var l []any
		for _, x := range listOf(v) {
			t, ok := x.(tree)
			if !ok {
				var err error
				if t, err = volumeForm(textOf(x)); err != nil {
					return nil, err
				}
			}
			if t["type"] == "bind" && !strings.HasPrefix(textOf(t["source"]), "$") {
				t["source"] = absolute(folder, textOf(t["source"]))
			}
			l = append(l, t)
		}
		return l, nil
	case "secrets", "configs":
		var l []any
		for _, x := range listOf(v) {
			t, ok := x.(tree)
			if !ok {
				t = tree{"source": textOf(x)}
			}
			l = append(l, t)
		}
		return l, nil
	case "tmpfs", "dns", "cap_add", "cap_drop", "group_add", "profiles", "expose", "label_file", "links", "security_opt", "dns_search", "dns_opt":
		return anyList(texts(v)), nil
	case "healthcheck":
		t, ok := v.(tree)
		if !ok {
			return nil, errors.New("must be a mapping")
		}
		if x, ok := t["test"].(string); ok {
			t["test"] = []any{"CMD-SHELL", x}
		}
		return t, nil
	case "deploy":
		t, ok := v.(tree)
		if !ok {
			return nil, errors.New("must be a mapping")
		}
		if t["labels"] != nil {
			m, err := pairs(t["labels"])
			if err != nil {
				return nil, err
			}
			t["labels"] = m
		}
		return t, nil
	}
	return v, nil
}

// pairs: [A=b, C] and {A: b, C: } are the same. A name without a value stands for that of
// whoever starts it.
func pairs(v any) (tree, error) {
	m := tree{}
	switch x := v.(type) {
	case tree:
		for k, y := range x {
			if y == nil {
				m[k] = nil
			} else if r, ok := y.(resets); ok {
				m[k] = r
			} else {
				m[k] = textOf(y)
			}
		}
	case []any:
		for _, y := range x {
			k, v, has := strings.Cut(textOf(y), "=")
			if has {
				m[k] = v
			} else {
				m[k] = nil
			}
		}
	default:
		return nil, errors.New("must be a list or a mapping")
	}
	return m, nil
}

func textOf(v any) string {
	switch x := v.(type) {
	case nil:
		return ""
	case string:
		return x
	case instead:
		return textOf(x.v)
	case tree, []any, resets:
		return fmt.Sprint(x)
	}
	return fmt.Sprint(v)
}
func listOf(v any) []any {
	switch x := v.(type) {
	case nil:
		return nil
	case []any:
		return x
	case instead:
		return listOf(x.v)
	}
	return []any{v}
}
func texts(v any) (l []string) {
	for _, x := range listOf(v) {
		l = append(l, textOf(x))
	}
	return l
}
func anyList(l []string) []any {
	out := make([]any, len(l))
	for i := range l {
		out[i] = l[i]
	}
	return out
}
func numberOr(v any) any {
	if n, err := strconv.Atoi(textOf(v)); err == nil {
		return n
	}
	return v
}
func yesOr(v any, otherwise bool) bool {
	if b, err := strconv.ParseBool(textOf(v)); err == nil {
		return b
	}
	return otherwise
}

// cutColons splits at ":", but not within ${...} and [...].
func cutColons(s string) (l []string) {
	depth, from := 0, 0
	for i := 0; i < len(s); i++ {
		switch s[i] {
		case '{', '[':
			depth++
		case '}', ']':
			depth--
		case ':':
			if depth == 0 {
				l = append(l, s[from:i])
				from = i + 1
			}
		}
	}
	return append(l, s[from:])
}

// portForms: 8080:80, 127.0.0.1:8080-8081:80-81/tcp.
func portForms(s string) ([]any, error) {
	rest, proto, has := strings.Cut(s, "/")
	if !has {
		proto = "tcp"
	}
	w := cutColons(rest)
	ip, out, in := "", "", w[len(w)-1]
	if len(w) > 1 {
		out = w[len(w)-2]
	}
	if len(w) > 2 {
		ip = strings.Trim(strings.Join(w[:len(w)-2], ":"), "[]")
	}
	wrong := fmt.Errorf("invalid containerPort: %s", s)
	span := func(t string) (int, int, error) {
		a, b, both := strings.Cut(t, "-")
		if !both {
			b = a
		}
		x, err1 := strconv.Atoi(a)
		y, err2 := strconv.Atoi(b)
		if err := errors.Join(err1, err2); err != nil || x < 1 || y > 65535 || y < x {
			return 0, 0, wrong
		}
		return x, y, nil
	}
	a, b, err := span(in)
	if err != nil {
		return nil, err
	}
	one := func(target int, published string) any {
		t := tree{"mode": "ingress", "target": target, "protocol": proto}
		if published != "" {
			t["published"] = published
		}
		if ip != "" {
			t["host_ip"] = ip
		}
		return t
	}
	var l []any
	if out == "" {
		for i := a; i <= b; i++ {
			l = append(l, one(i, ""))
		}
		return l, nil
	}
	x, y, err := span(out)
	if err != nil {
		return nil, err
	}
	if a == b && y > x {
		return []any{one(a, out)}, nil // any of these
	}
	if y-x != b-a {
		return nil, wrong
	}
	for i := a; i <= b; i++ {
		l = append(l, one(i, strconv.Itoa(x+i-a)))
	}
	return l, nil
}

func volumeForm(s string) (tree, error) {
	w := cutColons(s)
	t := tree{"type": "volume"}
	switch {
	case len(w) == 1:
		t["target"] = w[0]
		return t, nil
	case len(w) > 3:
		return nil, fmt.Errorf("invalid spec: %s: too many colons", s)
	}
	t["source"], t["target"] = w[0], w[1]
	if strings.HasPrefix(w[0], ".") || strings.HasPrefix(w[0], "/") || strings.HasPrefix(w[0], "~") || strings.HasPrefix(w[0], "$") {
		t["type"] = "bind"
		t["bind"] = tree{"create_host_path": true}
	}
	if len(w) == 3 {
		for _, m := range strings.Split(w[2], ",") {
			if m == "ro" {
				t["read_only"] = true
			}
		}
	}
	return t, nil
}

func shellWords(s string) ([]string, error) {
	return expand(s, func(n string) (string, bool) { return "$" + n, true }, true)
}

// ---- one over the other ----

// What one thing in a list is called: the one with the same name takes its place.
var listKeys = map[string]func(tree) string{
	"volumes": func(t tree) string { return textOf(t["target"]) },
	"ports": func(t tree) string {
		return fmt.Sprint(t["host_ip"], "|", t["target"], "|", t["published"], "|", t["protocol"])
	},
	"secrets":  func(t tree) string { return textOf(t["source"]) + "|" + textOf(t["target"]) },
	"configs":  func(t tree) string { return textOf(t["source"]) + "|" + textOf(t["target"]) },
	"env_file": func(t tree) string { return textOf(t["path"]) },
}

func lay(under, over tree, at string) {
	for k, v := range over {
		old, was := under[k]
		switch x := v.(type) {
		case resets:
			under[k] = x
			continue
		case instead:
			under[k] = x.v
			continue
		case tree:
			if o, ok := old.(tree); ok {
				// A network or a volume that is described anew is still one thing.
				lay(o, x, k)
				continue
			}
		case []any:
			o, ok := old.([]any)
			if !ok || k == "command" || k == "entrypoint" || k == "test" {
				break
			}
			key := listKeys[k]
			l := slices.Clone(o)
			for _, y := range x {
				i := -1
				if t, ok := y.(tree); ok && key != nil {
					i = slices.IndexFunc(l, func(z any) bool { u, ok := z.(tree); return ok && key(u) == key(t) })
				} else {
					i = slices.IndexFunc(l, func(z any) bool { _, isTree := z.(tree); return !isTree && textOf(z) == textOf(y) })
				}
				if i >= 0 {
					l[i] = y
				} else {
					l = append(l, y)
				}
			}
			under[k] = l
			continue
		case nil:
			if was && old != nil {
				continue
			}
		}
		under[k] = v
	}
}

// settled takes out what was taken back, and what stands for a whole.
func settled(t tree) {
	for k, v := range t {
		switch x := v.(type) {
		case resets:
			delete(t, k)
		case instead:
			t[k] = x.v
			if u, ok := x.v.(tree); ok {
				settled(u)
			}
		case tree:
			settled(x)
		}
	}
}

// ---- is it possible ----

func (p *project) check() error {
	for _, n := range slices.Sorted(maps.Keys(p.services)) {
		s := p.services[n]
		if textOf(s["image"]) == "" && s["build"] == nil {
			return fmt.Errorf("service %q has neither an image nor a build context specified", n)
		}
		deps, _ := s["depends_on"].(tree)
		for d, how := range deps {
			if p.all[d] == nil {
				if t, _ := how.(tree); !yesOr(t["required"], true) {
					delete(deps, d)
					continue
				}
				return fmt.Errorf("service %q depends on undefined service %q: invalid compose project", n, d)
			}
			if p.services[d] == nil {
				if t, _ := how.(tree); !yesOr(t["required"], true) {
					delete(deps, d)
				} // else it is found out when it is to be started
			}
		}
		nets, _ := s["networks"].(tree)
		if s["network_mode"] != nil && len(nets) > 0 {
			return fmt.Errorf("service %s declares mutually exclusive `network_mode` and `networks`: invalid compose project", n)
		}
		if s["networks"] == nil && s["network_mode"] == nil {
			s["networks"] = tree{"default": nil}
			nets = s["networks"].(tree)
		}
		for net := range nets {
			if _, ok := p.networks[net]; !ok {
				if net != "default" {
					return fmt.Errorf("service %q refers to undefined network %s: invalid compose project", n, net)
				}
				p.networks["default"] = tree{}
			}
		}
		for _, v := range listOf(s["volumes"]) {
			t, _ := v.(tree)
			if from := textOf(t["source"]); t["type"] == "volume" && from != "" && !p.plain {
				if _, ok := p.volumes[from]; !ok {
					return fmt.Errorf("service %q refers to undefined volume %s: invalid compose project", n, from)
				}
			}
		}
	}
	for _, part := range []struct {
		what tree
		by   string
	}{{p.networks, "_"}, {p.volumes, "_"}, {p.secrets, "_"}, {p.configs, "_"}} {
		for n, v := range part.what {
			t, _ := v.(tree)
			if t == nil {
				t = tree{}
				part.what[n] = t
			}
			if t["name"] == nil {
				if e, ok := t["external"].(tree); ok {
					t["name"], t["external"] = e["name"], true
				} else if yesOr(t["external"], false) {
					t["name"] = n
				} else {
					t["name"] = p.name + part.by + n
				}
			}
			if t["labels"] != nil {
				m, err := pairs(t["labels"])
				if err != nil {
					return err
				}
				t["labels"] = m
			}
		}
	}
	_, err := p.order(slices.Collect(maps.Keys(p.services)))
	return err
}

// order puts services behind those that they depend on.
func (p *project) order(names []string) ([]string, error) {
	slices.Sort(names)
	var out []string
	state := map[string]int{}
	var visit func(n string) error
	visit = func(n string) error {
		if state[n] == 2 {
			return nil
		}
		if state[n] == 1 {
			return fmt.Errorf("dependency cycle detected: %s", n)
		}
		state[n] = 1
		deps, _ := p.all[n]["depends_on"].(tree)
		for _, d := range slices.Sorted(maps.Keys(deps)) {
			if slices.Contains(names, d) {
				if err := visit(d); err != nil {
					return err
				}
			}
		}
		state[n] = 2
		out = append(out, n)
		return nil
	}
	for _, n := range names {
		if err := visit(n); err != nil {
			return nil, err
		}
	}
	return out, nil
}

// wanted are the services that somebody named, or all, with what they depend on.
func (p *project) wanted(names []string, alone bool) ([]string, error) {
	if len(names) == 0 {
		return p.order(slices.Collect(maps.Keys(p.services)))
	}
	all := map[string]bool{}
	var add func(n string) error
	add = func(n string) error {
		if all[n] {
			return nil
		}
		s := p.all[n]
		if s == nil {
			return fmt.Errorf("no such service: %s", n)
		}
		all[n], p.services[n] = true, s
		if alone {
			return nil
		}
		deps, _ := s["depends_on"].(tree)
		for d := range deps {
			if err := add(d); err != nil {
				return err
			}
		}
		return nil
	}
	for _, n := range names {
		if err := add(n); err != nil {
			return nil, err
		}
	}
	if err := p.check(); err != nil {
		return nil, err
	}
	return p.order(slices.Collect(maps.Keys(all)))
}

// ---- files with environment ----

type envLine struct {
	name, value string
	has         bool // false: only a name
}

var envName = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_.-]*`)

func readEnv(file string, look func(string) (string, bool)) (l []envLine, err error) {
	b, err := os.ReadFile(file)
	if err != nil {
		return nil, err
	}
	own := map[string]string{}
	vars := func(n string) (string, bool) {
		if v, ok := look(n); ok {
			return v, true
		}
		v, ok := own[n]
		return v, ok
	}
	s := strings.ReplaceAll(strings.TrimPrefix(string(b), "\ufeff"), "\r\n", "\n")
	for line := 1; s != ""; line++ {
		wrong := func(why string) error { return fmt.Errorf("%s: line %d: %s", file, line, why) }
		end := strings.IndexByte(s, '\n')
		if end < 0 {
			end = len(s)
		}
		t := strings.TrimLeft(s[:end], " \t")
		if t == "" || t[0] == '#' {
			s = s[min(end+1, len(s)):]
			continue
		}
		s = s[strings.Index(s, t):]
		if r, ok := strings.CutPrefix(s, "export "); ok {
			s = strings.TrimLeft(r, " \t")
		}
		name := envName.FindString(s)
		if name == "" {
			return nil, wrong("this is no name of a variable")
		}
		s = strings.TrimLeft(s[len(name):], " \t")
		if s == "" || s[0] == '\n' || s[0] == '#' {
			v, ok := look(name)
			l = append(l, envLine{name, v, ok})
			if i := strings.IndexByte(s, '\n'); i >= 0 {
				s = s[i+1:]
			} else {
				s = ""
			}
			continue
		}
		if s[0] != '=' && s[0] != ':' {
			return nil, wrong("after the name there has to be a =")
		}
		s = strings.TrimLeft(s[1:], " \t")
		v := ""
		if s != "" && (s[0] == '"' || s[0] == '\'') {
			q := s[0]
			i := 1
			var b strings.Builder
			for ; i < len(s) && s[i] != q; i++ {
				if s[i] == '\\' && i+1 < len(s) {
					if n := s[i+1]; q == '"' {
						i++
						switch n {
						case 'n':
							b.WriteByte('\n')
						case 'r':
							b.WriteByte('\r')
						case 't':
							b.WriteByte('\t')
						case '$':
							b.WriteString("\x00")
						case '"', '\\':
							b.WriteByte(n)
						default:
							b.WriteByte('\\')
							b.WriteByte(n)
						}
						continue
					} else if n == '\'' {
						i++
						b.WriteByte(n)
						continue
					}
				}
				b.WriteByte(s[i])
			}
			if i >= len(s) {
				return nil, wrong("a quote has no end")
			}
			line += strings.Count(s[:i], "\n")
			s = s[i+1:]
			if v = b.String(); q == '"' {
				if v, err = expandText(v, vars); err != nil {
					return nil, wrong(err.Error())
				}
				v = strings.ReplaceAll(v, "\x00", "$")
			}
			if i := strings.IndexByte(s, '\n'); i >= 0 {
				s = s[i+1:]
			} else {
				s = ""
			}
		} else {
			i := strings.IndexByte(s, '\n')
			if i < 0 {
				i = len(s)
			}
			v = s[:i]
			s = s[min(i+1, len(s)):]
			if c := strings.Index(v, " #"); c >= 0 {
				v = v[:c]
			} else if strings.HasPrefix(v, "#") {
				v = ""
			}
			if v, err = expandText(strings.TrimRight(v, " \t"), vars); err != nil {
				return nil, wrong(err.Error())
			}
		}
		own[name] = v
		l = append(l, envLine{name, v, true})
	}
	return l, nil
}
