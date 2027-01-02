<!-- SPDX-License-Identifier: BUSL-1.1 -->
# See the disks

Your application shows a person which disks another computer has, how they are divided, what is on them, and what has
them in use. The computer that has the disks is the **server**, and the one that the person is at is the **client**. A
**part** is a partition. [The vocabulary](../design/vocabulary.md) has the other words.

1. [Set up](#set-up) both sides: make Portal Disks' conversations part of your application's own.
2. [On the server](#on-the-server), run the bindings of a `Server`.
3. [On the client](#on-the-client), ask for the listing, and show each disk as it comes.

A listing writes nothing to a disk.

## Set up

The two applications talk in a [Portal
Contracts](https://github.com/goldenwitch/portal-contracts/blob/main/docs/quick-start.md) contract of their own, which
[includes](https://github.com/goldenwitch/portal-contracts/blob/main/docs/bindings.md#an-included-contract) that of
Portal Disks:

1. Depend on `portal-disks`, by `portal-disks = { git = "https://github.com/goldenwitch/portal-disks", branch = "main"
   }`, and on `contracts-behaviors` and `contracts-build` from the same source as `portal-disks` does.
2. In your contract, write `include disks <client> client`, where `<client>` is the side of your own that the person
   is at. A contract with an `include` also needs a conversation of its own, which names both its sides. In your build
   script, add `.include("disks", "::portal_disks::disks")`.
3. In the field `disks` of your own bindings, put `server.bindings()` on the server, and `Client::bindings(None)` on
   the client. `None` becomes a journal if the client [keeps one for the
   server](change-the-disks.md#keep-the-journal-on-the-client).
4. Running the bindings gives a `running`. On the client, make the client from it, by
   `Client::new(running.disks.clone())`. On the server, `running.disks.clone()` is the `ServerKinds` that a journal at
   the client needs. Have your functions return these, as the type of `running` itself is long to write. To drop
   `running` ends nothing.
5. Mint your application's community with the settings that `contracts_portal::session` gives for your whole contract.
   They have the streams, up to 8 on each side for Portal Disks, and the room in the session's window that it needs.

The server's program runs as root. For the whole of a listing it also needs `blockdev`, of `util-linux`, without which
the listing can show what the system read of a disk earlier, and `/dev/fuse` and `ntfs-3g.probe`, of `ntfs-3g`, to see
whether a Windows is asleep.

## On the server

```rust
let server = portal_disks::Server::new();
// For each session. One server is for all of them.
let bindings = server.bindings();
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

- **`next` gives each disk as soon as the server has read it,** in no order, so a slow disk holds up no other. `whole`
  waits for all of them, and gives them in the order of their names.
- **A listing is of one moment.** Ask again to see what has changed.
- **One listing goes on at a time** in a session. The next waits until that one has ended or is dropped.

## What is listed

- **Every disk that has a device of its own.** A RAID that runs, an empty card reader and a file that is used as a
  disk aren't listed.
- **Show the model, the serial and the size,** which are how a person knows a disk. The server changes neither of two
  disks that have all three the same. `name` is what the server's system calls the disk now, and can be another disk's
  after a restart.
- **Free space** is in whole MiB, without the first and the last MiB of the disk, where the table is.
- **The etag** stays the same while the disk is divided in the same way, with the same filesystems. The etag doesn't
  tell of files that change, or of one unknown thing in place of another.

### What a disk or a part holds

| `Holds` | What was found |
| --- | --- |
| `Filesystem` | One of [these](#filesystems). |
| `Swap` | Linux's swap. `asleep` says that a Linux left its memory there. |
| `Encrypted` | `luks` or `bitlocker`. |
| `Member` | One disk or part of a `raid`, of Linux's own kind, or of an `lvm`. |
| `CutOff` | What a change left half done, by the change's name. Not every change leaves this mark: [`client.changes()`](change-the-disks.md#go-on-after-a-change-was-cut-off) has them all. |
| `Empty` | Only zeros in the first two MiB and in the last one. There can be data in between, which isn't looked at. |
| `Unknown` | Something of no kind that the library knows. |
| `Unread` | Nothing: reading failed, as the text says, or took more than 20 seconds. |

- **A disk that has parts can have `also`:** the mark of an encryption, a RAID or LVM on the disk as a whole. The mark
  can be left from before the disk was divided, so a person has to decide which of the two counts.
- **`Has::Missized`** is a disk whose table was made for sectors of another size, as when the disk was moved out of a
  USB case. The server's system finds no parts on that disk.
- **`protected`** says why the server's application lets no one change the disk or the part.

### Filesystems

| `kind` | `name` | `used` | `asleep` |
| --- | --- | --- | --- |
| `ntfs` | | | ✓, with `/dev/fuse` and `ntfs-3g.probe`, if they tell within 5 seconds |
| `ext2`, `ext3`, `ext4` | ✓ | unless its log has to be applied. Of an ext2, the count can be old. | `Some(false)` if it was closed properly |
| `btrfs` | ✓ | if it is on one disk | |
| `xfs` | ✓ | | |
| `fat`, `iso9660` | ✓ | | `Some(false)` |
| `exfat`, `vmfs` | | | `Some(false)` |

An empty cell is an empty `name`, or `None`: the server can't tell.

**A system that is asleep** left its memory on the disk, to go on from there. Windows often does so at an ordinary
shutdown. When the system wakes, it writes over what was changed meanwhile, so:

- **`holds.is_asleep()` is true** of a part that has a Windows or a Linux asleep on it. That [stands in the way of
  changes](change-the-disks.md#when-a-change-is-refused) to the rest of that disk.
- **`asleep` is `None`** where a system can be asleep and the server can't tell, such as a Linux that sleeps in a
  file. Nor can the server see one in what is `Encrypted` or a `Member`. Ask the person before they change such a
  disk.

### What has a disk or a part in use

`uses` has up to 16 for each, such as `Mounted`, with the path. `Held` is something that the server can't name, such
as a filesystem that is mounted for another container alone. What the server's own program has open isn't listed.

## When there is no list

`list`, `next` and `whole` say why, as `NotListed`. It is `Unlisted` where the server can't tell which disks it has,
as one without Linux can't. The disks that `next` gave before are good. A connection that is lost for a while ends
nothing: the listing goes on when Portal has it back.
