# This system as a node of your fridolin

A node is a further machine of your fridolin: it keeps backups, runs commands you
allow, and runs Claude Code in a folder when you ask your core for it. WhatsApp and
your data stay with the core.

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
4. Answer fridolin's message in WhatsApp with `!approve`.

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

More or less of it: `fridolin-node help`. fridolin asks you again when it is more.

`sys` shows how it is, `sys log node` what it said last, `fridolin-node status` what it
offers. `!revoke` on the core sends it away.

## Not yet

- **No update from the core.** The button "Update" changes nothing here. A newer
  fridolin comes with a newer image: update `~/fridolin`, switch the machine off with `sys off`
  and do step 1 again.
- **FrIDE runs on it, but nobody can reach it from outside**: it listens only to the machine
  itself. In a fridolin-os on ARM it has no buckets ([BUCKETS.md](BUCKETS.md)).
- fridolin takes it for one of its nodes in a box, because it reaches the core the
  same way. So its page speaks of `docker compose`; there is none here.

## How it is tested

`make fridolin-node` starts two machines: a core of its own, empty and without WhatsApp,
and a node. They see each other only over a Tailscale network that runs on the
computer. Somebody signs in at the link, the node is approved, and then everything in
the table above is used, by the core's brain where only that may. Both plugs are
pulled, and the node stands still for a while as when the computer sleeps; everything comes
back by itself, with the right time. With `MINUTES=60` it goes on that long and does one of
these every 5 to 15 minutes. Nothing of it goes to anybody outside.
