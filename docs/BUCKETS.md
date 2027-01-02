# FrIDE's buckets

For whoever changes `kernel/src/arch/x86_64/bucket.rs` or `init/buckets.go`, or wants to
know what an agent in a bucket can do.

A bucket is a virtual machine that runs our own kernel once more. Unlike a cell
([CELLS.md](CELLS.md)) it does not talk to the kernel your fridolin runs on. So a mistake
in that kernel's many calls is no way out, and a crash in a bucket stays in the bucket.
All workspaces of a bucket share one machine: the bucket is the wall, never the workspace.

## What a bucket promises

| A program inside, even as root and with a kernel of its own | |
| --- | --- |
| **Files** | sees its own copy of the system and the bucket's own disk. What it changes there changes nowhere else. Nothing of the computer, of FrIDE or of other buckets |
| **Network** | has none, not even a network card. It can ask for a connection to a name and a port; the service outside makes it if a rule of this bucket allows it. The computer itself, fridolin, FrIDE and other buckets are refused unless a rule says `localhost`, other machines of the local network and the tailnet unless a rule has their whole name, without a star |
| **Logins** | holds stand-ins. The service puts the real one into requests to the host it belongs to, only encrypted (or to this computer itself), and only in headers that are for logins. If the host sends it back, the bucket gets stars. Secrets that FrIDE gives as plain variables are inside, as FrIDE says |
| **Ports** | can be reached from this computer only, at a port the service picks, if FrIDE asked for it |
| **Crash** | ends itself. FrIDE sees it and starts the bucket again when it is needed, with its files |

| One bucket can take | At most |
| --- | --- |
| Memory | What FrIDE gives it (8 GB) and a little for its keeper, taken when it is used and given back when it is free. If the computer has less, the bucket ends, not fridolin |
| Processor | As much as one busy program outside |
| Disk | 64 GB, and never the last sixteenth of the computer's |
| Connections | 512 at once |

A bucket nobody uses for 30 seconds is switched off; its files stay. It starts again in
1 to 2 seconds in emulation, by itself, with the next command.

**What stays:** everything but `/tmp` and `/run`, also what root installs. `sudo apt-get update &&
sudo apt-get install build-essential` in a bucket is there tomorrow as well.

**A system of its own** ([system.go](../init/system.go)). At its first start a bucket gets all files
of the system on its disk, in 0.3 seconds and 10 MB: they have the contents of the system's files
without a copy ([DISK.md](DISK.md)) until somebody changes them. So all buckets still share the
memory for programs, and only what differs takes room. After an update of the system outside, what
nobody touched in the bucket becomes the new one's. What was changed, added or deleted in there
stays so, and packages installed with `apt` are updated with `apt`, in the bucket. One thing to
know: a file of the system that somebody only *moved* to another place gets the new contents too,
and goes if the new system has no such file.

## Containers in a bucket

Projects often come with containers: a database, a queue, themselves. In a bucket `docker`, `docker
compose` and `docker build` work as their scripts expect, without `sudo`. They are our own
[containers](CONTAINERS.md), with the same gaps, in the machine of this bucket.

| | |
| --- | --- |
| **The project's folder** | A container that gets it (`-v .:/app`) may read and write it as if it were root there, and what it makes belongs to the agent. So nothing is left over that only root can delete |
| **Other machines** | Only through the bucket's own way out, by the bucket's own rules. Containers are told so as programs in the bucket are, by `HTTPS_PROXY` and the like. What ignores these has no network |
| **Logins** | A host that a login belongs to answers with the bucket's own certificate. Containers do not know it, so for those hosts they need it from you: `-v /etc/ssl/bucket.crt:…` |
| **Ports** | `-p` opens them in the bucket, where the agent, and FrIDE's preview, find them |
| **When the bucket is switched off** | they end, as with every computer. Those with `--restart` are there again when it is switched on |

If somebody installs Docker itself, its commands take the place of ours, but its service cannot run:
it needs Linux's own walls.

## How to use it

FrIDE does it all, unchanged: it knows the command `sbx` of Docker's sandboxes, and our
system brings an `sbx` of its own that takes the same words. For looking inside:

```bash
sbx ls
```

`sbx exec -i NAME bash` runs something in a bucket, `sbx policy ls` shows what each may
reach, `sys log buckets` what was refused. Only root and FrIDE's user can do that.

