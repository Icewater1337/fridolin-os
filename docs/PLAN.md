# Plan: a native OS for fridolin

2 January 2027. Status: **milestones 0 and 3 passed**. M1, M2, M4, M4b (Windows) and M4c
(containers) are built and tested in virtual machines; in each, something is still open that only a person can do (a
login with a real account, a week as a node, the real PC; see their results). Started on 28 December 2026, for one PC model (GMKtec
EVO-X1 Pro) and for virtual machines. The FrIDE side is a plan of its own
(FRIDE-BUCKETS.md). Since 2 January 2027 five more steps stand between the containers and the
PC, M4d to M4h: what fridolin's core idea needs here and the first plan had left out.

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
- The first milestone answered the one question that could have killed the
  project: does the unmodified Claude Code run on our kernel? **It does.** See
  "Milestone 0: the result".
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
site were not traced. Milestone 0 repeated it on x86-64 with a terminal and an
MCP server (`docs/measurements/`). Voice notes, backups and the site come with
fridolin itself, in M1.

## Milestone 0: the result

Claude Code 2.1.351, the unmodified Linux program, runs on our own kernel. The
kernel is about 15,000 lines of Rust without outside code. `make run` builds and
starts it, `make check` runs the checks ([README](../README.md)).

| Check | x86-64, real virtualization (GitHub, AMD EPYC) | x86-64, emulated on the Mac | ARM, on the Mac |
| --- | --- | --- | --- |
| Scripted Claude Code run, in a row | 100 of 100, 23 s | 100 of 100, 226 s | 100 of 100, 19 s |
| Interactive session in a terminal | passes | passes | passes |
| Same, typed at the machine's own console | passes | passes | passes |
| With an MCP server; three sessions at once | passes | passes | passes |
| Python's own tests: processes, signals, threads, files, sockets, terminals (about 4,800, of which some 540 skip themselves) | pass | pass | pass |
| Random input against every call, 45 s | passes | passes | passes |
| The same for 5 minutes, several at once: 300 million calls in all | not run | passes | passes |
| All checks together | 23 of 23 in 214 s | 23 of 23 in 243 s | 23 of 23 in 104 s |

From starting the virtual machine to a finished first command: about 0.3 to 0.5 s,
and 0.7 s for `claude --version` in emulation. The
kernel file for ARM has 0.75 MB. After 100 runs of Claude Code 33 MB
more memory are in use than before, 27 MB of them files the runs left behind.

**What turned out different**

- **More calls than expected.** The plan said about 180. The kernel now answers
  about 250, because Python's tests use far more than Claude Code does. Claude
  Code and its tools alone, with a terminal and an MCP server, use 113.
- **ARM was cheap.** The part that depends on the processor is about 1,400 lines.
  All checks passed on ARM on the first day.
- **GitHub's machines have real virtualization**, so x86-64 is not only tested in
  slow emulation. That mattered: one fault showed up only there. A thread that
  asked to sleep for a microsecond again and again kept the processor from the
  thread it waited for. Sleeps now last up to 50 microseconds longer, as on Linux.
- **The worst fault was in our scheduler**: when one clock interrupt woke two
  threads, one of them was forgotten and the program hung. 100 scripted runs in a
  row had passed with that fault; the interactive session found it. So both kinds
  of check stay.
- **Random input found about ten ways** for any program to stop the whole system
  with one odd number, or to end the first process. A read through the code for
  the same mistake found as many again. All are fixed, and the check stays. It
  should run for hours before the system is trusted with real work.

**Known gaps**

| Gap | Matters when |
| --- | --- |
| No debugger interface (`strace`, `gdb`), no extra file attributes, no `io_uring`, no system call filters (`seccomp`) | Refused cleanly. fridolin's sandbox uses `seccomp` on Linux; here cells do that work |
| Two rare network features: UDP-Lite, extra data on IPv6 packets | Probably never |
| Processor time is not split into program and kernel time | Cosmetic |

One processor only, files in memory only, no network, weak random numbers: these
gaps of M0 were closed in M1.

## Milestone 1: the result

The system now has a disk, a network, several processors and a first program that
runs services. The real fridolin, built from its normal source without any
change, runs on it as a core: always unpaired, with an empty data folder of its
own.

| Condition | Result |
| --- | --- |
| fridolin's dashboard opens from the Mac | **Yes**, on both processor types: all 19 pages, a changed setting survives a pulled plug and a restart (`make fridolin-check`) |
| Claude Code answers over the real internet | **Still open: it needs a login with a real account.** Up to there it works: the login page appears, and with a made-up key the real server answers that it is wrong |
| SQLite survives 10,000 power cuts without a lost confirmed write | **Yes**: 10,000 of 10,000 on ARM, 1,000 more on x86-64 |

| Size and speed | Target | Now |
| --- | --- | --- |
| Kernel and our services | under 20 MB | 4 MB. With buckets (M3): 9 MB ARM, 10 MB x86-64 |
| Whole image with Claude Code and tools | under 1.5 GB | 1.34 GB ARM, 1.37 GB x86-64. With FrIDE (M3): 1.41 and 1.45 GB, so little is left |
| From starting the virtual machine to the open dashboard | under 5 s | 0.5 to 1.4 s on ARM; 1.0 to 3.1 s for x86-64, emulated |
| Memory in use with fridolin running, beside the image | | about 25 MB |

In these checks the program image lies in memory as a whole. Since M4 an installed system
reads it from its disk instead.

| Check | Result |
| --- | --- |
| All 47 checks, 100 runs of Claude Code in a row, x86-64 on GitHub's real AMD processor | 47 of 47 in 538 s, Claude Code 100 of 100 |
| All 47 checks, x86-64 emulated on the Mac | 47 of 47 in 444 s |
| All 47 checks, ARM on the Mac | 47 of 47 in 362 s |
| Our TCP with a real Linux at the other end, over a cable that loses, repeats, delays, damages and makes up packets, both directions | passes |
| Voice conversion, encrypted backup and restore, live copy of a database, keys: the tools fridolin calls | pass |
| The checks that had failed by chance, 60 times each in five pairings, on four different real processors (AMD and Intel) | 300 of 300 |
| About 50,000 connections and datagrams one after the other | no memory lost |
| Two attacks by random input, longer than usual | pass: 372,324 programs with 400 random calls each in 10 minutes on 4 processors; 5 minutes of random packets |

**How it is built, in short**

- **Processors.** One lock around the kernel. Programs run on all processors at
  the same time, the kernel itself on one at a time. That is simple and safe; it
  will cost speed when many programs do nothing but kernel calls at once. Finer
  locks come when a measurement says so.
- **Random numbers.** ChaCha20 with a key that is replaced after each use, fed
  from the processor's source and the virtual one. No number can be worked out
  from later ones.
