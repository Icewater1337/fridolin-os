# Plan: a native OS for fridolin

28 December 2026. Status: started, for one PC model (GMKtec EVO-X1 Pro) and for
virtual machines. The FrIDE side is a plan of its own (FRIDE-BUCKETS.md) and is
not started.

## The short version

- We write our own kernel, drivers, file system, network stack, updater and
  hypervisor. There is no Linux kernel and no Docker in it.
- The kernel answers the same calls that Linux answers to programs. Claude
  Code exists only as a finished program for Linux, macOS and Windows, so
  this is the only way to run it unchanged. fridolin, FrIDE, git, Python and
  Node then run unchanged too.
- fridolin runs directly on this system, as core or as node. Its brains run
  in light walls the kernel enforces ("cells").
- FrIDE's buckets ("private", "work", "fridolin") are small virtual
  machines that run **our own kernel again**. A crash or break-in inside one
  bucket stops at that bucket.
- The first milestone answers the one question that can kill the project:
  does the unmodified Claude Code run on our kernel? If not, we stop there.
- It is built for two places, and both stay supported: the GMKtec EVO-X1 Pro,
  and a virtual machine. All development and testing happens in virtual
  machines; the PC joins in milestone 4.

## What was measured (28 December 2026)

Claude Code 2.1.351, git, node, fridolin and FrIDE ran in a throwaway
container from fridolin's image (arm64), with a fake AI server, and every
kernel call was recorded. Claude ran a shell command that used git, Python
and Node.

| Finding | Value | What it means for the kernel |
| --- | --- | --- |
| Different kernel calls used by all five together | 105 | A finite list. Real work will add more; plan for about 180 |
| Claude Code's program file | 340 MB, 11 segments, fixed at addresses 2 MB to 398 MB | The kernel must live in the upper half of the address space and leave the lower half free |
| Address space Claude reserves at start | 32 GB, 4 GB and 1 GB blocks | Reserving must cost nothing; memory is given out on first touch |
| Claude Code's memory in that run | 147 MB | Its program file must be shared between runs and loaded on demand |
| Asynchronous I/O (`io_uring`) refused | Claude and node carried on | Not needed at first |
| Memory of a core in use | 724 MB, 110 processes and threads | 8 GB is plenty for a core without buckets |

Limits of the measurement: one short run, no real AI server, no MCP servers,
no FrIDE agent in a terminal. Terminals (PTYs), voice notes, backups and the
site were not traced. Milestone 0 repeats it with these.

## What we take from Capybara

