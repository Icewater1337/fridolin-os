# Windows and other PCs, in machines of their own

`pc` makes ordinary PCs out of nothing: each a virtual machine of ours that looks like a
PC to what runs in it. Windows 11 installs itself there from Microsoft's own, unchanged
file. You see and use it in the browser. The computer needs no monitor.

It needs a processor of AMD, as [FrIDE's buckets](BUCKETS.md) do.

## Installing Windows

1. Get the file from Microsoft: "Download Windows 11 Disk Image (ISO) for x64 devices", on
   its page [Download Windows 11](https://www.microsoft.com/software-download/windows11).
   **The licence is a matter between you and Microsoft.** To try it out there are versions
   for 90 days in its [Evaluation Center](https://www.microsoft.com/en-us/evalcenter/download-windows-11-enterprise).
   Such a trial has to reach Microsoft once. Until then it says that its licence is expired,
   and switches itself off after an hour.
2. On this system, ask for a link to the page with the PCs:

   ```
   pc open --network
   ```

   It shows two links, one for a browser on this computer and one for other computers in your
   network. They work once, within ten minutes. The browser warns you that it does not know the
   computer; the number that the command shows is the one of the right certificate.
3. On the page: "Add a file from this device" and choose the file. Then give the new PC a
   name, choose the file under "Install from", and "Make it".
4. Start it and open its screen. Windows' installer asks its questions, as on any PC, and
   restarts by itself several times. On the slow computers of our tests that took 35 to 90
   minutes with LTSC, and one to three hours with the usual version. Before it lets anybody in, it loads updates, and it may stop there with one of two
   pages: at "Why did my PC restart?" go on with "Next", at "Something went wrong" with "Try
   again". Use the mouse, the first one does not listen to the keyboard. Both come from Windows
   itself.
5. When it is done, take the file out: `pc set NAME --installer none`. It is not needed
   any more, and `pc drop FILE` gives back its room.

Everything can be done with the command alone too:

```
pc get https://…/Windows.iso
pc new windows --installer Windows.iso --memory 8G --cpus 4 --disk 64G
pc start windows
```

`pc help` shows the rest.

## What a PC here can do

| | |
| --- | --- |
| Screen | up to 2560x1600, in the browser: office, browser, administration. **No games, no video work**: there is no graphics card |
| Keyboard, mouse | in the browser. The keys are those of an American keyboard by their place: choose your layout in Windows |
| Sound, USB devices, printers | none. A printer in the network: `--allow` |
| Network | the internet. Not this computer, not fridolin or FrIDE, not another PC, not your local network, unless you say so |
| Clock | begins with the time in London. Windows corrects it from the internet as soon as it can, and it stays that way |
| Disk | takes only as much room as is in it |
| On and off | "Switch off" and `pc stop` press the power button, as on a PC: Windows shuts down. With updates at its end that takes minutes. Now and then it asks whether it should close an app, and locks itself when nobody clicks "Shut down anyway" within a minute. **A locked Windows does not listen to the button**; you are told so after a minute. Sign in and switch it off there, or use "Battery empty" (`pc stop --battery`): Windows then switches itself off in order, but does not ask what to save |
| When this system goes off | it does both for each PC, the button first, and starts them again afterwards. After 15 minutes it pulls the plug |

**A way in from outside**, for Remote Desktop for example, once you have switched that on in
Windows:

```
pc set windows --publish 0.0.0.0:3389:3389
```

Without `0.0.0.0:` it is there for this computer only. **A way out to one device** in your
network, for example a file server: `pc set windows --allow 192.168.1.20:445`. Both count from
the next start of the PC.

## Walls

- The PC's processor time, memory and devices are its own. Nothing of this system is in it: no
  shared folder, no shared clipboard.
- Its keeper, the program that plays the devices, runs as a user without rights in an empty
  [cell](CELLS.md): it has the PC's disk, the installer and one line to the service. It has no
  network of its own. The service on the other side of that line decides about each connection.
- The page answers only to browsers that came with a link from `pc open`. `pc open --close`
  sends all of them away again and closes the page to the network. What a browser shows to
  be let in is a key that the page keeps, not a cookie: it would send that to a port you
  published too, which means to the PC.
- Names of computers go to this system's own name server, but only ordinary questions, one
  name at a time.
- What a PC wanted to reach and may not is in its log: `pc log NAME`. What it does reach is
  written down nowhere.
- A PC cannot stop this system by asking for too much: its memory, its connections, its
  log, how often its clocks ring and how large its pictures are have limits.
- What is on the PC's disk lies under `/data/pc`, and is encrypted if the
  [data partition](INSTALL.md) is.

## How it is built

| Part | Where | What it does |
| --- | --- | --- |
| Kernel | `kernel/src/arch/x86_64/bucket/pc.rs` | the PC's processors with their interrupts and clocks, and the interface by which Windows knows that it is in a virtual machine |
| Devices | `pc/` | disk (NVMe), USB with keyboard, pointer, the installer's drive and a battery when one is needed, network card (Intel 82574), screen, and the small network around it. Written in Go, tested by itself with `go test ./pc` |
| Keeper | `init/pckeeper.go` | one for each PC that runs |
| Service and command | `init/pcs.go`, `init/pcpage.go` | which PCs there are, the page, the ways out and in. It sleeps, and takes no memory, until somebody calls `pc`; it stays while a PC runs, a link is valid or a browser is let in |
| Firmware | `/usr/lib/fridolin-os/pc-firmware` | OVMF (EDK II, BSD licence) as Debian builds it. The only part that is not ours, and it runs only inside the PC |

Windows gets nothing installed by us: no drivers, no tools. Two settings of Microsoft's own
turn off its installer's question for a security chip (TPM) and for Secure Boot, which these
PCs do not have. A third one says that Windows is to switch itself off when a battery runs out.
For a Windows that did not get that from our installation, type once, as its administrator:
`powercfg /setdcvalueindex SCHEME_CURRENT SUB_BATTERY BATACTIONCRIT 3`. Windows may therefore refuse large yearly updates of the usual version later;
the installer's file of the new version does them.

## How it is tested

- `out/check -arch amd64 pc`: our own system in such a PC, with its disk, screen, keyboard, power
  button and pulled plug, the page, and what the keeper can reach.
- `out/check -arch amd64 pc-off`: the whole system goes off while such a PC runs, and both are there
  again.
- `out/check -arch amd64 ticks single`: the hypervisor's messages and Windows' odd single steps,
  each with a system of a few hundred bytes.
- `make guest-check`: an unmodified Linux from Debian in such a PC. Its drivers for the network
  card and the serial port know nothing of us. Loads of 30 MB each way, a way in, a way out,
  the walls, switching off.
- `tests/windows.py`: a real Windows, on GitHub's computers with processors of AMD, by hand:
  `gh workflow run windows.yml`. What came out: [the plan](PLAN.md).

## Known gaps

- No security chip, no Secure Boot, no sound, no shared folders, one screen.
- The PC's memory is taken from the start as Windows uses it, and is given back when it is
  switched off, not before.
- A PC cannot be put to sleep and woken up; it can only be on or off.
