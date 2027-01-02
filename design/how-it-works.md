<!-- SPDX-License-Identifier: BUSL-1.1 -->
# How Portal Disks works

An application connects two computers with Portal. With this library, a person at one of them sees and changes the
disks of the other. [The journeys](README.md) say what for, and [the walkthroughs](walkthroughs.md) follow a person
through each action, step by step.

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT", "SHOULD", "SHOULD NOT", "RECOMMENDED", "NOT
RECOMMENDED", "MAY", and "OPTIONAL" in this document are to be interpreted as described in BCP 14 ([RFC
2119](https://www.rfc-editor.org/rfc/rfc2119), [RFC 8174](https://www.rfc-editor.org/rfc/rfc8174)) when, and only
when, they appear in all capitals, as shown here. The other words with a meaning of their own are in [the
vocabulary](vocabulary.md).

## Who decides

**The library makes no permanent change to a disk that a person didn't ask for.** It begins, finishes and reverses
nothing by itself, and what was cut off stays as it is until someone chooses. The library can't see the person, so the
client's application has their agreement before it asks for a change, and says before that what the change erases.

## The two computers

- The **server** is the computer that has the disks. It runs Linux, and the library needs root there. On another
  system, the library says to whoever asks for the disks that it needs Linux.
- The **client** is the computer that the person is at. It runs Linux or Windows.
- Several clients can have a session with one server. They see the same disks and the same changes.

## What a listing says

The client asks for the server's disks. The server reads them anew each time, and says of each:

- its model, its serial, its size, and what it is attached by, such as USB or NVMe
- what is on it: a table of parts, a filesystem with no table, nothing, or something unknown. A disk that couldn't be
  read is listed too, with why
- each part: its number, its name, where it starts, its size, and what is on it, with the filesystem's own name and
  how much of it is used, where the server can tell
- each stretch of the disk that is in no part
- what is [in use](vocabulary.md), and by what
- a system that is [asleep](#a-system-that-is-asleep) on it, or that the server can't tell whether one is
- what the server's application [protects](#what-is-refused), and why
- a change to it that was cut off, if its [note](#the-note) or the journal says so
- its **etag**

The server makes the etag from what it lists of the disk, and from the identifiers in its table and its filesystems.
It leaves out what changes while a disk is merely used, such as how much is used, and by what. So a disk that has the
same etag is still the one that the person saw, divided in the same way and with the same filesystems. It can miss a
change to files.

## Opening files

The client asks for the files of one part, or of a disk that has a filesystem and no parts. The server has its system
open the filesystem in a folder, to be read, and says which folder that is. The application reads the files there, or
has another library copy them. They are open until the client closes them, the session ends or the computer is to
restart.

**Nothing is written to the disk.** A filesystem that wasn't closed properly has a log of its last changes. A system
that opens it applies the log first, which writes to the disk, also where the filesystem is opened only to be read.
Without the log, the files that were saved last would be missing. So the system is given a view of the part, in which
the log is applied: what the system writes there is [held back](vocabulary.md), and goes nowhere. The server has the
disk itself open only to be read.

The system leaves the log of an NTFS filesystem that is only read, so the server has a tool apply it to the view
first. Where the tool can't, the server empties the log in the view instead, and the client is told that the newest files can be missing.

**A filesystem that is on other disks too isn't opened,** such as a Btrfs of several disks, or an ext4 that keeps its
log on another. The system would open those disks itself, and write to them.

**What is on the disk isn't trusted.** Links aren't followed, as one can lead to a file of the server's. Nothing is
run, nothing stands for a device, and an error in the filesystem stops no computer, whatever the filesystem asks for.

What is in use, or is being changed, isn't opened. While a part's files are open, no change touches that part, and no
change to that disk that was cut off goes on. A program can still read one of the files as they are closed. The server
doesn't wait for it: the program is given nothing more from the disk.

## Changes

The client asks for one **change** at a time to a disk. It is one of these:

| | What it does | What it erases |
| --- | --- | --- |
| Make a part | Takes free space for a part, and puts an empty filesystem on it if asked to. On an empty disk, it makes the table first. | Nothing |
| Delete a part | Makes its space free. | What is on the part |
| Resize a part | Moves the part's end, and fits the filesystem on it to that size. | Nothing |
| Format a part | Puts an empty filesystem on it. | What is on the part |
| Format a disk | Gives it an empty table. | Everything on the disk, for its systems. It isn't wiped. |
| Write a disk image | Writes it to a part or a whole disk, and checks it. | What is on the part, or everything on the disk |
| Mend a filesystem | Brings an ext2, ext3 or ext4 filesystem that wasn't closed properly in order, as Linux does at a start. | Nothing |
| Discard a sleep | Discards the memory that a sleeping system left on a part. | Unsaved work in that system, and possibly files that were saved shortly before it went to sleep |

- The library knows from the listing what a change erases, so the client's application can say it before it asks for
  the change.
- NTFS, ext2, ext3 and ext4 filesystems can be resized, and NTFS, ext4 and FAT be made. What is said here of ext4 is
  so of the other two as well.
- Nothing is wiped. What a change erases is no longer found by a system, but most of it stays on the disk until
  something else is written there, and a tool can recover it.
- Tables are GPT. A disk with an MBR table is listed with its parts. A part of it can be formatted or have a disk
  image written to it, and its table can only be replaced, by formatting the disk or writing a disk image to it.
- A part keeps its number and the identifiers that the table has for it when it is resized or formatted, and when
  another part is changed, so that a system that starts from it still finds it.
- The client's library gives each change a random **name**. A request that comes twice by one name is one change. By
  that name the application can ask how far the change is, stop it, and ask for the outcome, in a later session too.
- Another change by a name that is taken is refused, and says nothing of the change that has it.
- Only a client asks for changes. The server's application sees all that are under way, protects what isn't to be
  changed, and can stop them all before a restart.

How small and how large a part can be is a question of its own, since the server has to read the filesystem to answer,
which can take minutes. The answer is two sizes, or what is in the way.

## What is refused

The server checks these before it begins, and says which it was:

- **It isn't the disk that the person saw:** its etag isn't the one that came with the request.
- **It is in use:** what the change touches is mounted, is swap, has another device built on it, or is open in a
  program. The server names which. A RAID or LVM that the server runs has to be stopped there first. Another part of
  the disk can be in use, unless the change is to the whole disk. A program that merely has it open can be the
  server's own system, which looks at a disk after each change, so the server gives it two seconds to leave.
- **It is protected:** the server's application says, for each disk and each part, whether it may be changed, and if
  not why. Protecting a disk protects all that is on it, and a disk with a protected part can't be changed as a whole.
  The server asks again before it finishes or reverses a change.
- **It can't be told from another:** two disks there have the same model, serial and size.
- **It is to be resized, and is encrypted, or part of a RAID or of LVM.** Those can only be erased. The person is told
  that this can take with it what is on the other disks of the same RAID or LVM. Where a whole disk is one of those,
  it can only be erased as a whole, also if it seems to have parts.
- **A system is [asleep](#a-system-that-is-asleep) on that disk,** unless the change discards a sleep, or erases a
  part that a system sleeps on where no other sleeps beside it, or the whole disk. Where the server can't tell whether
  a Windows is, as where the disk can't be read or the tool for it is missing, it refuses the same.
- **What is on the part doesn't allow a resize:** Windows has to check it first, it is damaged, or it is a kind that
  can't be resized. The server itself looks for a sleeping Windows and for an NTFS filesystem that wasn't closed
  properly, since `ntfsresize` would resize both. An ext4 filesystem with a name that isn't text can't be resized, as
  the server reads what its tools say of it.
- **The table doesn't allow it:** it is MBR, and the change is to the table. Or it was made for sectors of another
  size than the disk has, as when a disk was moved out of a USB case, and the disk can then be changed only as a
  whole.
- **The table is laid out in another way** than the server writes one, so that something would be lost: its entries
  are elsewhere, the first sector has a second table, or a part is where the table's second half goes.
- **The part lies over the table or over another part,** as in the image of a hybrid installation disk. What is
  written to it would be written over those too. The disk can be erased as a whole.
- **There isn't room,** or the disk can't be written to.
- **Another change to that disk is under way or cut off,** or there is no [journal](#the-journal).

### A system that is asleep

Windows and Linux can leave their memory on a disk, to go on from there at the next start. Windows often does so at an
ordinary shutdown. When such a system wakes, it writes what it remembers over what was changed meanwhile.

- The server finds one by the memory that it left: what is in Windows' file for that, or in a Linux swap part.
- It can't see one that sleeps in an encrypted part, a RAID or LVM, or a Linux that sleeps in a file. Where a disk has
  one of the first three, or an ext4 filesystem that wasn't closed properly, the listing says that the server can't
  tell. The application then asks the person before a change to that disk, and the server mends no filesystem on it
  before they have agreed.
- Another disk can be changed. The sleeping system may have had it in use, and would then damage it when it wakes, so
  the application tells the person that before they agree. They can discard the sleep first.
- To **discard** the sleep of Windows, the server first makes the changes that the filesystem's own log has and its
  files lack, and then clears the start of the file with the memory, by which Windows knows it. What Windows had only
  in its memory is lost, which can be part of a file that was saved. For Linux, it makes the swap part an ordinary one
  again. Either is prepared first, with everything that the tools write held back, since the filesystem doesn't say
  reliably what it has in use until its log is applied. The system then starts anew.
- If the log can't be applied, or the filesystem isn't whole afterwards, the outcome is *not done*.

## Two ways to change a disk

**A change that is prepared first** is making, deleting or resizing a part, formatting a disk, mending a filesystem,
or discarding a sleep. The disk is as it was until all of the change is ready:

1. If the change makes, resizes or mends a filesystem, the filesystem's own tool, such as `ntfsresize`, works on a
   view of the part that the server gives it, and not on the part. The server tells the tool where the part starts and
   how large the disk's sectors are.
2. What the tool writes where the filesystem had nothing goes to the disk at once. That is nearly everything, as it is
   where the tool moves files to. What it writes over anything that the filesystem had is **held back**, in the
   server's memory. The disk still has the whole old filesystem.
3. When the tool is done, the server checks the new filesystem in the view, and that the disk's table is still the one
   that it read before it began.
4. The server sends the journal the blocks that it held back and the new table, each with what is on the disk in that
   place now.
5. Once the journal has them, the server writes them to the disk. This is the **last step**, and takes seconds.

If anything stops it before the last step, there is nothing to put back. If it is stopped in the last step, the
journal has both what was there and what belongs there, so the change can be finished or reversed.

**A change that erases from the start** is formatting a part or writing a disk image. The journal has which change it
is. For a disk image it also has how far the disk is known to have it, how far the server may have written, and a
digest of each stretch. So a disk image can go on, and be checked as a whole at the end. The server writes no further
than it has told the journal, so the person can be told the most that was written over.

### The note

Something that is half changed must not be taken for whole, by a computer that starts or by another program. So before
it writes anything else in a last step on a filesystem, or in a change that erases from the start, the server puts a
**note** at the start of the part or the disk, in place of its first MiB. The note has the change's name. For a whole
disk, the last MiB is cleared too, since a table has its second half there. What belongs in those places is written
last.

The table itself is written one half after the other, so that one half is whole at any time. [What becomes of a
change](changes.md) has the order of it all.

### Marks of what was there

A RAID, LVM, a filesystem or a sleep leaves marks in several places, by which a system would take the part for that
again. When a part is made or formatted, a disk is formatted, or a disk image is written, the server takes out the old
ones. In what a last step writes over, they are among the blocks that the journal has.

## The journal

The server's application attaches a **journal**, which stores a record of each change until the change is over and the
application that asked for it has had the outcome. No change is made without one.

- The library comes with a journal that works in a folder, and one that passes everything to a client, whose
  application attaches one there. An application can write its own. It stores what it is given, gives it back, and
  says when it has it safely. The one in a folder refuses a folder that is in memory, or on the disk that is to be
  changed.
- There is one journal at a time for all of the server's disks. Where several clients are connected, the server's
  application chooses whose it is.
- When the server's application attaches the journal, the server reads which changes were cut off, and finds their
  disks by model, serial and size, and by the note if there is one.
- While the journal can't be reached, a change waits before the next thing that it has to tell it. It goes on only
  with a journal that has the records of it so far, as another can be attached meanwhile.
- What has a note that the journal has no record of can only be erased, by formatting it or writing a disk image to
  it.

## Outcomes

- **Done.** The outcome can say that Windows has to start once before the size can be changed again, or that the
  server has to restart before its system sees the parts as they are now.
- **Not done:** the disk has what it had, and the outcome says why.
- **Not known:** the journal can't be read, or the server itself failed at the change. The change can have been begun
  before, so the application asks again once the journal is there.
- **Cut off:** something stopped the change after it had begun to erase, or once the journal had the blocks for its
  last step. The outcome says how far it had come, and what stopped it. An error of the disk is told apart from every
  other.

The application has the journal erase its record once it has had an outcome of *done* or *not done*. One that was cut
off stays, until it is:

- **finished:** the last step is done again, the part is formatted again, or the disk image goes on
- **reversed,** if it was one that is prepared first: the server puts back what was in those blocks, unless [the
  change turns out to be done](changes.md#prepared-first)
- **forgotten:** the record is erased, and the disk stays as it is. If it has a note, that part or disk can then only
  be erased.

Before the server finishes or reverses a last step, it reads the sectors that it is about to write. If one holds
neither what was there, nor what belongs there, nor the note, something else has written to the disk since. The server
then writes nothing, and says so. A sector that can't be read is written, since a power failure can leave one so, and
the disk is said to fail only if that fails too. Before the server goes on with a disk image or a format, it checks
that the disk has the note with that change's name, unless [that isn't written yet, or is being
replaced](changes.md#erasing).

## Rules

- A server MUST NOT write to a disk outside what the change touches: its part, its free space, or the table.
- A server MUST NOT begin a change before the journal has said that it has the record of it, or the last step before
  the journal has said that it has the blocks.
- To open files, a server MUST NOT write to the disk, or have it open to be written to.
- To open files, a server MUST NOT have its system open a filesystem that is on a disk beside the one that was asked for.
- Once files are closed, a server MUST NOT give anything more that it reads of the part, before a change can touch it.
- A server MUST write in the order that [what becomes of a change](changes.md) gives, and have the disk keep what it
  wrote, past the disk's own memory, where it says so.
- If what is held back is more than the server's application allows, the server MUST stop, and the outcome is *not
  done*.
- From before its checks until the change is over, a server MUST have what the change touches opened so that the
  system doesn't mount it.
- A server MUST NOT go by what its system remembers of a disk from before the change had it for itself. The system
  remembers a disk and each of its parts apart, so what was written to a part isn't seen in the disk.
- A disk image that was cut off MUST be gone on with only if what the disk has of it is the start of the one that is
  given. The server says the SHA-256 of each stretch, and the client compares them.
- *Done* of a disk image MUST mean that the server read it back from the disk itself, and not from memory, and that it
  was what the application gave.
- A server MUST refuse every other change to a disk that has one that was cut off, until that is finished, reversed or
  forgotten.
- Once the application has said that the computer is to restart, a server MUST begin nothing new, and MUST bring each
  last step to its end.
- After it changes a table, a server MUST have its system take up the new one, for each part, also where another part
  of that disk is mounted. Where the system doesn't, the outcome MUST say so.