[Capybara](https://github.com/adrianliechti/capybara) is an operating system
in Go, started on 22 December. It has about 96,000 lines including tests. It
boots on emulated PCs and a real Raspberry Pi 5 and runs ordinary Linux
programs such as Python and DuckDB. That is the best evidence that this
approach works.

**Ideas we take over**

- Linux programs run directly on an own kernel, with upstream test suites
  (Go, Rust, Python) as the compatibility check.
- Two system slots, a new version on trial, automatic way back. The whole
  decision is one disk sector.
- The crash record survives a restart, a watchdog catches hangs, and
  automatic starts stop after three crashes in a row.
- Tests of the updater cut the power at every single disk write. We do the same
  for the file system.
- Roomette, a Linux that runs inside a program, as a possible later extra for
  software that needs a real Linux. It is MIT-licensed. It contains a Linux
  kernel, so it is not part of this plan.

**Why not build on Capybara itself**

- **No licence.** The repository has none, so its code may not be copied.
  Ideas are free. If it gets a licence, we can look again.
- **Its limits are in its foundations.** Claude Code does not load on it
  today, and FrIDE could not work on it:

| Capybara | We need |
| --- | --- |
| Programs up to 288 MB, 8 segments, a gap at 128 to 256 MB | 340 MB, 11 segments, across that gap |
| 12 processes in total | Hundreds |
| No terminals for programs (PTYs) | FrIDE is built on them |
| 4,096 files and folders per volume, 16 levels | One `node_modules` has more |
| No shared file memory with write-back | The databases' write-ahead log (WAL) |
| IPv4 only, one user identity | IPv6 and separated identities |

## Decisions

| Question | Choice | Why |
| --- | --- | --- |
| Kernel language | **Rust** | The kernel is the wall between secrets that must stay apart. Rust rules out most memory errors at compile time. Go in a kernel means giving up its memory management and goroutines and relying on Go internals that change between releases |
| Everything above the kernel | **Go** | Same language as fridolin and FrIDE |
| Program interface | Linux's calls, plus a few of our own for cells, buckets and updates | Claude Code runs unchanged |
| Processors | x86-64 first: it is the PC's, and a milestone passes only there. ARM second, from M0 on | A Mac with an M processor can only emulate x86-64, slowly. The ARM build runs there in a virtual machine at nearly full speed |
| Where it runs | The GMKtec EVO-X1 Pro and virtual machines, from one image per processor type | Nothing else is supported at first. Virtual machines are a product target, not only a test tool |
| Walls for brains | Cells: enforced by the kernel | Cheap, start in milliseconds, replace bubblewrap |
| Walls for FrIDE buckets | Virtual machines running our own kernel | Buckets build and run unknown code. A young kernel will have bugs, and a crash in a bucket must not take WhatsApp down |
| File system | Our own: never overwrites live data, checksums, snapshots, one volume per cell and bucket | Snapshots make updates, bucket copies and backups cheap |
| Outside code in the kernel | None. Existing parts only above it: cryptography, Tailscale (already inside fridolin), programs from Debian | "From scratch" where it matters, no self-made cryptography |

**Where "from scratch" ends.** Claude Code needs a normal set of programs
around it: bash, the C library, git, search tools, Python, Node. We take them
as finished packages. They are programs, not the operating system, but it is
worth saying plainly.

## How it fits together

```
┌──────────────────────────── one machine ─────────────────────────────┐
│ cell: fridolin       cell: brain A   cell: brain B     cell: FrIDE   │
│ (core or node)       claude          claude            front (UI)    │
│                                                                      │
│ ┌ bucket "private" ┐  ┌ bucket "work" ──┐  ┌ bucket "fridolin" ┐     │
│ │ FrIDE engine     │  │ FrIDE engine    │  │ FrIDE engine      │     │
│ │ all workspaces   │  │ all workspaces  │  │ all workspaces    │     │
│ │ its secrets      │  │ its secrets     │  │ its secrets       │     │
│ │ our kernel       │  │ our kernel      │  │ our kernel        │     │
│ └──────────────────┘  └─────────────────┘  └───────────────────┘     │
├──────────────────────────────────────────────────────────────────────┤
│ our kernel: programs, memory, files, network, cells, hypervisor      │
├──────────────────────────────────────────────────────────────────────┤
│ our loader (UEFI) · two system slots · data disk                     │
└──────────────────────────────────────────────────────────────────────┘
```

**Cell.** A group of processes with its own volume, process list, network
rules, memory and processor limits and a list of granted secrets. Everything
is denied unless granted. A cell cannot create a less restricted cell.
Today's bubblewrap rules (`internal/sandbox/bwrap.go`) translate one to one.

**Bucket.** A virtual machine with one volume and one network card behind
the host's allowlist. It takes memory as it needs it and gives it back. It
sees nothing of the host and nothing of other buckets.

**Secrets.** One store on the host, encrypted. A cell or bucket receives only
its own, in memory, at start. For git and API tokens a second mode keeps the
real token outside and the host adds it to outgoing requests, as the Docker
Sandboxes do today.

**Updates.** The system and fridolin update separately. The system uses the
two slots. fridolin updates itself as it does on other machines. This
fixes the problem from the Linux-based FridolinOS, where a core move would
have been refused because of different versions.

## What changes in fridolin

Small, and each a normal pull request to `main` once milestone 2 needs it:

1. A cell backend beside bubblewrap and macOS's sandbox
   (`internal/sandbox`, `internal/app/sandbox_runtime.go`).
2. The host secrets store of the new system (`internal/hostsecrets`).
3. Running as a core without a container: service handling, `core`
   commands and the move (`internal/cli/core.go`, `internal/nodeagent/coremove_native.go`).
4. FrIDE buckets instead of FrIDE instances: see the FrIDE plan.

Tailscale needs no driver: fridolin already carries its own copy inside
(`internal/tailnet`), as nodes in a box use it today.

## Milestones

Each ends with a check that either passes or does not.

**M0: Claude Code runs on our kernel (go or no-go).**
In virtual machines: x86-64 decides, ARM follows. Start-up, memory, processes,
threads, signals, pipes, local sockets, terminals, a file system in memory, the
parts of `/proc` that programs read.
*Done when* the unmodified Claude Code completes today's scripted run (shell,
git commit, Python, Node, fake AI server) 100 times in a row, and an
interactive session works in a terminal. *If it fails for a reason we cannot
fix, we stop and decide again.*

**M1: disk and network.** Our file system and network stack, on the
emulator's devices.
*Done when* fridolin's dashboard opens from the Mac, Claude Code answers over
the real internet (a person types the login), and SQLite survives 10,000 simulated
power cuts without a lost confirmed write.

**M2: cells, and fridolin as a node.**
*Done when* fridolin's sandbox tests pass with cells, a set of hostile
programs cannot read, signal, reach or exhaust anything outside its cell, and
the machine has run as a node of a fridolin in use for a week in a virtual
machine.

