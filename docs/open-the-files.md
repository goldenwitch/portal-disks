<!-- SPDX-License-Identifier: BUSL-1.1 -->
# Open the files

Your application lets a person read the files of a part of another computer's disk, such as to copy them off a computer
that no longer starts. It can [list the disks](see-the-disks.md) already.

**Nothing on the disk changes,** not even where its computer lost its power and the filesystem's log has still to be
applied. An ordinary mount writes that log to the disk, also one that is read-only. Here the log is applied in the
server's memory, so the newest files are there and the disk is as it was. Where the log of an NTFS can't be applied,
`files.is_current()` is false: the files that were saved last can be missing, which the person should know.

The library opens the files in a folder on the server. Your application reads them there, or has [Portal
Files](https://github.com/goldenwitch/portal-files) copy them to the client.

```rust
use contracts_behaviors::Session;
use portal_disks::{Client, Disk, NotAnswered};

async fn look<S: Session>(client: &Client<S>, disk: &Disk, number: u64) -> Result<(), NotAnswered> {
    let files = client.files(&disk.target(), Some(number)).await?;
    println!("they are in {} on the server", files.folder());
    // They are closed once `files` is dropped.
    drop(files);
    Ok(())
}
```

- **Hold on to `files` for as long as they are read.** They are closed once it is dropped, once the session ends, and
  once the server's application calls `server.close()` for a restart. A program that has a file open then can read no
  more from the disk.
  `files.closed()` returns when the server closed them.
- **One part is open at a time** in a session. The next waits until `files` is dropped.
- **The part can't be changed meanwhile.** Who asks for that is told that it is `InUse`. Other parts of the disk can be.
- **Give `None` for the number** where the disk has a filesystem and no parts, which the listing has as `Has::Whole`.
- **The files can only be read.** Nothing there can be run, and nothing there stands for a device. The folder is root's
  alone.
- **Protected parts can be opened too,** as `protecting` is about changes.
- **If the server's program is killed,** the files stay open until the computer restarts, or until someone unmounts what
  is in the `portal-disks-` folders of the system's folder for temporary files.

## Serve the files with care

What is on the disk was written by someone else, who can have meant harm. An application that hands the files on:

- Copies a link as a link. The system follows none there, since one can lead to a file of the server itself.
- Opens only files and folders, as the others can keep a program waiting.
- Minds who may see the files. Root can read all of them, whoever they belong to.

## What can be opened

The server's system has to know the filesystem. The library asks it for these, as its modules are called:

| `kind` | Module |
| --- | --- |
| `ext2`, `ext3`, `ext4` | `ext4` |
| `ntfs` | `ntfs3` |
| `exfat` | `exfat` |
| `fat` | `vfat`, `nls_cp437` and `nls_iso8859-1` |
| `xfs` | `xfs` |
| `btrfs` | `btrfs`, of Linux 6.7 or newer. An older one can't tell the view from the disk. Each subvolume is a folder. |
| `iso9660` | `isofs` |

The server also needs `/dev/fuse`, the system's loop devices, `losetup`, of `util-linux`, and, to apply the log of an
NTFS, `ntfsrecover` and `ntfsfix`, of `ntfs-3g`. What [`holding`](change-the-disks.md#set-up-the-server) allows is for each part that is
open.

What a system that is [asleep](see-the-disks.md#filesystems) hadn't written to its disk yet can't be read.

## When the files aren't opened

`files` gives a `NotAnswered`. Where that is `Refused`, its `Why` can be any that a [change is refused
for](change-the-disks.md#when-a-change-is-refused). These mean something of their own here:

| `Why` | What it means | What to do |
| --- | --- | --- |
| `NoFiles` | The part is empty or encrypted, belongs to a RAID or LVM, or has nothing that the library can open. | |
| `Spread` | The filesystem is on other disks too, as a Btrfs can be, or an ext4 that keeps its log elsewhere. To open it would write to those. An XFS that keeps its log elsewhere is refused by the system, as `Tool`. | |
| `InUse` | It is mounted on the server, at the path that `Use::Mounted` has, or something else has it, such as another client that has the files open. | Read the files at that path, or wait. |
| `NoPart` | The disk has no such part, or `None` was given for a disk that has parts. | |
| `Changed` | The disk isn't there, or is no longer divided as the person saw. | List the disks again. |
| `Busy` | A change to the disk is under way, or one to this part was cut off. | Wait for that change, or [finish or reverse it](change-the-disks.md#go-on-after-a-change-was-cut-off). |
| `Missing` | The server's system has no module for the filesystem, or no `losetup`. | Install it on the server. |
| `TooMuch` | The log needs more memory than [`holding`](change-the-disks.md#set-up-the-server) allows. | Allow more. |
| `Tool` | The server's system doesn't open the filesystem, as where that is damaged, or has no `/dev/fuse` or loop device, and what it said. | |
| `Disk` | The disk couldn't be read, and where. | |
| `Stopped` | The server is to restart. | |
