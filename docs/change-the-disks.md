<!-- SPDX-License-Identifier: BUSL-1.1 -->
# Change the disks

Your application lets a person make, delete, resize and format the parts of another computer's disks, and write disk
images to them. It can [list the disks](see-the-disks.md) already.

1. The server's application [attaches a journal](#set-up-the-server), the record by which a change that was cut off is
   finished or reversed.
2. The person chooses [a change that the disk allows](#what-can-be-changed), and agrees to what it erases.
3. The client's application [asks for the change](#make-a-change) by a name that it keeps, and follows the change to
   its [outcome](#what-becomes-of-a-change).
4. If the change was cut off, the person has it [finished or reversed](#go-on-after-a-change-was-cut-off).

[How it works](../design/how-it-works.md) says what the library does meanwhile.

## What can be changed

| `Change` | GPT | MBR | No table, or `Missized` | Once it is cut off |
| --- | --- | --- | --- | --- |
| `Make` | in free space | | on an `Empty` disk, which gets a GPT | finish or reverse |
| `Delete`, `Resize` | ✓ | | | finish or reverse |
| `Mend`, `Discard` | ✓ | ✓ | | finish or reverse |
| `Format` a part | ✓ | ✓ | | finish |
| `Image` to a part | ✓ | ✓ | | finish |
| `Format` the disk, which gives it an empty GPT | ✓ | ✓ | ✓ | finish or reverse |
| `Image` to the disk | ✓ | ✓ | ✓ | finish |

What is on a part matters to these. Each cell has the tools that the server runs for it, and an empty one is refused:

| On the part | `Make` or `Format` as this | `Resize` | `Mend` | `Discard`, if asleep |
| --- | --- | --- | --- | --- |
| NTFS | `mkntfs` | `ntfs-3g.probe`, `ntfsresize`, `ntfscat` | | `ntfs-3g.probe`, `ntfsrecover`, `ntfsinfo`, `ntfsresize` |
| ext4 | `mke2fs` | `dumpe2fs`, `resize2fs`, `e2fsck` | `e2fsck` | |
| ext2, ext3 | | `dumpe2fs`, `resize2fs`, `e2fsck` | `e2fsck` | |
| FAT | `mkfs.fat` | | | |
| Linux's swap | | | | needs no tool |
| Anything else | | | | |

Whatever is on a part, `Delete`, `Format` and `Image` can erase it.

### When a change is refused

`disk.allows(&change)` says at once what the listing shows to be in the way, and the server checks more. The reason is
a `Why`, in `NotDone` if the disk has what it had, and otherwise in `CutOff`:

| `Why` | What it means | What to do |
| --- | --- | --- |
| `Protected` | The server's application protects it, and says why. It comes before the other reasons. | Leave it be. |
| `InUse` | Something has the part in use, such as a client that has its [files](open-the-files.md) open, as `Held`. One that was cut off goes on only once no files of that disk are open. A program that merely has it open gets two seconds to let go. Or something has the disk as a whole, though a program that merely has the disk open is no obstacle. A change to the whole disk needs all of it free, also of such programs. | Stop that on the server. |
| `Asleep` | A system is asleep on another part, or on the one to be resized. | Start that system, or `Discard` its sleep, also where two are. The whole disk can be erased all the same. |
| `Unsure` | A Windows can be asleep on another part, and the server can't tell. `Discard` is taken all the same. | Install what the server lacks [to look](#set-up-the-server). |
| `Changed` | The disk isn't there, or is no longer divided as the person saw, or has other filesystems. | List the disks again, and ask the person again. |
| `Busy` | Another change to the disk is under way, or was cut off. | Wait for that change, or [finish, reverse or forget it](#go-on-after-a-change-was-cut-off). |
| `Twins` | Another disk has the same model, serial and size. | Take one out, or give a virtual disk a serial. |
| `OnlyWhole` | The disk as a whole has the mark that `also` says, or it has no table and isn't `Empty`. | Erase the whole disk. |
| `OddTable` | Something in the table would be lost, or the part lies over the table or another part. | Erase the whole disk. |
| `ReadOnly` | The disk can't be written to. | Look for a switch on the disk. |
| `Unclosed` | An ext filesystem that is to be resized wasn't closed properly. | Ask whether a Linux can be asleep that uses it, as `Mend` would then damage it. If not, `Mend` it first. |
| `Unchecked` | Windows has to check its filesystem first. | Start Windows once. |
| `TooMuch` | The change needs more memory than `holding` allows. | Resize in several goes, with a start of Windows between them if it is NTFS. |
| `Missized` | The disk image is for a disk with sectors of another size. | Get one for this size, which is `disk.sector`. |
| `OtherImage` | The disk image is longer or shorter than its `length`, or isn't the one that was begun. | Give the right one. |
| `Disturbed` | Something else wrote there after the change was cut off. | Forget the change. What was half changed can often only be erased. |

## Set up the server

The server's program runs as root. Install these on the server:

| For | |
| --- | --- |
| Every change | `blockdev` and `partx`, of `util-linux` |
| Every change that runs a tool of the table above | `/dev/fuse` |
| ext2 to ext4 | `e2fsprogs` |
| NTFS, and any change but `Discard` to a disk that has an NTFS part and keeps it | `ntfs-3g`, and `/dev/fuse` |
| FAT | `dosfstools` |

Where a filesystem's tool or `/dev/fuse` is missing, a change that needs it is refused, and no part is erased.
Without `partx`, a change to the table is `Done` with `restart: true`, as the server's system still has the old parts.

```rust
use portal_disks::{FolderJournal, Server};

fn server() -> std::io::Result<Server> {
    let server = Server::new()
        .protecting(|disk, part| {
            let runs_from_it = disk.serial == "4C530001" && part.is_none();
            runs_from_it.then(|| "this computer runs from it".to_owned())
        })
        .holding(256 << 20);
    server.attach(FolderJournal::at("/var/lib/my-application/disks")?);
    Ok(server)
}
```

- **`protecting`** gives your application's own reasons to refuse. The closure is asked about each disk, with `None`,
  and about each part. A protected part keeps the whole disk from being erased. Without `protecting`, a person can
  change even the disk that the server runs from, wherever that isn't in use.
- **`holding`** is how much memory a change can take, 512 MiB if you don't say.
- **Call `attach` last,** since `protecting` and `holding` each return a server without a journal. No change begins
  without one.
- **`FolderJournal`** refuses a folder that is in memory, as those of a live system are, and the server changes no
  disk that has the folder. **Give each server a folder of its own:** a server takes every change in the folder for
  one of its own disks'.

### Keep the journal on the client

A server that has nowhere to keep the journal uses one at the client, for as long as their session lasts:

```rust
use std::sync::Arc;

use contracts_behaviors::Session;
use portal_disks::{Client, ClientBindings, ClientJournal, FolderJournal, Server, ServerKinds};

/// On the client.
fn bindings<S: Session>() -> std::io::Result<ClientBindings> {
    let journal = FolderJournal::at("journals/computer-7")?;
    Ok(Client::<S>::bindings(Some(Arc::new(journal))))
}

/// On the server, each time that a session has begun. `kinds` comes from running its bindings.
fn joined<S: Session>(server: &Server, kinds: ServerKinds<S>) {
    server.attach(ClientJournal::new(kinds));
}
```

- **When the session ends,** a change that is under way waits before the next thing that it has to tell the journal.
  It goes on once you attach a journal that has its records so far, such as that of the next session with the same
  client.
- **A server has one journal at a time.** `attach` takes the place of the one before, so with several clients you
  choose whose. After `detach` there is none, and no change begins.

## Make a change

Before the person agrees, tell them:

- **What the change erases,** by `disk.erased_by(&change)`. To erase one disk of a RAID or LVM can take with it what
  is on the others.
- **That a system is asleep,** if the listing shows one on any disk, or that one can be, where [`asleep` is
  `None`](see-the-disks.md#filesystems) or a part is `Encrypted` or a `Member`. When that system wakes, it can damage
  what was changed meanwhile, also on another disk that it had in use.
- **What `Discard` loses:** unsaved work in the system that is asleep, and possibly files that were saved shortly
  before. To start that system is safer.
- **What an `Empty` disk can still have.** Only its start and its end were looked at. `Make` can write over data in
  between, and `erased_by` doesn't say so.
- **That nothing is wiped,** if they are giving the disk away. Most of what a change erases stays on the disk until
  something else is written there, and a tool can recover it.

```rust
use contracts_behaviors::Session;
use portal_disks::{Change, Client, Disk, Format, Name, NotAnswered, Outcome, Said};

/// Makes a part `length` bytes long, or as near to that as it can be.
async fn resize<S: Session>(
    client: &Client<S>,
    disk: &Disk,
    number: u64,
    length: u64,
) -> Result<(), NotAnswered> {
    let target = disk.target();
    // At its least, the filesystem would have no room left for more files.
    let (least, most) = client.range(&target, number).await?;
    let change = Change::Resize { number, length: length.clamp(least, most) };
    if let Err(why) = disk.allows(&change) {
        println!("It can't be done: {why}");
        return Ok(());
    }
    // The application keeps the name before it asks, so that it can ask for the change after it was started again.
    let name = Name::new();
    let mut changing = client.make(name, &target, &change).await?;
    loop {
        match changing.next().await? {
            Said::Far { done, of } => println!("{done} of {of:?} bytes"),
            Said::Wants => {}
            Said::Over(Outcome::Done { windows_checks, .. }) => {
                println!("Done.");
                if windows_checks {
                    println!("Start Windows once before you change its size again.");
                }
                return client.forget(name).await;
            }
            Said::Over(Outcome::NotKnown(why)) => {
                println!("It isn't known what came of it: {why}");
                return Ok(());
            }
            Said::Over(Outcome::NotDone(why)) => {
                println!("Nothing was changed: {why}");
                return client.forget(name).await;
            }
            Said::Over(Outcome::CutOff(cut)) => {
                println!("It was cut off: {}", cut.why);
                return Ok(());
            }
        }
    }
}

fn a_new_part(start: u64, length: u64) -> Change {
    Change::Make { start, length, format: Some(Format::Ext4), name: "Linux".to_owned() }
}
```

- **Keep the name until you forget the change.** By the same name, `make` never makes a change twice: it gives the
  outcome that there was. To try again after `NotDone` takes a new name.
- **`range`** has the server read the filesystem, which can take minutes. `NotAnswered::Refused` has [what is in the
  way](#when-a-change-is-refused).
- **Places and lengths** are in bytes. A new part starts at a whole MiB, and lengths are rounded down to one. The name
  of a part has at most 36 UTF-16 units.
- **`format: None`** leaves a part empty. It is the only one for a whole disk: a filesystem goes on a part.

## What becomes of a change

These are the states that your application sees. A change ends early when it is refused or stopped, or when a disk,
the power or the server's program fails:

```mermaid
%%{init: {"flowchart": {"nodeSpacing": 60, "rankSpacing": 60}}}%%
flowchart LR
    start(( )) -- make --> UnderWay([UnderWay])
    UnderWay -- "all of it is there" --> Done([Done])
    UnderWay -- "ended early,<br/>or reversed" --> NotDone([NotDone])
    UnderWay -- "ended part-way, or<br/>finish was refused" --> CutOff([CutOff])
    CutOff -- "finish, or reverse" --> UnderWay
    UnderWay -- "no journal,<br/>or a fault" --> NotKnown([NotKnown])
    NotKnown -- "follow" --> UnderWay
    NotKnown -- "follow: NoChange" --> gone
    Done -- forget --> gone((( )))
    NotDone -- forget --> gone
    CutOff -- forget --> gone
```

| State | The disk has | What to do |
| --- | --- | --- |
| `UnderWay` | what it had, or some of each | Call `next` on the `Changing`. `client.stop(name)` only asks the change to stop, and `next` says what came of it. A last step is finished all the same. That takes seconds, but minutes or more for a disk image, which is read back whole after `end`. |
| `Done` | what you asked for | List the disks again. With `windows_checks`, Windows has to start once before that part is resized again. With `restart`, the server's system sees the old parts until it restarts. Then forget the change. |
| `NotDone` | what it had | Show why, and forget the change. |
| `CutOff` | what it had, what you asked for, or some of each | Have the person [finish, reverse or forget it](#go-on-after-a-change-was-cut-off). |
| `NotKnown` | any of these | **Don't forget the change:** it can be half made, and the journal has the way back. Once the server has that journal again, call `follow` with the name. `NoChange` then says that nothing was begun. |

`client.changes()` gives `Is::Over` for both `Done` and `NotDone`, and `follow` then gives the outcome. [What becomes
of a change](../design/changes.md) charts the same from inside.

- **When the session ends,** calls say `NotAnswered::Lost`. A disk image that the session was giving stops, and any
  other change goes on. Call `follow` with the name in the next session.
- **When a `Changing` is dropped,** the change goes on, and you can `follow` it again.
- **A session follows two changes at once,** and gives one disk image. `make`, `finish`, `reverse`, `follow` and
  `feed` wait for room, which there is once one is over, or its `Changing` and `Feeding` are dropped.
- **`stop` doesn't wait for that room,** and knows only the changes that the server has begun. To take back a `make`
  that still waits, drop its future.

## Write a disk image

Make a `Change::Image`. `mark` is what you know the disk image by, such as the etag of a download, in at most 256
bytes:

```rust
use portal_disks::Change;

let mark = b"33a64df5".to_vec();
let to_part_2 = Change::Image { number: Some(2), length: Some(4 << 30), mark: mark.clone() };
// Its length isn't known.
let to_the_whole_disk = Change::Image { number: None, length: None, mark };
```

Pass its `Changing` to a function such as this. The bytes can come from anywhere, such as a download that you have no
room to keep:

```rust
use std::io;

use contracts_behaviors::Session;
use portal_disks::{Changing, NotAnswered, Outcome, Said};

/// `next_bytes` gives none at the end of the disk image, and an error if the rest can't be had.
async fn write<S: Session>(
    mut changing: Changing<S>,
    mut next_bytes: impl AsyncFnMut() -> io::Result<Option<Vec<u8>>>,
) -> Result<Outcome, NotAnswered> {
    loop {
        match changing.next().await? {
            Said::Wants => {
                // It waits until there is room for it. If the change was over by then, what comes next says so.
                let Ok(mut feeding) = changing.feed().await else { continue };
                loop {
                    match next_bytes().await {
                        Ok(Some(bytes)) => {
                            if feeding.give(&bytes).await.is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            let _ = feeding.end().await;
                            break;
                        }
                        // `feeding` is dropped without `end`, and the change is cut off.
                        Err(_) => break,
                    }
                }
            }
            Said::Far { .. } => {}
            Said::Over(outcome) => return Ok(outcome),
        }
    }
}
```

- **Call `end` only when you have given all of the disk image.** The server takes what came before `end` for the
  whole. After a download that failed, a disk image of unknown length would be `Done` with its end missing. Drop the
  `Feeding` instead, and the change can be finished later.
- **Give the `length` if you know it,** which finds a disk image that ends too early.
- **Check the disk image against what its publisher says of it,** before you ask for the change, which erases what the
  disk had. The server checks only that the disk has what you gave.
- **Nothing is erased** until the first 16 MiB have come, or all of a shorter one. What stops before that is
  `NotDone`, and after it `CutOff`.
- **`Wants` comes once,** and only the first to call `feed` gives the disk image.
- **To show how far it is,** give the bytes in a task of its own, and call `next` meanwhile.

## Go on after a change was cut off

Once the journal is attached, `client.changes()` has every change that isn't forgotten, whichever client asked for it.
Show the person which disk and which change each is, and let them choose for each:

| | What it does | When | What can come of it |
| --- | --- | --- | --- |
| `finish` | Brings the change to its end. A disk image is given again. | always | `Done`, or `CutOff` again |
| `reverse` | Puts back what the disk had. | `cut.reversible` is true | `NotDone(Stopped)`. `Done`, if all of the change turns out to be on the disk. `CutOff` again, as `NotReversible` if a part that was made can have been used since. |
| `forget` | Gives the way back up, and **leaves the disk half changed.** | always | That part or disk can often only be erased. |

Until then, keep other programs off that part or disk.

This finishes or reverses each change but a disk image, shows what came of it, and forgets what is over. If several
clients ask for changes, let each forget its own, or another's outcome is gone before its application has shown it:

```rust
use contracts_behaviors::Session;
use portal_disks::{Change, Client, Is, Known, NotAnswered, Outcome};

/// `finish` gives what the person chose for a change: to have it finished, or else reversed.
async fn go_on<S: Session>(
    client: &Client<S>,
    finish: impl Fn(&Known) -> bool,
) -> Result<(), NotAnswered> {
    for known in client.changes().await? {
        let mut changing = match &known.is {
            Is::UnderWay => continue,
            // This wants the disk image, and is finished as one is written.
            Is::CutOff(_) if matches!(known.change, Change::Image { .. }) => continue,
            Is::CutOff(cut) => {
                println!("{} was cut off: {}", known.target.serial(), cut.why);
                if finish(&known) {
                    client.finish(known.name).await?
                } else if cut.reversible {
                    client.reverse(known.name).await?
                } else {
                    // The disk stays as it is, half changed, until the person decides.
                    println!("It can only be finished.");
                    continue;
                }
            }
            Is::Over => client.follow(known.name).await?,
        };
        let outcome = changing.outcome().await?;
        println!("{outcome:?}");
        // The record of any other is still needed.
        if matches!(outcome, Outcome::Done { .. } | Outcome::NotDone(_)) {
            client.forget(known.name).await?;
        }
    }
    Ok(())
}
```

**A disk image is given from its start again,** by the same `write`, on the `Changing` that `finish` gives. Find the
same disk image by the `mark` in `known.change`. What the disk has already is compared and not sent. If it is another
one, `give` or `end` says `OtherImage`, nothing is written, and the change stays cut off. Where the person gives it
up, `cut.most` is how much was written over at most. The last MiB is erased too.

## Restart the server

Before the server's application restarts the computer:

1. Show what `server.under_way()` gives, and ask. A disk image that is being written, or a part that is being
   formatted, can be cut off. Any other is not done, unless it is in its last step.
2. Call `server.close()`, which begins nothing new, closes the [files](open-the-files.md) that clients have open, and
   returns once no change is under way. That can take as long as
   reading a disk image back.
3. Restart the computer. If it doesn't restart after all, `server.open()` takes changes again.

## Test your application

On Linux, a server can have disks that are files, in a folder that stands for the root of a computer:

```rust,ignore-windows
use std::fs::{self, File};
use std::io;
use std::path::Path;

use portal_disks::Server;

/// A computer with one empty disk, of 64 MiB.
fn made_up(root: &Path) -> io::Result<Server> {
    for folder in ["proc/self", "sys/block/sda/device", "dev"] {
        fs::create_dir_all(root.join(folder))?;
    }
    let about = root.join("sys/block/sda");
    // In sectors of 512 bytes, whatever the disk's own are.
    fs::write(about.join("size"), "131072")?;
    fs::write(about.join("device/model"), "Made up")?;
    fs::write(about.join("device/serial"), "S1")?;
    File::create(root.join("dev/sda"))?.set_len(64 << 20)?;
    Ok(Server::at(root))
}
```

The rest is as on a real computer: the disk is listed, and changes to it are made in the file, by the same tools. **What is at
`dev/sda` is written to,** so it mustn't be a real disk, or a link to one.

## Try it

[`examples/bench.rs`](../examples/bench.rs) has both sides in one program. **Run it in a virtual machine:** it changes
the real disks of the computer that it runs on, without asking.
