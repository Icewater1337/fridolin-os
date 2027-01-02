# Our file system

For whoever changes `kernel/src/fs/store`. How it is used is at the end.

## What it promises

- **What was confirmed stays.** After `fsync`, `fdatasync`, `msync` or a write
  with `O_SYNC` returned, a power cut cannot take the data away.
- **After a power cut everything is as it was at one single moment.** Never half
  a rename, never a file with the length of today and the contents of yesterday.
  Without `fsync` that moment is at most about five seconds back.
- **Wrong data is never handed out.** Every block has a checksum, kept with
  whoever points to it. A block that is damaged, old or in the wrong place is an
  error, not data.
- **One bad spot does not cost more than the page of the file it is in.** What
  holds everything together, the blocks of the trees, is there twice, far apart. If
  one of the two is damaged, the other one is used and puts it right.
- **A disk that is damaged worse still opens**, but only for reading, so that the
  rest can be copied away.

## How

Nothing that is in use is ever overwritten. A change writes new blocks, up to
the root of a tree; the last step is one block that names the new root.

- **One state after the other.** All changes since the last state are collected,
  written, made safe (flush), then the block with the root is written and made
  safe. Two flushes for each state. Who calls `fsync` waits for the next state;
  many who wait share one.
- While changes are collected, programs that want to make further ones wait. That
  is short (nothing is made safe during it), and it is why a state is one moment.
- The block with the root exists in two versions, written in turn, each at the
  beginning and at the end of the disk. The previous state stays whole until the
  one after the next is made, so there is always one to fall back to.
- **Everything is in B+ trees** of 4 KB blocks: one for the disk (volumes,
  snapshots) and one for each volume (files, names, where the data is).
- **Pointers name two places** and one checksum. The second place is 0 if the disk
  was full, or if the block is from before M4: such disks are read as they are, and
  every block that changes gets its second one.
- **What is free is told to the disk** (`TRIM`): ten minutes after it is opened all
  of it, piece by piece, then every ten minutes what became free. A piece counts as
  used while the disk forgets it.
- **What is free is not stored.** Opening a disk goes through the trees and finds
  out; so this can never contradict them, and every start checks all trees. With
  200,000 files and 6 GB that takes 0.1 s.
- **Snapshots** cost nothing to make: blocks know in which state they were made,
  so it is known which a snapshot still needs. A **copy** is a new volume that
  starts as a snapshot is. That is what buckets will use.
- **Borrowed contents.** A file can have those of a file of the system's image, without a copy
  (`ioctl` 0xf701): it then is a number of a page in there. Whoever reads or runs it gets the
  image's own pages, which all share. Before the first change it gets all of them as its own. The
  number says which image it is, so after an update nobody gets wrong contents, only an error,
  until `init/system.go` has given it new ones.
- **Memory.** Files are read into pages that programs can map directly. A write
  through a mapped page is noticed the first time, and the page is made read-only
  again when it is saved. When memory runs low, pages that can be read again go
  first, then unsaved ones are saved, then mapped ones are taken back. Names of files
  and blocks of the trees go too, as long as that helps, before a program is ended.

## Encryption

The part of the disk with the data can be encrypted; the installer asks. The layer is
under the file system (`kernel/src/dev/sealed.rs`): AES with 256 bits in the mode XTS,
with the processor's own instructions. It costs about a sixth of the speed of a very
fast disk.

- **The key is random and never changes.** It lies in the first megabyte of the part,
  itself encrypted, once for each password (`parts/locks.go`: PBKDF2, most of a second
  for each guess, then AES-GCM). That is there twice, and only one of the two is
  written at a time.
- **The password is asked for at the console after every start**, before anything else
  runs. So a machine that lost its power does not come back alone. A key in the PC's
  security chip would change that; it is not built.
- **Without the password the data is lost.** `sys password add` makes a second one, for
  a safe place.
- What is not hidden: how much is written and where, which blocks are free (`TRIM`), the
  system itself, which is the same for all, and the last 32 KB of what the kernel said
  before it broke, if it did.
- **What it does not protect from: somebody who changes the disk, or the PC, and puts it
  back.** They could put a system there that notes the password. Or a disk that is not
  encrypted: then no password is asked for, and the start says "the data is not encrypted".
- An update on trial has all the time it needs while it waits for the password.

## Faults that testing found

The worst ones, because they show what kind of test is needed:

- `fsync` could return too early while another save was collecting changes. About
  one in several hundred power cuts lost a confirmed write. The first version of
  the power cut test missed it: its disk answered at once and in order. Now every
  request takes a random time and answers come in any order. **When something in
  the way a state is saved changes, run many cuts with different disk speeds.**
- A test for the reports of free blocks passed although blocks were reported too
  early, on purpose: it never got as far as the case. Since then the disk of that test
  fills with garbage what it forgets, and does so between any two cuts.
- Reading ahead with no memory left handed out an error for good data.
- Disconnecting a disk without saving left its files in memory for ever.

## Not there yet

| Gap | Matters when |
| --- | --- |
| Opening reads all trees. By what was measured, about half a second for a million files | Many millions of files |
| No quota for a volume | M2, cells |
| Extra file attributes, `O_DIRECT` (accepted, but goes through memory) | When a program needs it |

## Using it

`/dev/store` takes one command at a time as text, and reading it lists what
there is:

```
format vda [erase]      open vda      close vda [drop]      check vda [data]
unlock vda FIRST KEY    lock vda      (encryption: makes the disk vda-clear, or ends it)
create vda:data         snapshot vda:data vda:data@monday   delete vda:data@monday
copy vda:data@monday vda:other        rename vda:other vda:new     (one without snapshots, not in use)
mount vda:data /data    unmount /data
show /data/a/folder /opt/b            hide /opt/b
root /place                 (what is mounted there becomes the root of everything: a bucket's system)
```

`show` puts a folder of a disk over another one, for reading only; what was there comes back with
`hide`. fridolin's published versions lie over the one of the system that way.

`format` refuses a disk that is not empty, unless told `erase`. `check` compares
everything with everything; with `data` it also reads all contents.

The checks: `store` (random changes against a model), `cuts` (power cuts),
`volumes` (snapshots, copies, a full disk), `lent` (borrowed contents), `sealed` (encryption, against what Node's
own computes), `damage` and `damage-in` (flipped
bits, with and without checksums), `big` (more data than memory), and the usual
programs with their files on such a disk (`store-git`, `store-python`, ...).
More power cuts: `out/check -arch arm64 -cuts 5000 cuts`.