- **File system:** [DISK.md](DISK.md). **Network:** [NETWORK.md](NETWORK.md).
- **The first program** (`init/`) gets addresses by DHCP, sets the clock by the
  middle one of three servers' answers, opens the data disk (formats it only if
  it is empty), starts the services in `/etc/system/services` and
  `/data/system/services`, starts them again when they end, and keeps what they
  say. One that is needed only now and then waits asleep until somebody opens its
  socket (`call` in its file) or a file appears (`when`). `sys` shows and changes all that; `sys off` switches off in order.

**What turned out different**

- **A test partner that is not ours is worth more than any number of our own
  tests.** Two of our machines talked perfectly to each other with three mistakes
  in both. QEMU's old TCP and a real Linux showed them ([NETWORK.md](NETWORK.md)).
- **The first power cut test was too kind.** Its disk answered at once and in
  order. With random times and any order, one in several hundred cuts lost a
  confirmed write. The fault is fixed, and the 10,000 cuts are with that disk.
- **"Is this root?" was the only question the kernel asked.** A program that gave
  up its rights still had them all, and any user could read the environment of
  every program, where tokens may be. Now each check asks for the one right it
  needs. M2 builds on that.
- **Random input found another way to stop the kernel**, on GitHub's real AMD
  processor: an impossible address for a new thread's memory. All places that take
  such an address now have a check of their own (`tests/odd.py`).
- **That check then found a hole only real processors have.** A program can ask to
  go on at an address that cannot exist. A real processor refuses that while still
  in the kernel, but with the program's own settings already in place, so the
  kernel used an address the program had chosen as its own data. That is a way to
  take over a machine, not only to stop it. QEMU's emulated processors do not
  behave so; GitHub's real ones showed it in one of four runs. In others the
  machine switched itself off without a word, and our check took that for success.
  Both are fixed: **a check now has to say that it passed.**
- **Memory full of holes stopped the kernel with 519 MB free.** After long use
  the free memory is many single pages, and the kernel needed some things in one
  piece. It now puts such a piece together from single pages (`holes`).
- **On ARM two programs could mix up their memory**, after some 65,000 programs
  since the start. ARM marks what it remembers of a program's memory with a
  number, and there are only that many. When they were given out anew, a sleeping
  program could share its number with a new one. Found by leaving only 66 numbers;
  that is a check now (`many-numbers`). x86-64 does not use such numbers.
- **An overloaded computer finds what a quiet one hides.** On GitHub two test
  machines with four processors each shared two real ones. One run in thirty then
  failed: a stop was reported while a thread still ran. The sharper check for that
  found more: a thread born while its process ended lived on, and whoever waited
  for the process hung for ever. All of it is fixed and checked (`many`, `calls`).
- **One of the hangs was Python's, not ours.** One of its own tests hung about once
  in 50 runs on GitHub. The same steps on a real, busy Linux hang as well, up to
  once in 100 times. That one test (`test_terminate`) is left out; about 4,800
  others stay.

**Known gaps**, besides those in [DISK.md](DISK.md) and [NETWORK.md](NETWORK.md)

| Gap | Matters when |
| --- | --- |
| One lock around the kernel | When a measurement says so |

## Milestone 2: the result so far

Brains run on the system now, each in a cell: walls the kernel enforces, with limits
for memory, processor, processes and disk ([CELLS.md](CELLS.md)). And the system can
be a node of a fridolin that runs elsewhere ([NODE.md](NODE.md)).

| Condition | Result |
| --- | --- |
| fridolin's sandbox tests pass with cells | **Yes.** Not only those: nearly all of fridolin's own tests, about 2,660, pass inside our system, unchanged |
| Hostile programs cannot read, signal, reach or exhaust anything outside their cell | **Yes**, for everything we and a second pair of eyes thought of, and for 11.6 million random programs in three cells, two hours long |
| A week as a node of a fridolin in use | **Still open**: four steps in [NODE.md](NODE.md). With a test core it works, also for an hour with pulled plugs and a sleeping computer |

| Check | Result |
| --- | --- |
| All checks, x86-64 on a real AMD processor | 60 of 60 in 670 s, Claude Code 100 of 100 in a row. Five earlier versions passed all as well. Two failed one each: once a cell's memory came back late (fixed), once the new check asked for more memory than there is |
| All checks, ARM | 60 of 60 in 470 s |
| fridolin's own tests inside our system, ARM | 2,659 passed. Left out: one that reads only source code, one that needs Go in the machine, and one that takes a slow disk for granted and fails on a fast Linux too |
| The same on x86-64, emulated | 2,659 passed; one of them only on its second try, alone: it allows 0.3 s for what takes 6 there |
| A core with two brains, one hostile: ends everything it can, takes all memory, makes endless processes, writes 20 GB | The core answered within 3 ms (on the emulated x86-64, once 0.75 s), the other brain worked on, nothing was left |
| Five cells want two and a half times the memory there is | A program outside waits 25 ms or less in 98 of 100 cases, once 0.27 s |
| 18,000 cells one after the other; as many at once as possible | 0.5 ms each, no memory lost; 1,023, then a clear refusal |
| Two machines, core and node, over a Tailscale network of our own (`make fridolin-node`) | Everything a node offers works: commands, files, backup with check and restore, a shell and Claude Code started by the core's brain. After a pulled plug the node is back 6 to 8 s after switching on, after a sleep in 3 s |
| The same for an hour, ARM: 303 rounds of a command, files and Claude Code, a backup every 20; six times a plug pulled or a machine standing still | Everything came back by itself. No memory lost: what is free, files and programs add up to the same at the end. fridolin's agent takes 100 to 180 MB, worth a look in the week |

**What turned out different**

- **fridolin needed no change.** The plan had a cell backend as a pull request there.
  Instead our system brings a `bwrap` of its own, which reads the same options and makes
  a cell. fridolin's sandbox code and its tests run as on Linux.
- **The machine joins like fridolin's "node in a box".** That kind of node has Tailscale
  inside and needs none on the machine. So that needed no change either.
- **fridolin's tests found four mistakes of ours** that Python's 4,800 had not: who may
  delete in a shared folder, who may move a folder, the largest size of a file, and the
  name a script runs under.
- **A terminal went through the wall.** If the program that leads a terminal's session
  goes into a cell while others of the session stay outside, Ctrl-C and a new window size
  reached those too. fridolin never does that. Found by an independent reading of the
  whole wall, which found nothing else.
- **A node's home must not be in its own folder.** fridolin hides that folder, with the
  node's key, from the sessions it runs, and the login of Claude Code with it.
- **Memory seemed to leak on the node**, 40 MB an hour. It was no leak: names of files and
  blocks of the file system's trees stayed in memory, up to a limit, but did not go when
  others needed it. Now they do, and a new check adds up all the memory after each of
  eight activities: 0 KB missing.
- **The clock stands still while the Mac sleeps**, and was up to 20 minutes wrong
  afterwards. Now the machine notices within 5 seconds.

- **Switching off started a new shell** at the console, and the disk could not be closed.
  Nothing was lost, but only trying it by hand showed it. The check for the console looks
  for it now.

**Known gaps**, besides those in [CELLS.md](CELLS.md)

