# Containers

`containers` runs ready-made Linux programs from Docker Hub and other registries, with the
commands Docker has: PostgreSQL, Redis, nginx, Grafana and the like. There is no Docker in it
and no virtual machine. Each container is a [cell](CELLS.md) of our kernel.

## Using it

```
containers run -d --name db -e POSTGRES_PASSWORD=secret -v data:/var/lib/postgresql/data postgres:17
containers run -d --name web -p 8080:80 --restart unless-stopped nginx
containers ps
containers logs -f web
containers exec -it db psql -U postgres
containers stop web
containers rm -v web
```

To try it on your computer: `make fridolin` or `make node`, and type these in its shell. `make run`
starts the bare system without services, so without containers too.

Whoever knows Docker knows the commands. `containers help` lists them:

| | |
| --- | --- |
| Containers | `run` `create` `start` `stop` `restart` `kill` `rm` `ps` `logs` `exec` `attach` `wait` `port` `top` `rename` `inspect` |
| Images | `pull` `images` `tag` `rmi` |
| Volumes, networks | `volume ls, create, rm, inspect, prune`; `network ls, create, rm, inspect, prune` |
| Making images | `build`, also as `buildx build`, `commit` |
| Several that belong together | `compose` with `up` `down` `ps` `logs` `exec` `run` `build` `pull` `config` `start` `stop` `restart` `kill` `rm` `create` `scale` `images` `port` `top` `cp` `ls` `wait` |
| Files | `cp` |
| The rest | `stats` `system prune` `image prune` `container prune` `info` `version` |

