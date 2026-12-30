<!-- SPDX-License-Identifier: BUSL-1.1 -->
# Change the disks

A person makes, deletes, resizes and formats parts of another computer's disks, and writes disk images to them. This
says how an application gives them that, after [it has listed the disks](see-the-disks.md). [How it
works](../design/how-it-works.md) says what the library does meanwhile, and [the vocabulary](../design/vocabulary.md)
defines the words.

## Set up the server

The program is root on Linux, and the system has these. The library runs them, and says which one it misses:

- `/dev/fuse`, and `partx` and `blockdev` of `util-linux`
- for ext4: `mke2fs`, `resize2fs`, `e2fsck` and `dumpe2fs`, of `e2fsprogs`
- for NTFS: `mkntfs`, `ntfsresize`, `ntfsinfo`, `ntfscat`, `ntfsrecover` and `ntfs-3g.probe`, of `ntfs-3g`
- for FAT: `mkfs.fat`, of `dosfstools`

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

- **`protecting`** gives the application's own reasons. It is asked about the disk, and then about the part that a
  change is to. A change to a whole disk asks about every part.
- **`holding`** is how much memory a change can take, 512 MiB if it isn't said. A resize that needs more isn't done,
  and says `TooMuch`.
- **No change is made without a journal.** `FolderJournal` refuses a folder that is in memory, as those of a live
  system are.

A server that has nowhere to keep it uses one at the client, for as long as their session lasts. The client passes it
with its bindings:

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

A folder is for one server. Two servers' changes in one would be taken for those of the other.

- **When that session ends,** a change that is under way waits before the next thing that it has to tell the journal.
  It goes on once a journal that has its records so far is attached, as in the next session with the same client.
- **`attach` takes the place of the journal before,** so with several clients the application chooses whose it
  attaches.
- **`detach`** leaves the server with none, where the application wants no change to begin until it attaches one.

## Make a change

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

- **The person agrees to the disk that they saw.** `target` has its etag. If the disk is another by then, the outcome
  is `NotDone(Changed)`, and the application lists it again.
- **`allows`** says at once what the listing shows to be in the way, and **`erased_by`** which parts a change erases.
  The server checks all of it again, and more.
- **Places and lengths** are in bytes. A part starts at a whole MiB, and its length is rounded down to one.
- **`NotDone(Unclosed)`** is for an ext4 filesystem that wasn't closed properly. Once the person agrees, the
  application asks for `Change::Mend`, and then for the resize again.
- **`NotDone(Asleep)`** says that a system is asleep on another part of the disk, and `NotDone(Unsure)` that a Windows
  can be, which the server can't tell. A sleep can be discarded beside another one, so of two each can.
- **`NotKnown`** says that the journal can't be read, or that the server itself failed. The application asks again by
  the same name once it can.
- **A name is one change's.** Asked for again by its name, a change isn't made twice. Another change by the same name
  is refused, as `OtherChange`.
- **An outcome stays in the journal** until the application forgets it. Until then `follow` gives it again.
- **Dropping a `Changing` doesn't stop the change.** `stop` does, unless it is in its last step.
- **Three changes can be followed at once** in one session, and one disk image given. `make`, `finish`, `reverse`,
  `follow` and `feed` wait until there is room, which there is once one is over or its `Changing` is dropped.
- **`stop` never waits for a change.** It knows only those that the server has begun. A `make` that still waits for
  room is taken back by dropping its future.
- **An application's community has room for 8 streams of each side's** for Portal Disks, besides its own and those of
  other libraries, and for what each side can send in them. `contracts_portal::session` gives the settings that the
  application's whole contract needs.

## Write a disk image

The application gives the bytes, from wherever it has them, such as a download that it has no room to keep:

```rust
use contracts_behaviors::Session;
use portal_disks::{Changing, NotAnswered, Outcome, Said};

async fn write<S: Session>(
    mut changing: Changing<S>,
    mut next_bytes: impl AsyncFnMut() -> Option<Vec<u8>>,
) -> Result<Outcome, NotAnswered> {
    loop {
        match changing.next().await? {
            Said::Wants => {
                // It waits until there is room for it. If the change was over by then, what comes next says so.
                let Ok(mut feeding) = changing.feed().await else { continue };
                // From the first byte on, also where some of it is there already. Meanwhile the change says how far it is.
                while let Some(bytes) = next_bytes().await {
                    if feeding.give(&bytes).await.is_err() {
                        break;
                    }
                }
                // If more was to come and can't be had, the application drops `feeding` in place of this.
                let _ = feeding.end().await;
            }
            Said::Far { .. } => {}
            Said::Over(outcome) => return Ok(outcome),
        }
    }
}
```

- **Its length** is in `Change::Image` if it is known. One that turns out to be another is cut off, as `OtherImage`.
- **Nothing is erased** until the first 16 MiB have come, or all of a shorter one.
- **`Wants` comes once,** and only the first to call `feed` gives the disk image. Where another client gives it, `end`
  fails, and the change says what came of it. An application that shows how far it is gives the bytes in a task of its
  own, and calls `next` meanwhile.
- **Nothing is wiped.** Most of what a change erases stays on the disk until something else is written there, and a
  tool can recover it.
- **`format: None`** empties a part, and puts no filesystem on it. For a whole disk, it is the only one: that gives
  the disk an empty table, and a filesystem goes on a part.
- **To try it,** a virtual machine has disks that no one misses. The library sees and changes the same disks wherever
  it runs, and has no way to try a change without making it.
- **[`examples/bench.rs`](../examples/bench.rs)** has both sides in one program, which lists and changes the disks of
  the computer that it runs on.

## Go on after a change was cut off

```rust
use contracts_behaviors::Session;
use portal_disks::{Change, Client, Is, NotAnswered};

async fn go_on<S: Session>(client: &Client<S>, finish: bool) -> Result<(), NotAnswered> {
    for known in client.changes().await? {
        match known.is {
            // This wants the disk image, and is finished as one is written.
            Is::CutOff(_) if matches!(known.change, Change::Image { .. }) => {}
            Is::CutOff(cut) => {
                println!("{} was cut off: {}", known.target.serial(), cut.why);
                let mut changing = if finish {
                    client.finish(known.name).await?
                } else if cut.reversible {
                    client.reverse(known.name).await?
                } else {
                    // The disk stays as it is, half changed, until the person decides.
                    println!("It can only be finished.");
                    continue;
                };
                println!("{:?}", changing.outcome().await?);
            }
            Is::Over => println!("{:?}", client.follow(known.name).await?.outcome().await?),
            Is::UnderWay => {}
        }
    }
    Ok(())
}
```

- **A disk with a change that was cut off** isn't changed otherwise until that is finished, reversed or forgotten.
- **A disk image is given from its start again,** by the same `write`. What the disk has of it already is compared
  with it, by the SHA-256 of each 16 MiB, and isn't sent. If it is another one, `give` or `end` says `OtherImage`,
  nothing is written, and the change stays cut off. An application that kept no copy has to download it again.
- **Whether a disk image is any good** isn't known to the library. The application checks it against what its
  publisher says of it, before it asks for the change.
- **One that is reversed** has the outcome `NotDone(Stopped)`: the disk has what it had.

## Restart the server

The server's application shows what `server.under_way()` gives, and asks. Then it calls `server.close()`, which stops
what can be stopped and returns once nothing is under way. `server.open()` takes changes again, if the computer didn't
restart.
