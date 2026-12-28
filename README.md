# fridolin-os

A very light operating system of its own for fridolin and FrIDE: own kernel,
drivers, file system, network and updates. No Linux kernel, no Docker.

It runs in two places: the GMKtec EVO-X1 Pro (AMD Ryzen AI 9 HX 470) and a
virtual machine.

Status: milestone 0 passed on 28 December 2026. The kernel starts in a virtual
machine, on x86-64 and on ARM, and runs the unmodified Linux build of Claude
Code. Files live in memory only, there is no network beyond the machine itself,
and it does not start on the real PC yet. What comes next is in
[docs/PLAN.md](docs/PLAN.md).

## Try it

You need Rust (through `rustup`), Go, QEMU, Python 3 and Docker. Docker only
fetches the ordinary programs (bash, git, Python, Node, Claude Code); nothing of
it is in the system. The build takes about 2 GB of disk for each processor type,
in `out/`, and 3 GB more with fridolin.

Build everything and start it, with a shell on this terminal:

```bash
make run
```

Build everything and run all checks, each in a virtual machine of its own:

```bash
make check
```

Leave the shell with `exit`: that switches the machine off.

| Addition | Meaning |
| --- | --- |
| `ARCH=arm64` | ARM instead of x86-64. On a Mac with an M processor this is much faster, because nothing is emulated |
| `RUNS=100` | Claude Code has to work 100 times in a row instead of 3 |
| `ONLY="git claude"` | Only these checks. Their names are in [tests/steps.txt](tests/steps.txt) |
| `JOBS=2` | Virtual machines at once. Without it: half the processors, at most 5 |

`make lint` runs the compiler's stricter checks.

Claude Code inside the machine, against a fake AI server (there is no network
and no login in milestone 0):

```bash
make check ARCH=arm64 ONLY=console
```

## What is where

| Folder | What |
| --- | --- |
| `kernel/` | The kernel, in Rust, without any outside code. Everything that depends on the processor is in `kernel/src/arch/`, one folder each |
| `init/` | The first program, in Go: starts a shell or one job, then switches off |
| `tools/` | Runs on your computer: builds the program image, starts the virtual machine, runs the checks |
| `image/` | The list of ordinary programs and a few settings files |
| `tests/` | The checks. They run on real Linux too, which is how we know what is right |
| `docs/` | The plan and the recordings of what programs ask of a kernel |

## Looking inside

`out/vm` starts a built system directly, for example
`out/vm -arch arm64 -job 'git --version' -time 30`. `-append` hands options to
the kernel:

| Option | Meaning |
| --- | --- |
| `trace=1`, `trace=2` | Print failed calls, or all calls, of every program |
| `dump=5` | Every 5 seconds, print what each thread is doing |
| `faults=1` | Print details when a program crashes |