| Gap | Matters when |
| --- | --- |
| Voice notes and the site: fridolin's tests for them pass here, but nobody has used them with a real account | While it runs as a node, or as a core in M5 |
| No update from the core: "Update" on the page Nodes does nothing on this system | See "What changes in fridolin": it needs a change there |
| Limits a program sets for itself: only open files, stack and size of a file count. Processor time and address space do not | Cells have limits of their own |

## Milestone 3: the result

FrIDE is in the system and has buckets: virtual machines of our own that run our own
kernel once more. What they promise and how they are built: [BUCKETS.md](BUCKETS.md).

| Condition | Result |
| --- | --- |
| FrIDE runs a real task in two buckets at once | **Yes.** Claude Code, in a tab of FrIDE, uses git, Python and Node in both at the same time |
| Neither can see the other's files, secrets or network | **Yes.** Our own test looks from inside as root. FrIDE's three tests with real sandboxes, written for Docker's, pass unchanged |
| A deliberately crashed bucket leaves fridolin untouched | **Yes**, in three ways: its kernel stops, its plug is pulled, it wants more memory than there is. fridolin stays the same process and answers, the other bucket goes on, and the crashed one works again 2 to 4 s later |

| Check | Result |
| --- | --- |
| The three conditions together (`make fride-check`, x86-64, emulated) | Six times in a row: both tasks done, 7 to 10 s of them at the same time; a crashed bucket at work again after 2.2 to 2.8 s; the other one never stood still for more than 0.3 s; fridolin answered about 1,000 times a run, at worst in 0.3 s |
| All checks, x86-64 on real AMD processors | 71 of 71 in 955 s (EPYC 7763) and in 900 s (9V74), each with Claude Code 100 of 100 in a row |
| All checks, ARM | 61 of 61 in 442 s, without buckets |
| The checks for machines alone, on real AMD processors of three kinds | `in-calls` and `in-many` 8 of 8, `bucket` 4 of 4, `buckets` and `hostile` 8 of 8. Before that `buckets` failed 3 of 8 times, for a mistake in the check itself |
| Hostile kernels | Between 100 and 300 machines a minute with 4,000 to 15,000 attacks; none came out or stopped ours |
| fridolin's own tests inside our system | 2,663 on x86-64. On ARM the same number, one of them only at the second try: it waits 10 s for a message |
| Size | 4,500 lines: 1,100 in the kernel, 3,400 in the programs around it |

**What turned out different**

- **FrIDE needed no change**, as fridolin did not in M2. It drives its buckets through the
  command of Docker's sandboxes, `sbx`. Our system brings an `sbx` of its own.
- **A bucket has no network card.** The plan had one behind an allowlist. Now there is one
  line to a service outside, and a program inside asks for a name and a port. So no packet
  of a bucket ever reaches our network code, and what is not asked for by name cannot be
  reached.
- **The machine has page tables of its own.** At first it used those of the program that
  keeps it, which is less code. On real AMD processors that went wrong at random; the
  emulator had shown nothing.
- **Another machine's fault.** On GitHub's older AMD computers (EPYC 7763 and 9V74) a
  machine next to hostile ones gets a fault that nobody made. We recorded it: the one
  before it on that processor ended with that fault, we gave nothing in, and the fault came
  with the first instruction. So it is the layers below ours there. On the newer 9V45, of the
  PC's generation (Zen 5), it never happened. The check is strict everywhere else.
- **A mistake as old as the x86-64 kernel** came to light: one call for locks between
  programs wrote old values to a random place in the kernel's memory. Another one lost
  bytes between a pipe and a file when the other end was slow. Both are corrected.
- **Somebody else read the wall**, like an attacker, before it was finished, and found ten
  things that our checks had not. Two were bad: with one instruction at the very last
  address a machine stopped the whole computer, and a host that quotes a request in its
  answer gave a real login to the bucket. Nine are corrected and have checks; the tenth
  is how FrIDE wants it. So M4 gets such a reading as well.
- **"It stands still" came a moment too early.** The parent of a stopped program heard of
  it while the last thread still had its processor, and the time that thread used went on
  and then back. A check saw it a single time, in a full run on GitHub. A stop is
  reported now when nothing runs any more, and two checks look at the time to the
  nanosecond: the kernel before failed one of them in 7 of 12 runs, this one in none.
- **Machines in machines in machines are slow.** On GitHub ours are the fourth layer.
  Leaving one costs 200 microseconds there instead of 1 or 2. Who waited for the kernel's
  lock left so often that it never got it; a test of 4 s took more than 300. Now a
  processor learns what leaving costs. How fast buckets are on the PC only the PC can say.
- **QEMU's emulation is good enough to develop on**, but only with one thread for all
  processors, and only from version 9.2 on: before, a machine that has just started sees the
  memory of ours. GitHub's Linux has 8.2, and about half of its computers have Intel
  processors. There the checks that need machines say "not possible here"; on the others
  they run on real AMD-V.

## Milestone 4: the result so far

Everything that can be built and tested without the PC is there. The system starts through
UEFI with a loader of our own, installs itself from a stick, runs from its disk, encrypts
the data if wanted, and updates itself with a way back. How to use it:
[INSTALL.md](INSTALL.md).

| Condition | Result |
| --- | --- |
| The PC installs from the stick | **Still open: it needs the PC.** The stick, the installer and the drivers work with what QEMU has in the place of its parts |
| Survives pulling the plug during an update | **Yes, in a virtual machine**, at every single write of an update by calculation, and by pulling it for real while it loads, writes, and starts the new version |
| Two weeks as a node | **Still open**, after that |
| The same version installs and updates in a virtual machine | **Yes**, on both processor types, with fridolin and FrIDE, encrypted: from the stick to a running fridolin, and through an update |

| Check | Result |
| --- | --- |
| All checks, ARM | 66 of 66 in 548 s |
| All checks, x86-64 on GitHub, Intel processor | 70 of 70 in 872 s, Claude Code 100 of 100 in a row. Ten more need AMD-V |
| Those ten, and the walls between cells, on real AMD processors | 10 of 10 on an EPYC 9V74 and on an EPYC 7763 |
| Installing, checks `install`, `update-bad`, `update-cuts` | From the stick with typing errors, a wrong password, a damaged, an unsigned and an old update; a version whose kernel breaks and one whose service does not run; five pulled plugs in each run |
| The whole system with fridolin and FrIDE, encrypted, from the stick, started, updated (`tests/install.py ARCH whole`) | ARM 63 s; x86-64, emulated, 176 s |
| Network driver, against the older relative of the PC's chip | 630 and 940 Mbit/s, about twice what the virtual card gives there |

| Size and speed | |
| --- | --- |
| Loader | 800 lines, 21 KB (x86-64) and 29 KB (ARM) |
| Memory for the system itself, started from its disk | about 10 MB. With 512 MB in all, Claude Code runs and 300 MB stay free |
| From the loader to a shell | 0.05 s on ARM. The firmware before that takes 5 s, and fridolin's dashboard opens about 2 s after it |
| Encrypted disk, on ARM | writes about 1,300 MB/s, reads 3,000 to 3,400; without encryption reads 3,700 to 4,200 |
| Opening a disk with 200,000 files and 6 GB | 0.1 s |

