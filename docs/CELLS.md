# Our cells

For whoever changes `kernel/src/cell.rs`, or wants to know what a brain can do.

A cell is a wall around programs that nobody has to trust, above all fridolin's
brains. It is one kernel, not a virtual machine: cheap (under a millisecond to make), but
a mistake in our kernel is a hole in the wall. That is why FrIDE's buckets are to be
virtual machines instead.

## What a cell promises

| A program inside | |
| --- | --- |
| **Files** | sees only what it was given, each part readable or writable as said. The rest is not forbidden but not there. What it writes elsewhere stays in memory of its own and is gone with it |
| **Processes** | sees and reaches only those of its cell, also with a number it guessed. It has no process number 1 |
| **Users** | knows one user, itself. Everybody else is called 65534. The caller's rights stay outside, and nothing brings them back: no program that runs as root for others, no cell in a cell. A container's cell is different, see below |
| **On this machine** | reaches services of its own cell and of its keeper (the process that made it, for a brain fridolin's core), nobody else's. Nobody outside takes something in the cell for a service of the machine |
| **Other machines** | may be called, or nobody with `--unshare-net` |
| **Terminals** | cannot type for others, and signals of a terminal stay in the cell |

| One cell can take | At most |
| --- | --- |
| Memory, with files in memory, network data and what the kernel keeps for it | Half of the machine, or `--memory`. If it wants more, one of its own programs ends. Never one outside |
| Processes and threads | 4,096, or `--tasks` |
| Processor | As much as one busy thread outside, however many threads it has |
| Disk | Half of what is free, and never the last sixteenth |
| Ports, network memory | A sixteenth of the memory all connections together may have. Ports stay for others |

A cell ends with its first process, everything else in it too, and gives back all it
had. At most 1,023 exist at once.

`/proc/cells` lists them, outside: number, first process, processes, threads, memory
and its limit, disk, processor time, name. And `/proc/PID/status` says there in which
one a process is, as `Cell:`.

## How a program gets in

By one call of our own, number 20307. A list of words says what the cell looks like;
if one of them cannot be done, nothing happens and the caller hears which one. So a
wall is never half built.

fridolin does not know that call. It starts `bwrap`, as on Linux, and our `bwrap` (it is
`/sbin/init` under another name, `init/cell.go`) reads the same options and makes that
one call. **So fridolin needed no change.** An option it does not know is an error, never
ignored. Two are our own: `--tasks N` and `--memory BYTES`.

## Cells with people

[Containers](CONTAINERS.md) are such cells. Programs that are made for them want to be root, make files for other users and
then become one of them. Such a cell begins with the word `users` and has 65,536 users of
its own, 0 to 65,535.

| | |
| --- | --- |
| **Who they are outside** | User *U*'s people have the numbers from *U* × 65,536 on. There is no table and nobody to ask: every user from 1 to 65,533 has people, and always the same. Root has none |
| **What their root may do** | Chown, chmod, read, write and signal what is theirs; become one of them; use every port of the cell; change its root folder. The kernel asks for each of these whether it concerns one of them. Everything else that root may on a system is refused, **also where the kernel's question was forgotten**: the usual question always gets a no in a cell |
| **Files of others** | Look like 65534's, and their mode counts as for a stranger. A program that runs as its owner does so only if the owner is one of them |
| **From outside** | *U* may do with the files and programs of its people what root may do with everybody's, and nobody else may (but root) |
| **A friend** | Root can give a program a friend: another user whose files count as its own, also for the people in the cells that it makes. What they make in the friend's folders belongs to the friend. That is how the containers of a [bucket](BUCKETS.md#containers-in-a-bucket) work with the project of its agent. Nothing but a service with `friend` in its file has one (`prctl(20307, uid, gid)`) |
| **A door** | A listener of the computer that root or its owner opens for the cells of one user (`setsockopt(…, 20307, 2, uid)`) can be reached from them, at the first address of their network and the same port. All others stay closed |
| **Number 1** | Is the first process of the cell, in the eyes of everybody in there, its own too: some images begin with a program that insists on it. All other numbers are the real ones |

Words that only such a cell has:

| Word | |
| --- | --- |
| `uid N`, `gid N`, `group N`, `rights BITS` | As whom the program starts, and which of root's rights there are at all |
| `host NAME` | What the machine is called inside |
| `network NAME ADDRESS` | An address like 10.88.0.5, also several. Cells of one user in the same network reach each other by it. Their user reaches them from outside, nobody else does. An address of such a network that nobody has is refused, and never looked for elsewhere |
| `join NUMBER` (first and instead of `users`) | Into one of the caller's cells that runs already. It gets no other walls than the cell has |

**Ports from outside.** Whoever listens outside on a port can say, with an option of our
own on that socket (level 20307, option 1, the value an address), that callers are for
that address. The kernel then hands each one directly to who listens in the cell. No
program stands between them, the cell sees who really calls, and a caller is refused if
nobody listens.

**Volumes.** A user may make volumes whose names begin with its number and a dot, and
mount them on folders of its own (`/dev/store`).

## How it is built

- **Numbers are the same inside and outside**, but for number 1 (`seen` and `meant`, one
  function for each way). What is hidden is not renamed, it is not found. Everything in the kernel that looks for something by a number or a name asks
  `cell.rs` first. That is one question at each such place, and each new one must ask it.
- **The view** (`fs/view.rs`) is a list of places, the last one counts. A folder that the
  cell got belongs to a mount of its own, so "above it" ends there.
- **Memory** has an owner for every page. That makes the limit exact, also for what the
  kernel needs on behalf of a cell.
- **Who has to end** when memory is short is looked for only among those who are
  over: in the cell if it is at its limit, among all cells if the machine is.

## How it is tested

| | |
| --- | --- |
| `cells` | Every promise above, by a program that tries to break it: as root and as an ordinary user, with and without a terminal and a network |
| `people` | The same for cells with people: their root against everything outside, addresses and ports between cells, users and two machines, going into a cell while it ends, volumes of a user |
| `greedy…` | Eight ways to take everything, alone and several at once, while a program outside measures how long it waits; thousands of cells one after the other; 1,023 at once |
| `walls` | Random calls, in five cells, two of them as root among people, beside a program of the same user that must not notice. Longer: `python3 /tests/walls.py SECONDS` |
| `fuzz` | Random calls, among them the one that makes cells |
| `make fridolin-inside` | fridolin's own tests, about 2,660, compiled for Linux and run here, with its sandbox tests; then a real core with two brains, one of them hostile |

On GitHub's real AMD processor a program outside waited at most 20 ms in 98 of 100
cases while cells did their worst, once 231 ms.

## Known gaps

| Gap | Matters when |
| --- | --- |
| Networks are for IPv4, and a port that leads into a cell for TCP | Something inside wants to be called by UDP |
| Half of the free disk is per cell and counts from zero for a new one. A brain that fills its folder, run after run, comes closer and closer to the last sixteenth, but never into it | fridolin does not look at the size of a brain's folder. A limit per brain would be a volume of its own |
| Numbers of processes are the machine's: from its own a cell can tell how many started meanwhile | Not known to help anybody |
| How long a call takes depends a little on what others do | Only against somebody who measures patiently. Also so on Linux |
| The processor's own leaks (Spectre and relatives) are closed as far as x86-64 offers a switch: it forgets what it learned about jumps when a program of another cell follows, the two halves of a core do not learn from each other, and the kernel does not go by what programs taught it. Numbers and addresses from programs are cut to size also for a processor that runs ahead. Still open: two cells on the two halves of one core at once can measure what the other one does; older Intel processors (before about 2019) leak the kernel's memory (Meltdown) | Somebody measures patiently on the same core. The PC has no Intel processor |
