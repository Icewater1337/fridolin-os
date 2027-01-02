# This system as a node of your fridolin

A node is a further machine of your fridolin: it keeps backups, runs commands you
allow, and runs Claude Code in a folder when you ask your core for it. WhatsApp and
your data stay with the core, unless you [move it here](#the-core-can-come-here).

## Making one

Everything happens in a virtual machine on your computer. Your running fridolin is
not touched; it gets one more node, as from any other computer.

1. Start the machine, in a terminal window that stays open:

   ```bash
   make -C ~/fridolin-os ARCH=arm64 node
   ```

2. Send `!join` to fridolin in WhatsApp. The answer has a code (`fj-…`) and the
   address of your core (`fridolin-core.….ts.net:8766`).
3. In the window from step 1:

   ```
   fridolin-join CODE ADDRESS
   ```

   It shows a link of Tailscale. Open it in your browser and sign in: the machine gets an
   address of its own in your network. The code works for ten minutes; if that was too
   short, take a new one and repeat the line.
4. Answer fridolin's message in WhatsApp with `!approve`, once the window says "This
   machine is a node now".

For Claude Code on the node, sign in once, in the same window:

```
runuser -u fridolin -- env HOME=/data/home claude auth login
```

The computer may sleep; the node is back seconds after it wakes up. After a restart of the
computer do only step 1 again. The rest is on the machine's disk, the file `out/node-arm64.disk`. **That file holds the node's keys and logins and is
not encrypted.** A machine that is [installed](INSTALL.md) from the stick can encrypt it.

## What it offers

| | |
| --- | --- |
| Commands | `uname`, `uptime`, `df`. Nothing else |
| Files | `/data/shared`, reading and writing |
| Backups | in `/data/backups` |
| Claude Code and a shell | in `/data/work`, each in a [cell](CELLS.md) |
| FrIDE | Coding work, and its questions and news back in your chat. Of FrIDE's [buckets](BUCKETS.md) only those that you [open](#coding-work-in-a-bucket) |

More or less of it: `fridolin-node help`. fridolin asks you again when it is more.

`sys` shows how it is, `sys log node` what it said last, `fridolin-node status` what it
offers. `!revoke` on the core sends it away.

## Coding work in a bucket

FrIDE comes with the system and is connected to the node by `fridolin-join`. A machine that
joined before it did that is connected with `fridolin-fride`.

A bucket is closed to fridolin until you open it, in FrIDE in the bucket's settings or at the
console:

```
fride bucket companion NAME on
```

Then tell fridolin what you want and in which bucket. It hands the work to FrIDE there, its
questions come to your chat, and so does the end.

- A bucket that sleeps wakes up for work, and for nothing else. Asked how the work is doing,
  fridolin says what it heard last and lets the bucket sleep.
- fridolin sees only what it started itself. Of a closed bucket it does not learn even the name.
- The work stays in the bucket. It does not move to another computer and no copy of it goes to
  the core. When fridolin closes it, FrIDE keeps it in the bucket for 30 more days.
- Claude Code asks once in each bucket whether it may trust the folder. Answer that in FrIDE, in
  the tab of the first task; fridolin tells you that it waits.
- Repositories are added in FrIDE. fridolin cannot do that here.

## Newer versions of fridolin

fridolin changes far more often than this system, so it has its own way to come here: its
**published package**, unchanged, with everything that belongs to it (Claude Code, Codex, `agy`,
Plaud, `cloudflared`, the Python packages).

- **From the core:** "Update" on the page Nodes, or automatic updates there, as for any other
  node.
- **At the machine:**

  ```
  fridolin-update            the newest version
  fridolin-update VERSION    that one
  fridolin-update back       the one before
  fridolin-update status
  ```

What happens:

1. fridolin itself checks the request and who built the package: its own repository on GitHub, on
   the main branch. Nobody has to be signed in for that.
2. Only the parts that are new are fetched. The first time that is about 1 GB, later mostly
   170 MB.
3. The package lies on the disk and is put over `/opt/fridolin`, `/usr/local/bin` and
   `/usr/local/lib`, only to be read. **Nothing of the system is replaced**, and the version that
   came with it stays below.
4. The new version is on trial. If the node is not connected to its core within five minutes, the
   version before comes back by itself, and the core is told. The same happens at the next start
   if the machine loses its power meanwhile.

A package that needs something which this system does not have yet is refused before anything
stops, and the message says what. Then the system needs an [update](INSTALL.md) first.

## The core can come here

Every machine with this system that is a node can also take the core, and give it back:

```
!movecore NAME
```

in your chat. fridolin shows what will happen and asks. Then the core's data goes to the machine
and it starts there; in our tests it was away for 17 seconds. What moves is fridolin's own data:
settings, memory, brains, the WhatsApp login, the keys. Buckets, containers and Windows stay on
their computers and are reached through the node there.

- Both machines need the same version of fridolin, and the core needs its lease and a store for
  its exports, as for every move (`docs/CORE.md` in fridolin's repository).
- If the new place does not get through, for example because its plug is pulled, the core starts
  again at the old one. fridolin waits 15 minutes for the new place before it does that.
- The core's page stays closed to the local network. The way in is your Tailscale network.

A core that **began** on this system has no node yet, and without one it cannot move. At its
console:

```
fridolin-join --own NAME
fridolin-node core-host export
```

The first line makes the machine a node of its own core. The second makes the first export, which
a move needs. Keys that the core needs on the machine: `fridolin-node secrets set NAME`.

## Not yet

- **FrIDE runs on it, but nobody can reach it from outside**: it listens only to the machine
  itself. In a fridolin-os on ARM it has no buckets ([BUCKETS.md](BUCKETS.md)).

## How it is tested

`make fridolin-node` starts two machines, twice: a core of its own, empty and without WhatsApp,
and a node. They see each other only over a Tailscale network that runs on the
computer. Somebody signs in at the link, the node is approved, and then everything in
the table above is used, by the core's brain where only that may. Both plugs are
pulled, and the node stands still for a while as when the computer sleeps; everything comes
back by itself, with the right time. With `MINUTES=60` it goes on that long and does one of
these every 5 to 15 minutes. The second pair does coding work in a bucket: the core hands it
over, is asked, answers, Claude Code commits there, and the core closes it. What is not open to it
is refused. Nothing of it goes to anybody outside.

`make fridolin-move` lets a core move: from an ordinary computer with Docker to this system and
back, and between two machines with it. The plug of the core's machine is pulled, and that of the
new place in the middle of a move.

`make fridolin-published` needs the internet: a machine with the core fetches the newest
published fridolin, its node follows with "Update", and every tool has to start. What goes wrong
is tested with small made-up packages in `make check` (`package`, `package-cuts`): versions that
break or never connect, packages for another system, a pulled plug at any moment.
