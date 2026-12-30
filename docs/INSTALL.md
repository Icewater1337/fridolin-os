# Installing and updating

For the GMKtec EVO-X1 Pro, and for a virtual machine that starts through UEFI. Up to now
only the virtual machine is tested.

## Once: a key for updates

A system takes an update only from somebody it knows. The key is made on your own
computer, before the first stick:

```bash
make -C ~/fridolin-os key
```

It lies in `~/.config/fridolin-os/update-key`. **Keep a copy of it in a safe place and give
it to nobody**: who has it can put any system on your computers. Its public half goes into
every system you build from then on.

## The PC, before anything is installed

The driver for the network is written for what lists of the PC say it has. A normal Linux
stick (Ubuntu, "Try it", nothing installed) tells what is really there. In its terminal:

```
lspci -nn; lsusb; ls /sys/class/tpm; lscpu | head -40
```

In the PC's own settings (`Del` or `Esc` right after switching on): Secure Boot **off**, and
"SVM" (AMD-V) **on**, for FrIDE's buckets.

## The stick

```bash
make -C ~/fridolin-os ARCH=amd64 out/system-amd64.stick
```

Then onto a stick of 4 GB or more. **Everything on it is lost**, so look twice which one it
is: `diskutil list external`. With its number in place of the `N`:

```
diskutil unmountDisk /dev/diskN
sudo dd if=out/system-amd64.stick of=/dev/rdiskN bs=4m
```

The PC starts from it when you choose it in its start menu (`F7` or `F12`). It loads the
whole system into memory, which may take a minute, and asks:

| | |
| --- | --- |
| 1 | Install. It shows the disks and what is on them. Nothing changes until you have written `ERASE` |
| 2 | Only look: a shell. Nothing is written to any disk |
| 4 | The layout of the keyboard: `us`, `uk`, `de`, `ch` |

If the system is on the disk already it can also be put there anew with all data kept.

## The password

The installer asks whether to encrypt the data. Then somebody has to type the password at
the PC after **every** start, also after a power cut and after an update. Until then nothing
runs, also not fridolin. Without encryption it all comes back alone, but who takes the PC
can read everything.

- **A lost password means the data is lost.** `sys password add` makes a second one for a
  safe place.
- `sys password` changes it.
- How it works: [DISK.md](DISK.md).

## Updates

On your own computer:

```bash
make -C ~/fridolin-os ARCH=amd64 out/system-amd64.update
```

Put the file where the PC can reach it, then there, with a path or an address:

```
sys update http://ADDRESS/system-amd64.update
```

1. Everything is looked at first: the signature, each part, and that it is not older than
   what runs. A file that is not right changes nothing.
2. It goes into the half of the disk that is not in use, and is read again from there. The
   system in use is not touched.
3. The PC starts anew, with the new version **on trial**: all services have to run for half
   a minute within ten minutes.
4. If they do not, or the kernel breaks, or the power goes twice, the version before is back
   by itself. `sys` says so, and `sys log crash` what happened.

A cut of the power at any moment leaves one version that works; while the password is waited
for, a cut does not count against a version. `sys update FILE later` waits with the new start
until you do it, `sys update FILE older` goes back to a version from before on purpose. fridolin itself does not update alone here: it
comes with the system.

## Trying it without the PC

What `tests/install.py` does by program, by hand, on a Mac:

```bash
make -C ~/fridolin-os ARCH=arm64 out/system-arm64.stick
```

```
python3 -c 'open("out/try.disk", "wb").truncate(16 << 30)'
out/vm -arch arm64 -uefi -mem 6G -net user -disk out/try.disk -stick out/system-arm64.stick
```

Without `-stick` the same machine starts from its disk.