**M3: buckets.** The hypervisor (AMD-V first) and the bucket service for FrIDE.
All workspaces of a bucket run in the same virtual machine; the bucket is the
wall, never the workspace.
*Done when* FrIDE runs a real task in two buckets at once, neither can see
the other's files, secrets or network, and a deliberately crashed bucket
leaves fridolin untouched.

**M4: the GMKtec EVO-X1 Pro.** Loader, fast disks (NVMe), wired network (Intel
I226-V), USB keyboard, screen, installer stick, updates with a way back.
*Done when* the PC installs from the stick, survives pulling the plug during
an update, and runs as a node for two weeks. The same version also installs
and updates in a virtual machine.

**M5: the core moves in.** Only with an explicit yes from whoever runs that core.
*Done when* the core has moved there and back once, a backup made there was
restored elsewhere, and WhatsApp stayed paired.

**Later:** service images (Postgres and similar, unpacked and run as cells,
without Docker), Raspberry Pi, WiFi, Codex and Antigravity as add-ons.

Size targets, checked from M1 on: kernel and our services under 20 MB; whole
image with Claude Code, FrIDE and tools under 1.5 GB (today's core image is
3.5 GB); from loader to running fridolin under 5 seconds.

## How we test

- Everything is developed in virtual machines (QEMU) on the Mac: x86-64 in
  emulation, which is slow but behaves like a PC, and ARM at nearly full speed.
- GitHub's Linux machines may run x86-64 virtual machines fast. Whether they
  allow it for a private repository is checked first thing in M0.
- QEMU also emulates AMD's virtualization with its nested page tables. So
  buckets for the PC can be developed on a Mac, without the PC. To be
  confirmed with a small test before M3. The final check is on the PC.
- QEMU emulates NVMe and USB, but not the PC's network chip (I226-V), only an
  older relative (`igb`). That one driver needs the PC to be tested.
- On every change: start in a virtual machine and run the checks of the
  milestones passed so far.
- Every new Claude Code version runs the M0 test on our system before it is
  installed there.
- Random, malformed input against every kernel call, the file system and the
  network code.

## The PC: GMKtec EVO-X1 Pro

The model this is built for, with AMD Ryzen AI 9 HX 470, 64 GB and 1 TB. From
spec lists, not yet from such a machine:

| Part | What it is | What it means for us |
| --- | --- | --- |
| Processor | 12 cores, 24 threads, two kinds of core (Zen 5 and Zen 5c) | AMD-V for buckets, not Intel's VT-x. The kernel must save the large AVX-512 registers for each thread |
| Memory | 64 GB, soldered | Plenty for several buckets awake at once |
| Disk | 1 TB NVMe, second slot free | One NVMe driver |
| Wired network | 2 ports, 2.5 Gbit/s. Spec lists say Intel I226-V | One driver of our own. **To check on a real one:** a page of the maker names a Realtek 8125BG chip, which would need another driver |
| WiFi and Bluetooth | MediaTek MT7925, says one source | Not supported at first: the PC needs a network cable |
| Graphics, AI unit (NPU), OCuLink | | Not used. The screen shows text through what UEFI sets up |
| Security chip (TPM) | Not checked | Matters for the disk key, see "Not decided yet" |

A normal Linux stick started on it once (nothing installed) lists every
chip. That list decides the drivers for M4. From then on, each new version
is also started once on the PC, from a stick, without installing anything.

**In a virtual machine** the system uses the usual virtual devices (virtio) for
disk, network and screen. Those drivers come first, in M0 and M1.

## Risks

| Risk | What we do |
| --- | --- |
| A new Claude Code version needs something our kernel lacks | Pinned version; test before update; the old one stays installed |
| Our kernel has security holes. Nobody but us checks it | Buckets as virtual machines, no open ports outside the tailnet, no secrets that matter on it before M3 passed |
| Data loss from a young file system | Backups off the machine from the first day; the core moves last |
| It never ends: drivers, new hardware, upkeep | One supported PC model and virtual machines, nothing else |
| Anthropic lists Linux, macOS and Windows as supported, not our system | We run their program unchanged, with the user's own login. Problems are ours to solve |
| FrIDE stacks that need Docker do not run | Service images later; until then such tasks run on another node |

**Nobody has to wait for this.** The Linux-based FridolinOS stick is finished
and stays the way to use such a PC until M5.

## Not decided yet

- Restart without a person: either the disk key sits in the PC's security
  chip (TPM), or somebody types a password after each start. Decision in M4.
- Buckets when the system itself runs in a virtual machine: they need a virtual
  machine inside a virtual machine, which not every host allows. Where it does
  not, either there are no buckets, or they run as cells, a weaker wall that
  FrIDE must then show as such. Decision in M3.
- Whether the repository becomes public. It starts private.