**How it is built, in short**

- **The loader does as little as it can**, because an update never touches it. It reads which
  version counts, counts a trial before it starts it, and hands over.
- **Two slots.** An update goes into the one that is not in use, signed with a key of
  whoever builds it. It counts once all services have run for half a minute. If it does not
  get there twice, or its kernel breaks, the version before starts by itself.
- **A page of the system is read when it is needed**, and compared with its checksum each
  time. If it is wrong on the disk, it is an error, never a wrong program.
- **The drivers**: NVMe, USB (controller, hubs, keyboards), Intel's network chips from the
  igb family to the I226, and text on the screen that UEFI has set up.
- **The trees of the file system are there twice.** With one of each two blocks damaged, no
  file was lost.

**What turned out different**

- **The list of free blocks is not stored.** The plan wanted it for large disks. Opening one
  by going through its trees takes a tenth of a second with 200,000 files, and checks them
  all on the way. So there is nothing that could contradict them.
- **ARM starts through firmware as well.** That was not planned. It makes the installer and
  the updates testable at full speed on a Mac, and a virtual machine there is installed like
  the PC.
- **Somebody else read it like an attacker again**, and found sixteen things. Nobody could
  get an update in without the signature. But a service with a hole could have typed into
  root's shell at the console, "erase everything" left options and the old version behind, an
  old signed version could have been served as new, and Ctrl-D led past the password. All of
  that is corrected, and what can be checked has a check.
- **After a kernel that broke, the next one stood still** about 4 times in 10 on ARM: the interrupt
  controller still remembered a request that nobody finished. Only the check that breaks
  kernels on purpose found it.
- **GitHub's older QEMU was the better PC.** Our NVMe driver switched interrupts on a little
  too late. The QEMU here forgives that; the one there never sent any. A real controller
  may do either.
- **A program whose threads all end at the same moment never ended**, in a single run of all.
  A check now forces that; before the correction it happened every time.
- **The processor forgets its guesses** when a program of another cell follows, not only
  between buckets ([CELLS.md](CELLS.md)).

**What only the PC can show**

1. A normal Linux stick started once, to list every chip ([how](INSTALL.md)). Above all: is
   the network chip Intel's I226-V? Realtek's would need another driver.
2. The stick: screen, keyboard, disk, network. Then the plug, pulled during an update.
3. The checks `bucket`, `buckets`, `hostile`, `in-calls` and `in-many`: it is the first
   computer where no other hypervisor is below ours. And the switch against SRSO
   ([BUCKETS.md](BUCKETS.md)).
4. Whether it switches off, restarts and keeps its clock; how warm and how loud it is when
   it does nothing. We save power only by letting idle processors sleep.
5. What a Windows at rest costs, see milestone 4b. `top` shows its keeper, `pc-machine`.

**Known gaps**, besides those in [DISK.md](DISK.md), [CELLS.md](CELLS.md) and [BUCKETS.md](BUCKETS.md)

| Gap | Matters when |
| --- | --- |
| Secure Boot has to be off. Who has the PC in their hands can put another system on it, also one that notes the password | Somebody unknown has access to the PC |
| No watchdog in hardware: a kernel that stands still without noticing it stays that way | The PC runs where nobody is |
| On x86-64 a shared interrupt line, as very old chips use, is not supported | Not on the PC |

## Milestone 4b: Windows, the result so far

A PC made of nothing: `pc new`, `pc start`, and its screen is in the browser. Windows 11
installs itself in it from Microsoft's unchanged file, with the drivers it brings. How to
use it, what it can do and what not: [WINDOWS.md](WINDOWS.md).

Tested with Microsoft's two trials, Windows 11 LTSC and the usual 26H2, on GitHub's computers
with processors of AMD. Our system is a virtual machine there itself, in QEMU, and that in
one of GitHub's.

| Condition | Result |
| --- | --- |
| 1. Installs from Microsoft's unchanged file and comes back after a restart | **Yes**: LTSC in 98 of 98 attempts, after 32 to 88 minutes, half of them within 46. The usual 26H2, which loads its updates before it lets anybody in, in 41 of 57 attempts since the last mistake of ours was corrected, after 74 to 182 minutes, half of them within 123. Of the other 16, three were too slow for the test's time, one got no licence and switched itself off, and twelve were spoiled by the test itself: it pressed the power button or "Esc" too early, did not expect that Windows breaks its shutdown off, or lost its helper in there. None stood still; one did before (see below). A file with answers took the place of a person there. By hand, in the browser, the installer was done on the Mac, emulated, up to the questions of the first start; those **still need a person** once |
| 2. Screen, keyboard, mouse, network, clock, switching off | **Yes.** Windows has a driver for every device; the clock is right to 1.7 s. The power button takes 13 to 88 s with LTSC, 55 to 214 s with 26H2, and 324 s once with updates at its end. A **locked** Windows does not listen to it; a battery that runs out helps there (see below) |
| 3. At rest less than a twentieth of a processor | **Not there: 9.2 %** with LTSC, 7.9 to 12 % with 26H2, without updates and search. With them 26H2 is not at rest on its first day at all: it updates itself, with up to two processors. LTSC leaves its machine 234 times a second then. Each time costs 55 microseconds there, and about one on a real computer. **Only the PC can show** what is left |
| 4. Reaches the internet, but not this computer or its neighbours | **Yes**, tried from Windows and from Linux: addresses of this computer, of the network around it and of a cloud's own services. The keeper sits in an empty cell |
| 5. Pulled plugs leave a Windows that starts | **Yes**: 59 of 59 pulled in the middle of writing, and 7 of 7 times it was there again by itself after the whole computer had restarted. In an earlier round one 26H2 went through its own "Automatic Repair" after that; we do not know why. LTSC started 945 of 945 times in a row, in five machines, each time with its network |
| 6. Less than 10 MB, no memory while none runs | **Yes**, see below |

| Check | Result |
| --- | --- |
| All checks, ARM | 69 of 69 in 605 s |
| All checks, x86-64 on GitHub's AMD EPYC 7763 | 88 of 88 in 1,275 s, Claude Code 100 of 100 in a row. Before the last check was added, 87 of 87 on a 9V45 and a 9V74 as well, in 1,120 and 1,181 s |
| An ordinary Linux in such a PC, `make guest-check`, there | 22 s; 30 MB/s each way |
| Windows' disk, there | writes and reads back 512 MB with 130 to 260 MB/s |
| Windows' network, there | 2 to 12 MB/s, while it is busy with its updates |