**fridolin and a bucket.** Your core can hand work to a bucket that you open to it
([NODE.md](NODE.md#coding-work-in-a-bucket)). Every other bucket stays closed, and the core does not
learn that it exists. FrIDE outside the bucket takes what the one inside answers as data, never as
an order, and passes on only what belongs to the core's own work.

**Where there are none.** Buckets need a processor with AMD-V. On ARM and on Intel there
are none, and FrIDE says so. If the system runs in a virtual machine, that one's host has to
allow machines within it (QEMU: `-cpu host` with KVM on AMD). FrIDE itself works without.
We do not make a cell look like a bucket: it would be a weaker wall under the same name.

## How it is built

```
 FrIDE ── sbx ── service "buckets" ── line ── agent ── programs     user fride │ in the machine
                  │ rules, logins              (init/inside.go)
                  └ keeper: a program in a cell, whose memory is the machine's memory
                                               our kernel ── hypervisor
```

- **The hypervisor** (`bucket.rs`, `svm.rs`) knows three things: memory, processors and
  interrupts. The machine's memory is a part of the keeper's, its processors are the
  keeper's threads. So scheduler, limits and the end of it all are those that programs have.
  It never reads the machine's code to imitate an instruction.
- **The keeper** (`machine.go`) plays the devices: disk, console, the line. It sits in a cell
  without network, files or other programs. Whoever breaks out of the machine is in there.
- **Page tables of its own.** The machine does not use the keeper's tables. It gets a second
  set, filled as it touches memory and cleared where the keeper's change.
- **Our kernel inside** knows that it is in a bucket and asks by calls instead of using
  imitated chips. It gives free memory back.
- **The line** (`mux.go`) is the only connection. Many streams share it. Each side takes only
  what it has room for. A machine that breaks the rules loses the line and is switched off.
- **The service** (`buckets.go`, `proxy.go`) runs as FrIDE's own user: the wall is between a
  bucket and everybody else, not between FrIDE and what it uses.
- **Logins.** For hosts that a login belongs to, and no others, the proxy opens the
  encryption and closes it again on the way out. The bucket trusts a certificate for that,
  made up at each start. The command that prints the login is asked for each request, so a
  renewed one counts at once.

## How it is tested

| | |
| --- | --- |
| `bucket` | Our kernel in a machine: start, memory given and taken back, limits, disk, crash, sudden end |
| `in-calls`, `in-many` | Our checks of calls, and Python, Node, git and Claude Code, once more inside a bucket |
| `hostile` | Kernels made up at random, each with 600 pieces chosen to hurt: registers, interrupts, broken page tables, lying devices, noise. Beside them a decent machine and a program outside have to calculate correctly |
| `buckets` | The service and `sbx`: every promise above, tried from inside; machines that lie on the line or take nothing from it |
| `c-building` `c-moving` `c-composing` | Containers in a system like a bucket's ([CONTAINERS.md](CONTAINERS.md#how-it-is-tested)) |
| `own` | A bucket's own system: laid, changed as people change one, brought to another version, also with the power going in the middle |
| `make fride-check` | FrIDE itself, x86-64: Claude Code in two buckets at once, each looks for the other's files, secrets and ports, one crashes in three ways while fridolin is asked all the time. Then FrIDE's own three tests with real sandboxes, unchanged |
| By reading | Somebody who had not written it read the whole wall like an attacker, on 29 December 2026, and found ten things. Two were bad: one instruction at the very last address ended the whole computer, and a host that quotes a request gave a login away. All are corrected but one, which FrIDE wants so (see below), and each has its check |

## Known gaps

| Gap | Matters when |
| --- | --- |
| Tried on real AMD processors only inside GitHub's own virtual machines | The PC is the first without a layer below: M4 starts with these checks |
| Where the system is itself a virtual machine, the wall between buckets is only as good as the layers below. On GitHub's older AMD computers (EPYC 7763 and 9V74, not on the newer 9V45) a hostile kernel can make another bucket crash: they give the fault with which a machine ended to the next one on that processor. It learns nothing by that | Somebody runs this system with hostile buckets on such a rented computer |
| The processor's own leaks. As with [cells](CELLS.md), it forgets its predictions between buckets, but two that run on the two halves of one core at once can measure each other. And a bucket's kernel may lead the ends of functions in ours astray for a moment (AMD calls it SRSO). Zen 5 is said to have a switch against that; it can only be tried on the PC | Before unknown code runs beside secrets on the PC |
| All buckets share the memory of the system's programs, read only. By timing, one can tell what another one recently used | Only against somebody who measures patiently |
| Containers inside are ours, not Docker's: no `push`, no `login`, no socket for Docker's own interface ([all of them](CONTAINERS.md#known-gaps)) | A project's tests start their containers through that socket (Testcontainers) |
| `sbx exec -t` (a terminal) does not exist. FrIDE does not use it: it has terminals of its own inside | Somebody wants a shell by hand: `sbx exec -i NAME bash` |
| A bucket's disk file grows and does not shrink when files in it are deleted | A bucket that wrote a lot once. Removing the bucket frees it |
| A hostile kernel can make the service hold about 250 MB: data that nobody fetches, requests that never end | Many hostile buckets at once |
| A login belongs to a name, not to a port, as FrIDE has it. One for `localhost` goes to every port of this computer that a rule allows | A bucket has a login for `localhost`, and a rule for another bucket's port |
| What a host sends back in another spelling, or over a websocket, is not looked through for logins | A host that repeats logins at all |
