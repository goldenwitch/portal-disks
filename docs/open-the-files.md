<!-- SPDX-License-Identifier: BUSL-1.1 -->
# Open the files

Your application lets a person read the files of a part of another computer's disk, such as to copy them off a computer
that no longer starts. It can [list the disks](see-the-disks.md) already.

**Nothing on the disk changes,** not even where its computer lost its power and the filesystem's log has still to be
applied. An ordinary mount writes that log to the disk, also one that is read-only. Here the log is applied in the
server's memory, so the newest files are there and the disk is as it was.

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
  once the server's application calls `server.close()` for a restart. A program that has a file open then can't read on.
  `files.closed()` returns when the server closed them.
- **One part is open at a time** in a session. The next waits until `files` is dropped.
- **The part can't be changed meanwhile.** Who asks for that is told that it is `InUse`. Other parts of the disk can be.
- **Give `None` for the number** where the disk has a filesystem and no parts, which the listing has as `Has::Whole`.
- **The files can only be read.** Nothing there can be run, and nothing there stands for a device. The folder is root's
  alone.

## What can be opened

The server's system has to know the filesystem. The library asks it for these, as its modules are called:

| `kind` | Module |
| --- | --- |
| `ext2`, `ext3`, `ext4` | `ext4` |
| `ntfs` | `ntfs3` |
| `exfat` | `exfat` |
| `fat` | `vfat`, and `nls_iso8859-1` |
| `xfs` | `xfs` |
| `btrfs` | `btrfs`. Each subvolume is a folder. |
| `iso9660` | `isofs` |

The server also needs `/dev/fuse`, the system's loop devices, and `losetup`, of `util-linux`.

What a system that is [asleep](see-the-disks.md#filesystems) hadn't written to its disk yet can't be read.

## When the files aren't opened

`files` gives a `NotAnswered`. Where that is `Refused`, its `Why` says:

| `Why` | What it means | What to do |
| --- | --- | --- |
| `NoFiles` | The part is empty or encrypted, belongs to a RAID or LVM, or has nothing that the library can open. | |
| `InUse` | It is mounted on the server already, at the path that `Use::Mounted` has, or something else has it. | Read the files at that path. |
| `Changed` | The disk isn't there, or is no longer divided as the person saw. | List the disks again. |
| `Busy` | A change to the disk is under way, or one to this part was cut off. | Wait for that change, or [finish or reverse it](change-the-disks.md#go-on-after-a-change-was-cut-off). |
| `Missing` | The server's system has no module for the filesystem, or no `losetup`. | Install it on the server. |
| `TooMuch` | The log needs more memory than [`holding`](change-the-disks.md#set-up-the-server) allows. | Allow more. |
| `Tool` | The server's system doesn't open the filesystem, as where that is damaged, and what it said. | |
| `Disk` | The disk failed, and where. | |
| `Stopped` | The server is to restart. | |