The output looks as Docker's does, `--format`, `--filter` and the codes at the end too, so
scripts can go on. **On the system itself the command is not called `docker`**, because not
everything is there: a program that finds `docker` expects all of it. In a [bucket](BUCKETS.md#containers-in-a-bucket)
it is, with `docker-compose`, because the scripts of projects call it so. There is no socket for
Docker's own interface, neither here nor there.

**Who may use it:** root, and who is in the group `containers`. With Docker that group is as
good as root. Here it is not: the service is an ordinary user.

**Projects.** `containers compose up -d` in a folder with a `compose.yaml` does what one expects:
it makes or fetches the images, then networks, volumes and containers, and starts them in the
right order. Of all that only what changed is made anew the next time. `containers build -t NAME .`
makes an image from a `Dockerfile`, and steps that did not change are not done again.

**After a restart** of the system a container starts again if it was made with `--restart
always` or `unless-stopped` and nobody had stopped it.

## What a container can do

| | |
| --- | --- |
| **Users** | It has its own root and 65,535 others. Outside they are nobody: numbers that no file of the system belongs to |
| **Files** | Its image, its volumes, and the folders it was given. Of a folder from outside it sees what the user `containers` may see, so a folder with secrets that only its owner can read stays closed, even if somebody hands it in by mistake. To let it write there, give the folder to that user, or better use a volume |
| **Programs** | Sees only its own. Its first one is number 1 |
| **Other machines** | May call the internet and the local network, as with Docker. `--network none` takes that away |
| **This computer** | **Nothing.** Not fridolin, not FrIDE, not what listens only on this computer, nor by the computer's address in the network. Docker lets it |
| **Other containers** | Those in the same network, by name or address. Everybody is in `bridge` at first; `network create` makes others |
| **From outside** | Only the ports opened with `-p`. They lead straight into the container: no program stands between, and it sees who really calls |
| **Memory, processes** | Half of the machine and 4,096, or `-m` and `--pids-limit`. Whoever wants more loses one of its own programs, never one of somebody else |
| **Rights** | At most those that concern itself. There is no `--privileged`, and no way to get one |

## What is different from Docker

| | |
| --- | --- |
| `--privileged` `--device` `--gpus` `--ipc` `--pid` `--userns` `--volumes-from` `--link` `--ip`, networks of the kind `container:` | are refused |
| `--cpus` and the like | have no effect, and it says so. All cells share the processors fairly |
| `--network host` | can call others, but nothing leads in. It says so, too |
| `save` `load` `push` `login` `events` `update` `pause`, and `compose` with `watch` `attach` `push` | do not exist yet |
| `build` | is done by the one who asks, and only the steps with `RUN` and the unpacking run in cells. For other processors, with several outputs, or with a syntax of its own (`# syntax=` beyond the usual one) it does not work. `ADD` from git does not exist |
| `compose` | says for each word in a file that has no effect here that it has none, and refuses those without which the project would be another one (`privileged`, `devices`, `network_mode: service:…`) |
| Networks with `internal: true` | are like all others. It says so |
| A plain shell as the first program | ends at once with `stop`. With Docker it takes ten seconds, because nobody tells it |
| `--restart always` after `containers stop` | stays off after a restart of the system, as `unless-stopped` does |
| What a container says | the last 20 MB or so are kept |
| Images | come for this processor only: an image that exists only for x86-64 does not run on ARM |

## Tried with the real images

Straight from Docker Hub, in a virtual machine: on ARM all of these, on x86-64 (emulated) alpine,
hello-world, nginx, redis, postgres, python and syncthing.

- **Systems:** alpine with `apk`, debian with `apt`, ubuntu, fedora, busybox, hello-world
- **Languages:** node with `npm`, python with `pip`, golang, php with Apache, tomcat
- **Data:** postgres, mariadb, mongo, redis, memcached, rabbitmq, nats
- **The web:** nginx, httpd, caddy, traefik
- **For oneself:** grafana, prometheus, gitea, vaultwarden, n8n, uptime-kuma, searxng, AdGuard
  Home, registry; and from linuxserver.io, which bring a small system of their own (s6), heimdall
  and syncthing

| Not as it is | Why |
| --- | --- |
| elasticsearch | insists on filters for calls (seccomp), which our kernel does not have |
| pihole | wants to give single rights to a program's file. It names the way out itself, and runs with it: `-e DNSMASQ_USER=root` |

## How it is built

| Part | What | Language |
| --- | --- | --- |
| The command | Hands over what was typed, its terminal and its files | Blood |
| The service | Ordinary user 10004. Plans containers, keeps the list, answers. **Only there while a container runs or somebody asks** | Blood |
| A keeper for each container that runs | Starts the cell, writes down what it says, restarts it, looks whether it is well | Blood |
| `docker` | `build`, `compose`, `cp` and `commit`. Runs as whoever typed it, reads the project with the rights of that one, and asks the service for everything else, as a person could | Go |
| `images` | Fetches from a registry, checks every part against its number, unpacks. In a cell of its own, where nothing is but the folder to fill, because it is the one that reads archives made by strangers | Go |
| The cell | Everything that is a wall | The kernel, Rust |

The first three are one program of 1 MB, `containers/*.blood`. **It is not trusted:** it has
no rights but those of its user, and may open ports below 1024. So a mistake in it, or in its very young compiler, can spoil
containers and nothing else.

**An image is a volume, and a container is a copy of it** ([DISK.md](DISK.md)): a copy takes no
time and no room, and only what is changed afterwards is stored. Each layer of an image is a
volume too, so images with the same beginning share it. A step of a build is the same: what the
container that did it has changed becomes a layer by giving its volume another name.

**Where things are:** `/data/containers` has a folder for each container (what it is, its state,
what it said), the list of images, the networks and the volumes.

### Blood

[Blood](https://blood-lang.org/) is a new language. Its first version came out on 22 December
2026, and calls itself an early version. Using it here is an experiment. What became of it is in
[PLAN.md](PLAN.md#milestone-4c-containers-the-result). The compiler is fixed to one version
(0.0.30) by its checksum, in `containers/Dockerfile`. It runs there only, without a network, and
nothing of it is in the system.

To change something:

```bash
make ARCH=arm64 system            # compiles, and runs the program's own tests
make ARCH=arm64 check ONLY="containers c-running c-terminals c-logs c-places c-nets c-staying c-building c-moving c-composing"
```

A new version of the compiler needs all checks on both processors.

## How it is tested

| | |
| --- | --- |
| `containers` | Fetching and unpacking, from a registry of our own that also lies, breaks off and sends archives that want out |
| `c-running` `c-terminals` `c-logs` `c-places` `c-nets` `c-staying` | The commands, as a person types them; a hundred containers one after the other, thirty at once; keepers and the service killed at the worst moment |
| `c-building` `c-moving` `c-composing` | Images made from a `Dockerfile` with all it may say, files in and out, and whole projects, as an ordinary user types it: the agent of a bucket, in a system like the inside of one |
| `buckets` | A project with containers in a real bucket, x86-64 |
| `system` | A container in the whole system that is there again after a restart, and who may use it |
| `people` `shm` | What the kernel does for them |

Real images need the internet, so no check uses them. They were tried by hand.

## Known gaps

| Gap | Matters when |
| --- | --- |
| No filters for calls (seccomp) | A program insists on them: Elasticsearch. Containers need none for their walls |
| No rights on single files (`setcap`) | An image sets them while it starts: Pi-hole. Those that are in an image already are not needed, each container may use every port |
| No ports for UDP lead in | A name server, a game, QUIC (HTTP/3) |
| Nothing for `ping` (raw sockets), and no io_uring | Programs manage without io_uring, all we tried |
| Networks have IPv4 only | Something inside wants to be called by IPv6 |
| No layers packed with zstd | An image that has nothing else. It says so |
| No login at a registry | Private images. And Docker Hub counts how many images an address fetches |
| No virtual machine around them | The wall is our kernel, as for fridolin's brains. For code you do not trust at all take a [bucket](BUCKETS.md) |