| Size and speed | |
| --- | --- |
| On the disk | 5.6 MB: 1.4 MB of our program, 4.2 MB of firmware |
| In memory while no PC runs | nothing: the service sleeps until somebody calls it. While a browser is let in it stays, with about 10 MB |
| Our code | 10,300 lines: the kernel's part 1,000, the devices 6,400, the keeper, the service and the page 2,900 |
| The screen in the browser | only what has changed, compressed |

**What turned out different**

- **An interrupt that came twice was lost, and that hurt buckets too.** When a machine had
  taken an interrupt, and the same one came again before the kernel looked, the second was
  forgotten. Windows' processors then waited for each other for ever. Our own system in the
  bucket never noticed, because it looks around by itself now and then.
- **After a restart Windows gave up, every second or third time.** It names a page where we leave
  word when a clock rings, and expects it to be empty. In ours was still the last message of the
  Windows before, which nobody had read, so no other came. The check `ticks` does this with a
  system of a hundred bytes.
- **Windows looks at its processor in ways nobody else does.** It goes step by step through a
  few odd instructions and expects an exact answer each time. We gave the right exception at
  the wrong place, and it came back two million times. The check `single` does the same now.
- **Going out of a machine is what costs**, above all where we are in a virtual machine
  ourselves: there a trip took 200 microseconds, a hundred times as much as on a real
  computer. Now it is 40, because the way back in does not repeat what the last way out has
  done. Memory comes in pieces of 2 MB with one entry. Together that was the difference between a
  black screen and an installation. On a real computer it saves a few percent.
- **A clock may not ring as often as it likes.** It rests for a hundred trips at least. And
  Windows asks for 575 beats a second and leaves it at that while it has nothing to do. A
  processor that sleeps, and that nothing but its beat wakes, gets 64 now, as in any PC. The
  newer Windows (26H2) asks for each beat by itself, 500 times a second; for a sleeping
  processor that comes to the same 64. The check `ticks` counts both.
- **One installation of 26H2 stood still for good**, near its end: Windows' driver for the USB
  controller waited, in the interrupt, for work on a device that never came to its end. Looking
  for the reason we found two things that no real controller does. Each key and each move of the
  pointer started its device's end again by itself, also one that the driver had just stopped;
  and Windows does stop the pointer for a while in each start. And a transfer was done and
  interrupted before the processor that had asked for it could go on. Both are corrected and have
  a test (`go test ./pc`). **That they were the reason is likely, not proven**: we could not bring
  it about again on purpose, not with 1,000 devices taken away and given back while somebody
  types. The keeper's report tells now how the controller stands, should it ever come back.
- **A keyboard that sleeps has to say when somebody types.** Windows can let the keyboard and the
  pointer sleep while nobody uses them. Ours claimed that they wake it, but never did; it only
  worked because of the mistake above, that their ends went on by themselves. With that corrected,
  a sleeping keyboard was deaf. Now they do as the standard says. LTSC let its pointer and its keyboard
  sleep and wake about 200 times in each of five rounds, and heard the keys after that 50 of 50 times.
- **26H2 does not always switch itself off at one press.** Our pictures show why: one of its own
  background tasks, which registers the computer with Microsoft, does not end in time. Windows then
  asks "Closing 1 app and shutting down": "Shut down anyway" or "Cancel". When nobody clicks for a
  minute it breaks off and shows its lock screen. That is Windows, on any slow PC. We had blamed our
  many presses, wrongly.
- **A locked Windows does not listen to the power button at all**, and one that broke its shutdown
  off is locked. 85 of 85 tries failed: one press or two, with a key before it, with Ctrl+Alt+Del
  before it, with Windows' own setting for it. But it believes a battery. So there is a socket in
  the PC that stays empty until it is needed. When this whole computer goes off and a PC shows the
  same screen a minute after the button, a battery is plugged in there that runs out: 50, 20, 3
  percent. Windows switched itself off in order then in 17 of 17 tries: LTSC after 51 to 83 s, 26H2
  after 75 to 94 s, and once after some 500. With everything together, the whole computer going off
  while LTSC is locked: 9 of 9, after 113 to 123 s, also when it had been locked for half an hour, and
  each was there again by itself. 26H2 went off 6 of 6 times within 72 to 475 s, also where it had
  broken its shutdown off before. Empty from the start did nothing, Windows wants to see it go down. And
  where it cannot hibernate, as here, it would do nothing either; the answers that our keeper gives
  its installer change that one value. There is a setting too with which the button alone would do.
  But then it would throw away what is not saved without a question, also when somebody sits there.
- **We pulled the plug in the middle of an update.** When this whole computer goes off, a PC had
  five minutes. A slow one was still at "Updates are underway" then. Windows survived it, but
  nobody should count on that: it has 15 minutes now. `pc stop` pulls no plug by itself; it says
  after five minutes that the PC is still on.
- **Nobody had ever tried it: the whole computer goes off while a PC runs.** When the test with Windows
  did, each Windows lost its power at once. It was the test, which kept the service by itself, so
  that nobody waited for it. As the system has it, it waits. But on the way we found that the data
  disk was not closed in order: the first program kept the door by which it wakes the service, and
  that is a file on this disk. Nothing was lost by it, the next start looks such a disk through. The
  check `pc-off` does all this with our own system in the PC.
- **A disk that is honest costs little.** Windows asks thousands of times that everything be safe
  on the disk. We tried a disk that only says so: that saves one to six percent of an installation.
  It stays honest. The check `killed` shows that nothing is lost of what a killed program had
  written.
- **Some of our bad news was the test's own.** One of our tests of the devices stood still once in some
  hundred runs: it took two locks in the wrong order, which only the test did. "Why did my PC restart?" does not listen to the
  keyboard, only to the mouse. And 26H2 is so busy with its updates that our helper in it got its
  turn after half an hour: that looked like a Windows that had not started. The test also pressed
  "Esc" just when the PC started, which opens the firmware's setup, as on any PC.
- **The network card kept silent where a real one speaks.** One start of 26H2 out of many was
  without an address. Reading Intel's data sheet once more, line by line, we found: whoever looks
  at our card without an interrupt lost what had happened, and could mask the card for good. And it
  did not say when it had no room for frames any more. Both are corrected and have a test. Whether
  that was the reason, we do not know. Since then LTSC was in its network in 945 of 945 starts.
- **A program could stand still in a bucket because of its own clock.** It asked for one that is
  always due, and we let it ring every 50 microseconds at most. On GitHub a bucket is a machine in
  a machine in a machine: only setting the clock takes longer there. So it had rung again before
  the program got to its next instruction. Now it rings no sooner than after four times what
  setting it has taken lately. On a real computer that is less than a microsecond. The check
  `calls-slowly` has such a clock.
- **Windows had no driver for the graphics card** until ours called itself an ordinary VGA
  card. The picture was there before, but Windows listed a device that it did not know.
- **The clock with the battery forgot what it was set to** when the PC was switched off. Windows
  keeps its local time there, so outside London's time it would have been wrong after each start.
  The test never saw it, because its Windows lives in that time zone.
- **A trial that cannot reach Microsoft says that its licence is expired**, and switches
  itself off after an hour. We looked for the mistake in our clock first. There was none.
