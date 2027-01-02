# fridolin-os

A very light operating system of its own for fridolin and FrIDE: own kernel,
drivers, file system, network and updates. No Linux kernel, no Docker.

It runs in two places: the GMKtec EVO-X1 Pro (AMD Ryzen AI 9 HX 470) and a
virtual machine.

Status: 2 January 2027, milestone 4c. In a virtual machine, on x86-64 and on
ARM, it runs the unmodified Linux build of Claude Code and the real fridolin with
its brains, each brain behind walls of its own. It can be a node of a fridolin that
runs elsewhere. On x86-64 it also runs FrIDE with its buckets, each a virtual machine
of our own. It installs itself from a USB stick, starts from its disk, encrypts it if you
want, and updates itself with a way back. And it makes PCs out of nothing, in which an
unchanged Windows 11 runs, seen and used in the browser: [WINDOWS.md](docs/WINDOWS.md).
And it runs ready-made Linux containers from Docker Hub, with Docker's commands but without
Docker: [CONTAINERS.md](docs/CONTAINERS.md).
**On the real PC nobody has tried it yet.**
What was tested and what comes next is in [docs/PLAN.md](docs/PLAN.md).

## Try it

You need Rust (through `rustup`), Go, QEMU, Python 3 and Docker. Docker only
fetches the ordinary programs (bash, git, Python, Node, Claude Code) and holds the
compiler for `containers/`; nothing of it is in the system. The build takes about 2 GB of disk for each processor type,
in `out/`, and 3 GB more with fridolin.

Build everything and start it, with a network, a disk that is kept in `out/`, and
a shell on this terminal:

```bash
make run
```

The same with fridolin, from the checkout in `../fridolin`. Its dashboard is then
at http://127.0.0.1:18765; `fridolin open --print` in the shell shows the link to
log in. WhatsApp is always off. FrIDE is there too, from a checkout in `../fride`, at
http://127.0.0.1:17777; its buckets need `ARCH=amd64`, which a Mac emulates slowly. The
page with [PCs for Windows](docs/WINDOWS.md) is at http://127.0.0.1:17779, with a link from
`pc open` in the shell, and needs `ARCH=amd64` too:

```bash
make fridolin
```

Installing it from a stick, on the PC or in a virtual machine, and updating it:
[docs/INSTALL.md](docs/INSTALL.md).

Windows and other ordinary systems, each in a virtual machine of ours, seen in the browser:
[docs/WINDOWS.md](docs/WINDOWS.md).

PostgreSQL, nginx and whatever else comes as a container, in the shell that `make fridolin` or
`make node` shows (`make run` has no services): `containers run -d --name web -p 8080:80 nginx`,
then `curl localhost:8080`. More in [docs/CONTAINERS.md](docs/CONTAINERS.md).

A machine that joins your running fridolin as a node, step by step:
[docs/NODE.md](docs/NODE.md). Your fridolin itself stays where it is.

```bash
make node
```

Build everything and run all checks, each in a virtual machine of its own:

```bash
make check
```

`sys off` switches the machine off. `sys` alone shows how everything is, `sys log
fridolin` what a service said.

| Addition | Meaning |
| --- | --- |
| `ARCH=arm64` | ARM instead of x86-64. On a Mac with an M processor this is much faster, because nothing is emulated |
| `RUNS=100` | Claude Code has to work 100 times in a row instead of 3 |
| `ONLY="git claude"` | Only these checks. Their names are in [tests/steps.txt](tests/steps.txt) |
| `JOBS=2` | Virtual machines at once. Without it: half the processors, at most 5 |

`make lint` runs the compiler's stricter checks.

`make guest-check` (x86-64) puts an ordinary Linux into a PC of ours, Debian's with Intel's
network driver, and lets it use the network, the serial port and the power switch. Docker
builds its disk; it is no part of the system.

Checks with the real fridolin. They need its checkout, so GitHub does not run them:

| Command | What it does |
| --- | --- |
| `make fridolin-check` | Opens the dashboard by program, changes something, pulls the plug, looks again |
| `make fridolin-inside` | Runs fridolin's own tests inside our system, then a core with two brains, one of them hostile. `ONLY=brains` for that alone |
| `make fridolin-node` | Two machines, a core and a node, in a Tailscale network of their own. `MINUTES=60` goes on longer |
| `make fridolin-move` | The core moves: from Docker to this system and back, and between two machines with it |
| `make fridolin-published` | The newest published fridolin comes to a core and to its node. Needs the internet |
| `make fride-check` | x86-64 only. FrIDE with two buckets at work, one of which crashes; then FrIDE's own tests with real sandboxes. `ONLY=two` for the first alone |

## What is where

| Folder | What |
| --- | --- |
| `kernel/` | The kernel, in Rust, without any outside code. Everything that depends on the processor is in `kernel/src/arch/`, one folder each |
| `loader/` | What the firmware starts, in Rust: chooses one of the two versions on the disk and starts it |
| `parts/` | How the system lies on a disk, in Go: partitions, versions, updates and their signatures, passwords. The builder, the installer and the updater use it |
| `init/` | The first program, in Go: network addresses, clock, data disk, services; also the commands `sys`, `bwrap`, `sbx` and `pc`, the installer, and the services that keep the buckets and the PCs |
| `pc/` | An ordinary PC as a program, in Go: the disk, screen, keyboard and network card that Windows finds in its virtual machine |
| `containers/` | The command `containers` and its service, in [Blood](https://blood-lang.org/), a very new language: an experiment. It runs without any rights of its own |
| `tools/` | Runs on your computer: builds the program image, starts the virtual machine, runs the checks |
| `image/` | The list of ordinary programs and a few settings files |
| `tests/` | The checks. They run on real Linux too, which is how we know what is right |
| `docs/` | The plan, how the [file system](docs/DISK.md), the [network](docs/NETWORK.md), the [cells](docs/CELLS.md), the [buckets](docs/BUCKETS.md), the [PCs for Windows](docs/WINDOWS.md) and the [containers](docs/CONTAINERS.md) work, how to [install and update](docs/INSTALL.md), how to make a [node](docs/NODE.md), and the recordings of what programs ask of a kernel |

## Looking inside

`out/vm` starts a built system directly, for example
`out/vm -arch arm64 -job 'git --version' -time 30`; with `-up -net user -disk FILE`
in the whole system. `-append` hands options to
the kernel:

| Option | Meaning |
| --- | --- |
| `trace=1`, `trace=2` | Print failed calls, or all calls, of every program |
| `dump=5` | Every 5 seconds, print what each thread is doing |
| `faults=1` | Print details when a program crashes |

Inside the system, `echo 2 > /proc/sysrq-trigger` begins to print all calls, `echo 0` ends
it. `/proc/cells` lists the cells and what each uses, `/proc/slabinfo` what
the kernel keeps for itself.

## Thanks

To [Capybara](https://github.com/adrianliechti/capybara), an operating system in Go that
came before this one. It showed that a small system of one's own can run ordinary Linux
programs, and several ideas here come from it, such as two versions of the system side by
side with an automatic way back. None of its code is in here. The list of what we owe it is in
[docs/PLAN.md](docs/PLAN.md#what-we-take-from-capybara).
