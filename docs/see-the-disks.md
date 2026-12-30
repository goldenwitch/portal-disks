<!-- SPDX-License-Identifier: BUSL-1.1 -->
# See the disks

A person sees which disks another computer has, how they are divided, what is on them and what has them in use. This
says how an application gives them that, and what the library does on each computer. [The
vocabulary](../design/vocabulary.md) defines the words.

The server runs Linux, and the program has to be root there. The client can run Windows or Linux. A server's program
is built and runs on Windows too, where a listing fails and says that it needs Linux, and no disk can be changed.
Nothing is written to a disk.

## Set up

The two applications talk in a [Portal
Contracts](https://github.com/goldenwitch/portal-contracts/blob/main/docs/quick-start.md) contract of their own, and
Portal Disks' conversations are part of it:

1. The application depends on `portal-disks`, by `portal-disks = { git =
   "https://github.com/goldenwitch/portal-disks", branch = "main" }`, and on `contracts-behaviors` and
   `contracts-build` from the same source as `portal-disks` does.
2. Its contract includes Portal Disks', as `include disks <client> client`, where `<client>` is the side of its own
   that the person is at. Its build says where that comes from, with `.include("disks", "::portal_disks::disks")`.
3. It passes `server.bindings()` on the one side, and `Client::bindings(None)` on the other, with its own bindings. In
   place of `None` it gives a journal, if it [changes disks](change-the-disks.md) and keeps the journal there. What
   running the client's returns has a field to make the `Client` from.

[Portal Contracts says more of
this](https://github.com/goldenwitch/portal-contracts/blob/main/docs/bindings.md#an-included-contract).

## On the server

```rust
use portal_disks::{Server, ServerBindings};

/// One server is for every session.
fn serve(server: &Server) -> ServerBindings {
    server.bindings()
}

let server = Server::new();
let bindings = serve(&server);
```

## On the client

```rust
use contracts_behaviors::Session;
use portal_disks::{Client, Disk, Has, Holds, NotListed, Space};

async fn show<S: Session>(client: &Client<S>) -> Result<(), NotListed> {
    let mut listing = client.list().await?;
    while let Some(disk) = listing.next().await? {
        println!("{} {}, serial {}, {} bytes", disk.name, disk.model, disk.serial, disk.length);
        show_what_it_has(&disk);
    }
    Ok(())
}

fn show_what_it_has(disk: &Disk) {
    match &disk.has {
        Has::Parts(_, spaces) => {
            for space in spaces {
                match space {
                    Space::Part(part) => {
                        println!("  {} {}: {}", part.number, part.name, called(&part.holds));
                        for used in &part.uses {
                            println!("    in use: {used:?}");
                        }
                    }
                    Space::Free { length, .. } => println!("  {length} bytes free"),
                }
            }
        }
        Has::Missized(sector) => println!("  divided for sectors of {sector} bytes"),
        Has::Whole(holds) => println!("  {}", called(holds)),
    }
}

fn called(holds: &Holds) -> String {
    match holds {
        Holds::Filesystem { kind, name, asleep: Some(true), .. } => format!("{kind} {name}, with a system asleep"),
        Holds::Filesystem { kind, name, .. } => format!("{kind} {name}"),
        Holds::Swap { asleep: true } => "a Linux that is asleep".to_owned(),
        Holds::Swap { asleep: false } => "swap".to_owned(),
        Holds::Encrypted(kind) => format!("encrypted with {kind}"),
        Holds::Member(kind) => format!("part of a {kind}"),
        Holds::CutOff(change) => format!("cut off by change {change}"),
        Holds::Empty => "empty".to_owned(),
        Holds::Unknown => "something unknown".to_owned(),
        Holds::Unread(why) => format!("couldn't be read: {why}"),
    }
}
```

- **`next` gives each disk as soon as the server has read it,** in no order. The server reads them all at once, so one
  that is slow holds up no other. `whole` waits for all of them, and gives them in the order of their names.
- **A listing isn't kept up to date.** The application asks again to see what has changed.
- **One listing goes on at a time** in one session. The next waits until that one has ended or is dropped.

## What is listed

- **Every disk that has a device of its own.** What is built on others, such as a RAID that runs, isn't one. Nor is an
  empty card reader, or a file that is used as a disk.
- **`name` is what the server's system calls it now,** and can be another after a restart. A person knows a disk by
  its model and serial, which are often printed on it, and by its size.
- **Free space** is in whole MiB. The first and the last MiB of a disk aren't counted, since the table is there.
- **An etag** is the same as long as the disk is divided in the same way, with the same filesystems. Files that
  change, and what uses the disk, make no difference to it. It can't tell one thing that the library doesn't know from
  another.

What a disk or a part `holds` is told by the marks that each kind of thing has:

| | |
| --- | --- |
| `Filesystem` | `ntfs`, `fat`, `exfat`, `ext2`, `ext3`, `ext4`, `xfs`, `btrfs`, `iso9660` or `vmfs`. Its name isn't told for NTFS and exFAT. How much is used is told for ext that isn't mounted and was closed properly, and for Btrfs that is on one disk. `asleep` says whether a Windows left its memory there, to go on from. It is none where the server can't tell: of NTFS without `ntfs-3g.probe` or `/dev/fuse`, of Btrfs and XFS, and of ext that wasn't closed properly, which a Linux that sleeps in a file can have in use. |
| `Swap` | Linux's. `asleep` says that a Linux left its memory there, to go on from. |
| `Encrypted` | `luks` or `bitlocker`. |
| `Member` | Part of a `raid`, of Linux's own kind, or of an `lvm`. Where the whole disk also has the mark of one, or of an encryption, the disk's `also` says so beside its parts. An old mark can be left from before the disk was divided, so a person has to decide which counts. |
| `CutOff` | A change to it was cut off, which has this name. |
| `Empty` | The first two MiB of it and the last are zeros. What is between isn't looked at. |
| `Unknown` | There is something, of no kind that the library knows. |
| `Unread` | It couldn't be read, and why. The server waits 20 seconds for a disk. |

`Missized` says that the disk has a table for sectors of another size, as when it was moved out of a USB case. The
server's system finds no parts on it.

What has a disk or a part in use is one of these, up to 16 for each:

| | |
| --- | --- |
| `Mounted` | At this path. |
| `Swap` | As swap. |
| `Under` | Another device is built on it, such as an opened encryption. |
| `Open` | This program has it open. |
| `Held` | Something that the server can't name, such as a filesystem that is mounted for another container alone. |

What the server's own program has open isn't told, as the library can't tell it from what it opened itself.

`protected` says why the server's application lets no one change a disk or a part.

`holds.is_asleep()` is true of a part that a system is asleep on. No change is made to the rest of that disk until the
person has started that system, or agreed to discard its sleep by `Change::Discard`.

## When there is no list

`list`, `next` and `whole` say why:

| | |
| --- | --- |
| `Unlisted` | The server can't tell which disks it has, and says why. |
| `Lost` | The session ended. |
| `Fault` | The server's library sent something that this one doesn't take. |

A connection that is lost for a while ends nothing: the listing goes on when Portal has it back.