- **Somebody else read it like an attacker**, and found fifteen things. Nobody could get at
  foreign memory. But two clocks could be set so that the kernel's arithmetic overflowed,
  which stops the whole computer; the key of the page went to every port of this computer,
  also to one that leads into the PC; and a keeper that does not answer could hold up
  switching off. All of that is corrected.
- **An ordinary Linux found in minutes what Windows would not say.** Its setup stopped at
  "Something went wrong". Linux' driver told why there was no network: our card said that the
  cable had changed each time somebody only looked. Since then such a Linux, Debian's as it
  is, is a check of its own: `make guest-check`.
- **The end of a transfer could get lost.** When both sides of a connection had said all, ours
  forgot it at once. A late, harmless word then got a harsh answer, and what somebody had not
  read yet was thrown away. A connection is known for three seconds more now.
- **Windows' disk found a mistake in our file system.** It is one file in 335,000 pieces. After
  much writing and freeing, a key in the file system's tree that nobody needs was too high; the next
  start took that for damage, and the disk could only be read. Nothing was lost, and disks
  that have it open again. No check had made a file like that; `pieces` does.
- **Two mistakes that the real PC would have met.** Our USB driver did not answer an interrupt
  for which there was nothing to fetch, and from then on never heard of a key again. And our
  clock was measured against an old timer chip even where there is none, and ran many times
  too fast. The check `pc` found both: our own system runs in such a PC there.

- **The network check failed now and then on GitHub, and it was not us.** QEMU 8.2 gives up when
  one of the made-up packets is SCTP's and ends too early. It does that before our system sees
  anything. The test's cable keeps such packets from it now; newer versions of QEMU do not mind.

## Milestone 4c: containers, the result

`containers run nginx`: images from Docker Hub run in cells of our own, with Docker's commands
and without Docker. How to use it, what it can do and what not: [CONTAINERS.md](CONTAINERS.md).

| Condition | Result |
| --- | --- |
| 1. Ready-made images | **Yes**: 35 images tried on ARM, 33 run as they are, and the seven of them that were tried on x86-64 too. Pi-hole needs one setting, which it names itself. Elasticsearch does not run: it insists on filters for calls, which our kernel does not have |
| 2. Docker's commands | **Yes**, the usual ones. No `build` and no `compose` yet |
| 3. Walls | **Yes**: a container reaches nothing of this computer, not even what Docker leaves open |
| 4. Restart, killed service | **Yes**, checked each time |
| 5. Light | **Yes**, see below |

| Check | Result |
| --- | --- |
| All checks, ARM | 78 of 78 in 575 s |
| All checks, x86-64 on GitHub's AMD EPYC 9V45 | 97 of 97 in 1,123 s, Claude Code 100 of 100 in a row. On an Intel Xeon 6975P-C 83 of 83; the other 14 need a processor of AMD |

| Size and speed, on ARM | |
| --- | --- |
| On the disk | 870 KB for command, service and keeper |
| In memory | nothing while no container runs, then 0.9 MB for the service and 1.0 MB for the keeper of each container. The smallest program in Go that waits like a keeper needs 3.3 MB |
| A container, from the command to its end | 2.1 ms, a hundred in a row |
| Thirty at once | 0.1 to 0.2 s to start, less than 0.1 s to remove |
| A real image from Docker Hub | 2 to 5 s the first time |
| Our code | 3,200 lines of Blood, 1,060 of Go for images, about 700 more in the kernel |

**What Blood was like**

- **It did the job.** No moment came at which we had to go back to Go. The trial (calls to the
  system, sockets, children, C's structures, both processors) passed on the first day of trying.
- **Good:** small programs without anything around them; it refuses what may go wrong, such as an
  error nobody looks at, and says exactly where and often how to put it right; it makes programs
  for both processors on either of them. Who touches files or calls the system has to say so in
  each function's head, which shows at once what a function can do.
- **Bad:** it is ten days old. Its own list of errors has about fifty that speak of wrong
  machine code. We met none, in 3,200 lines and all checks. Its encryption is not checked by anybody.
  Some ordinary things do not work yet, for example to keep a function that remembers something, or
  to hand on one that can fail. Nobody else knows the language, so there is nobody to ask.
- **Whether it was worth it:** yes, for one reason: there is a keeper for each container, and in Blood it
  needs less than a third of the memory. In Go it would have been written faster.

**What turned out different**

- **epoll lost what came after a connection was made.** nginx watches a socket first and connects
  it then. We noted where to listen when the watching began, and connecting changed that place. If
  the answer took a moment, nginx waited for ever. It had been so since milestone 1; most programs
  connect first, or the answer was there already. `calls` now tries it for each kind of socket,
  and on a real Linux.
- **Shared memory of the old kind** (System V) was missing. PostgreSQL wants a piece of it, to be
  sure that it runs only once.
- **Number 1.** We first thought it would do if number 1 *means* the first process. Programs that
  are a small system themselves (s6, in all images of linuxserver.io) ask for their own number and
  stop if it is another.
- **A cell that has only short addresses must say so.** PHP tried the long one (IPv6) first, which
  seemed to lead somewhere, and waited.
- **Most mistakes were ours, not the language's**: files that only their owner could read, because
  the service makes all files so; a keeper that listened a moment too late.

**Known gaps** are in [CONTAINERS.md](CONTAINERS.md#known-gaps). One is the kernel's alone: programs
that want to be told by a signal that data has come (`FIOASYNC`, `SIGIO`) may say so, but no signal
comes. None of those we tried relies on it.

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
| Everything above the kernel | **Go** | Same language as fridolin and FrIDE. One exception: the command and service for containers are in [Blood](https://blood-lang.org/), an experiment the owner asked for. They run without rights, so a young compiler can do no harm elsewhere |
| Program interface | Linux's calls, plus a few of our own for cells, buckets and updates | Claude Code runs unchanged |
| Processors | x86-64 first: it is the PC's, and a milestone passes only there. ARM second, from M0 on | A Mac with an M processor can only emulate x86-64, slowly. The ARM build runs there in a virtual machine at nearly full speed |
| Where it runs | The GMKtec EVO-X1 Pro and virtual machines, from one image per processor type | Nothing else is supported at first. Virtual machines are a product target, not only a test tool |
| Walls for brains | Cells: enforced by the kernel | Cheap, start in milliseconds, replace bubblewrap |
| Walls for FrIDE buckets | Virtual machines running our own kernel | Buckets build and run unknown code. A young kernel will have bugs, and a crash in a bucket must not take WhatsApp down |
| File system | Our own: never overwrites live data, checksums, snapshots, one volume per cell and bucket ([how it works](DISK.md)) | Snapshots make updates, bucket copies and backups cheap |
| Network | Our own TCP and IP, version 4 and 6 ([how it works](NETWORK.md)) | From the public standards. Tested against real Linux |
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
fridolin's bubblewrap rules (`internal/sandbox/bwrap.go`) work as they are.

**Bucket.** A virtual machine with one disk of its own and one line to a service
outside, which makes the connections that the bucket's allowlist has. It takes memory
as it needs it and gives it back. It sees nothing of the host and nothing of other
buckets ([how it works](BUCKETS.md)).

**Secrets.** One store on the host, encrypted. A cell or bucket receives only
its own, in memory, at start. For git and API tokens a second mode keeps the
real token outside and the host adds it to outgoing requests, as the Docker
Sandboxes do today.

**Updates.** The system and fridolin update separately. The system uses the
two slots. fridolin updates itself as it does on other machines. This
fixes the problem from the Linux-based FridolinOS, where a core move would
have been refused because of different versions.

## fridolin's core idea, and what it asks of this system

fridolin is an assistant with a computer of its own, the core. On the other computers it has
nodes, its hands there. And the core can move, with everything it knows, to one of these nodes
when its owner wants that. Much of what it does is writing programs. So here:

1. **Every computer with this system runs the node, always.** The core is a role that a node
   takes on and gives away again. The node starts it as its own child.
2. **Only what is fridolin's moves:** its data, its memory, its secrets. Buckets, containers and
   Windows machines stay on their computer, and the core reaches them through the node there.
3. **Other computers keep the system they have.** The core moves between them and this one in
   both directions.

## What changes in fridolin

Each is a normal pull request there, and nothing changes for a fridolin on another system:

1. Nothing for cells: our `bwrap` makes them (this was a pull request in the
   first plan).
2. Nothing for the host's secrets either: the node keeps them in sealed files of its own, as
   fridolin's nodes in containers do. (The first plan wanted a new store.)
3. Nothing large for a core without a container. The first plan was wrong there: a node in a
   container already runs the core as its child, without Docker. A node here is the same, with
   one difference that fridolin has to know: there is no container around it. Its ports are not
   published by anybody, and its addresses are the local network's, so the core must not open
   its page there (`box.system` in the node's settings).
4. "Update" on the page Nodes: a service of ours takes the request that the node writes down
   (M4e).
5. FrIDE's buckets as a place for fridolin's tasks (M4f).

Tailscale needs no driver: fridolin already carries its own copy inside
(`internal/tailnet`), as nodes in a box use it today.

## Milestones

Each ends with a check that either passes or does not.

**M0: Claude Code runs on our kernel (go or no-go). Passed on 28 December
2026.**
In virtual machines: x86-64 decides, ARM follows. Start-up, memory, processes,
threads, signals, pipes, local sockets, terminals, a file system in memory, the
parts of `/proc` that programs read.
*Done when* the unmodified Claude Code completes today's scripted run (shell,
git commit, Python, Node, fake AI server) 100 times in a row, and an
interactive session works in a terminal. *If it fails for a reason we cannot
fix, we stop and decide again.*

**M1: disk and network. Built on 29 December 2026, see the result above.** Our
file system and network stack, on the emulator's devices, several processors, a
random number generator fit for keys, a first program that starts services.
*Done when* fridolin's dashboard opens from the Mac, Claude Code answers over
the real internet (a person types the login), and SQLite survives 10,000 simulated
power cuts without a lost confirmed write.

**M2: cells, and fridolin as a node. Built on 29 December 2026, see the result
above; the week as a node is still to come.**
*Done when* fridolin's sandbox tests pass with cells, a set of hostile
programs cannot read, signal, reach or exhaust anything outside its cell, and
the machine has run as a node of a fridolin in use for a week in a virtual
machine.

**M3: buckets. Passed on 29 December 2026, see the result above.** The hypervisor
(AMD-V only) and the bucket service for FrIDE.
All workspaces of a bucket run in the same virtual machine; the bucket is the
wall, never the workspace.
*Done when* FrIDE runs a real task in two buckets at once, neither can see
the other's files, secrets or network, and a deliberately crashed bucket
leaves fridolin untouched.

**M4: the GMKtec EVO-X1 Pro. Built on 30 December 2026, see the result above; the PC itself
and the two weeks are still to come.** Loader, fast disks (NVMe), wired network (Intel
I226-V), USB keyboard, screen, installer stick, updates with a way back.
*Done when* the PC installs from the stick, survives pulling the plug during
an update, and runs as a node for two weeks. The same version also installs
and updates in a virtual machine.

**M4b: Windows in a machine of ours. Built on 30 December 2026, see the result above; how little
it costs at rest, only the PC can show.** Wanted by the owner before the PC is there. A program `pc` that makes virtual machines which look like an ordinary PC, so
that an unchanged Windows installs itself from Microsoft's own file and runs there. Seen and
operated in the browser.
*Done when*, on an AMD processor and in a virtual machine first:
1. Windows 11 installs from Microsoft's unchanged file, with nothing but the browser, and
   comes back after a restart. With drivers that Windows brings itself, no extra ones.
2. Screen, keyboard, mouse, network, clock and switching off work.
3. A Windows that does nothing costs less than a twentieth of one processor.
4. It reaches the internet, but not this computer, fridolin, FrIDE, a bucket or another
   machine, unless told so. Whoever breaks out of it is in an empty cell.
5. Pulled plugs leave a Windows that starts.
6. The whole of it takes less than 10 MB on the disk, and nothing in memory while no
   machine runs.

How, decided on 30 December 2026:

| Question | Decision | Why |
| --- | --- | --- |
| Who plays the PC | **Our own hypervisor and our own keeper**, as for buckets: the kernel does processors, their interrupts and clocks; a program in an empty cell does the devices | QEMU would need Linux's interface for virtual machines in our kernel and brings about 150 MB. A program in Go cannot be led astray by a wrong length as one in C can |
| Which devices | NVMe disk, USB with keyboard, a pointer that knows its place, and the installation file as a USB drive; Intel's 82574 network card; a plain screen | Windows has drivers for all of them. And we know NVMe, USB and Intel's cards from the other side: our own drivers |
| Firmware | **OVMF**, the open source firmware (EDK II, BSD licence) that virtual machines use everywhere. A file of 4 MB that only runs in the machine | Windows starts through UEFI and nothing else. The kernel stays free of outside code; this lies beside it like Python or Node |
| Speed | Windows is told that it runs in a virtual machine, by the public interface that Microsoft describes for its own | It then asks for the time by reading memory, and does not wake up a thousand times a second |
| Network | A small network of its own for each machine, in the keeper's cell: it answers as the router, and only plain streams go over its line to the service, which decides about each and makes the connection. (First the service was to be the router itself.) | A machine that has no way to a place cannot be tricked into one, and whatever packets it makes up, they stay in the empty cell |
| Graphics | **None but the plain screen**: office, browser, administration; not games, not video work | A graphics card for one machine alone needs a second one, or parts of the PC that only it can show |

**M4c: containers. Built on 2 January 2027, see the result above.** Wanted by the owner: Linux
containers as with Docker, very light, and as an experiment in the new language Blood. First a
trial whether Blood can do it at all; if it fails, the same in Go.
*Done when*, on both processors:
1. Ready-made images from Docker Hub run unchanged, among them some that start as root and
   become another user, and some with a small system of their own.
2. Docker's usual commands work, with its output and its codes.
3. A container reaches nothing of this computer, and its program has no rights outside.
4. They survive a restart of the system and a killed service.
5. Nothing of it is in memory while no container runs, and less than 2 MB for each that does.

How, decided on 1 January 2027:

| Question | Decision | Why |
| --- | --- | --- |
| The wall | Our cells, extended by users of their own | They hold the brains already. A virtual machine for each would cost memory and time, and needs an AMD processor |
| Layers | A volume for each, a container is a copy of the last one | Our disk copies a volume in no time. Nothing has to be laid over each other while programs run |
| Who keeps them | A service without rights, and a small keeper for each container | Docker's service is root, and so is everybody who may talk to it |
| Downloads | Go, not Blood | They need encryption, and Blood's own says that nobody should rely on it yet |
| Its name | `containers`, not `docker` | A program that finds `docker` expects all of it |

**M4d: the core moves by itself.** From here to M4h the order of 2 January 2027.
*Done when*, in virtual machines, with an empty core without WhatsApp:
1. The core moves from one computer with this system to another and back, asked for in the chat
   and confirmed there by its owner, with its data, its memory and its secrets.
2. The same from an ordinary computer, where the core runs in Docker, to this system and back.
3. A move that fails (the plug of the new place is pulled in the middle) ends with the core
   running at the old place. There are never two.
4. The core's page is not reachable from the local network, before or after.

**M4e: fridolin updates itself.** It changes many times a day, and a move needs the same
version on both sides. So it cannot wait for a new version of this system.
*Done when*:
1. fridolin comes from its own published package, unchanged, with all its tools.
2. "Update" on the page Nodes brings this computer to the core's version, after checking who
   made the package. Nothing of this system is replaced by it.
3. A version that does not start goes back to the one before by itself, also after a pulled plug.

**M4f: fridolin gives tasks to buckets.** FrIDE's buckets are where unknown code belongs.
*Done when* the core, here or elsewhere, starts a task in a bucket of this computer, hears its
questions and its end, and reaches nothing in a bucket that was not allowed for it.

**M4g: buckets for real projects.**
*Done when* in a bucket
1. compilers and packages can be installed, and are still there after a restart,
2. containers run, with `compose` and with images built there,
3. projects of the usual kinds (Go, Node, Python, Rust, C) build and pass their own tests.

**M4h: fridolin looks after the computer.**
*Done when* fridolin can see and, with its owner's approval where something could be lost,
start, stop and change what runs here: containers, Windows machines, buckets, the system's own
update, a restart. Each such right is one that the owner gave to the node, and can take back.

**M5: the core moves in.** Only with an explicit yes from whoever runs that core.
*Done when* the core has moved there and back once, a backup made there was
restored elsewhere, and WhatsApp stayed paired.

**Later:** Raspberry Pi, WiFi, Codex and Antigravity as add-ons.

Size targets, checked from M1 on: kernel and our services under 20 MB; whole
image with Claude Code, FrIDE and tools under 1.5 GB (today's core image is
3.5 GB); from loader to running fridolin under 5 seconds.

## How we test

- Everything is developed in virtual machines (QEMU) on the Mac: x86-64 in
  emulation, which is slow but behaves like a PC, and ARM at nearly full speed.
- GitHub's Linux machines run x86-64 virtual machines at full speed. Every push runs
  all checks there, with 100 runs of Claude Code in a row. About half of them have AMD
  processors (EPYC, relatives of the PC's): only those can check buckets. `gh workflow run
  check.yml -f only=hostile` tries again on another one.
- QEMU also emulates AMD's virtualization with its nested page tables, well enough to
  develop buckets on the Mac (`make fride-check`). It forgives more than a real
  processor. The final check is on the PC.
- QEMU emulates firmware, NVMe and USB, but not the PC's network chip (I226-V), only an
  older relative (`igb`). Our driver runs with that one; whether it does with the PC's,
  only the PC can say.
- On every change: start in a virtual machine and run the checks of the
  milestones passed so far (`make check`). The same checks run on real Linux in
  a container, which tells us what is right.
- Python brings thousands of tests of its own that know Linux's behaviour in
  detail. They run on our kernel and are compared with real Linux.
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
| Wired network | 2 ports, 2.5 Gbit/s. Spec lists say Intel I226-V | One driver of our own, written. **To check on a real one:** a page of the maker names a Realtek 8125BG chip, which would need another driver |
| WiFi and Bluetooth | MediaTek MT7925, says one source | Not supported at first: the PC needs a network cable |
| Graphics, AI unit (NPU), OCuLink | | Not used. The screen shows text through what UEFI sets up |
| Security chip (TPM) | Not checked | Could hold the disk key, see "Not decided yet" |

A normal Linux stick started on it once (nothing installed) lists every
chip ([how](INSTALL.md)). That list decides whether M4's drivers fit. From then on, each new version
is also started once on the PC, from a stick, without installing anything.

**In a virtual machine** the system uses the usual virtual devices (virtio) for
disk, network and screen. Those drivers come first, in M1. M0 needed none: the
programs arrive in memory with the kernel, and the serial port is the screen.

## Risks

| Risk | What we do |
| --- | --- |
| A new Claude Code version needs something our kernel lacks | Pinned version; test before update; the old one stays installed |
| Our kernel has security holes. Nobody but us checks it | Buckets as virtual machines, no open ports outside the tailnet, no secrets that matter on it before M3 passed |
| Data loss from a young file system | Backups off the machine from the first day; the core moves last |
| It never ends: drivers, new hardware, upkeep | One supported PC model and virtual machines, nothing else |
| Anthropic lists Linux, macOS and Windows as supported, not our system | We run their program unchanged, with the user's own login. Problems are ours to solve |
| FrIDE stacks that need Docker do not run | Single containers run since M4c. `compose` and building images come with M4g, inside the buckets, where such projects are; until then such tasks run on another node |
| Blood, the language of the container program, is ten days old. It may change, or stop | One fixed version, checked by its sum. The program is 3,200 lines and could be written again in Go in a day; the walls and the downloads do not depend on it |

**Nobody has to wait for this.** The Linux-based FridolinOS stick is finished
and stays the way to use such a PC until M5.

## Not decided yet

- Restart without a person. What is built: whoever installs chooses between a password,
  typed after each start, and no encryption. A third way would be the key in the PC's
  security chip (TPM): it starts alone, and a disk that was taken out is worthless, but who
  takes the whole PC has the data. It cannot be tested without the PC.

Decided since:

- Buckets when the system itself runs in a virtual machine: they need a virtual
  machine inside a virtual machine, which not every host allows. Where it does not, and
  on ARM, there are **no buckets**, and FrIDE says why. They do not run as cells
  instead: that would be a weaker wall under the same name.
- The repository is public since 29 December 2026.
