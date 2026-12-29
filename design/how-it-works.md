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

## The two computers

- The **server** is the computer that has the disks. It runs Linux, and the library needs root there.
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
- what the server's application [protects](#what-is-refused), and why
- its **etag**

The server makes the etag from the rest of what it lists of that disk, without what changes while a disk is merely
used: how much is used, and by what. So a disk that has the same etag is still the one that the person saw, with the
same parts and the same kinds of thing on them. It can miss a change to files.

## Changes

The client asks for one **change** at a time to a disk. It is one of these:

| | What it does | What it erases |
| --- | --- | --- |
| Make a part | Takes free space for a part, and puts an empty filesystem on it if asked to. On an empty disk, it makes the table first. | Nothing |
| Delete a part | Makes its space free. | What is on the part |
| Resize a part | Moves the part's end, and fits the filesystem on it to that size. | Nothing |
| Format a part | Puts an empty filesystem on it. | What is on the part |
| Format a disk | Gives it an empty table. | Everything on the disk |
| Write a disk image | Writes it to a part or a whole disk, and checks it. | What is on the part, or everything on the disk |

- The library knows from the listing what a change erases, so the client's application can say it before it asks for
  the change.
- NTFS and ext4 filesystems can be resized, and those and FAT be made.
- Tables are GPT. A disk with an MBR table is listed with its parts. A part of it can be formatted or have a disk
  image written to it, and its table can only be replaced, by formatting the disk or writing a disk image to it.
- A part keeps its start, its number and its identifiers through every change, so that a system that starts from it
  still finds it.
- The client's application gives each change a name. By that name it can ask how far the change is, stop it, and ask
  for the outcome, in a later session too.
- The server's application can ask for the same changes, and sees all that are under way.

How small and how large a part can be is a question of its own, since the server has to read the filesystem to answer,
which can take minutes. The answer is two sizes, or what is in the way.

## What is refused

The server checks these before it begins, and says which it was:

- **It isn't the disk that the person saw:** its etag isn't the one that came with the request.
- **It is in use:** what the change touches is mounted, is swap, has another device built on it, or is open in a
  program. The server names which. Another part of the disk can be in use, unless the change is to the whole disk.
- **It is protected:** the server's application says, for each disk and each part, whether it may be changed, and if
  not why. A disk with a protected part can't be changed as a whole.
- **It can't be told from another:** two disks there have the same model, serial and size.
- **It is encrypted, or part of a RAID or of LVM.** Those are listed, and not changed. Neither is a whole disk that
  has one.
- **What is on the part doesn't allow a resize:** Windows is asleep on it, Windows has to check it first, it is
  damaged, or it is a kind that can't be resized.
- **There isn't room,** or the disk can't be written to.
- **Another change to that disk is under way or cut off,** or there is no [journal](#the-journal).

## Two ways to change a disk

**A change that is prepared first** is making, deleting or resizing a part, or formatting a disk. The disk is as it
was until all of the change is ready:

1. If the change makes or resizes a filesystem, the filesystem's own tool, such as `ntfsresize`, works on a view of
   the part that the server gives it, and not on the part.
2. What the tool writes where the filesystem had nothing goes to the disk at once. That is nearly everything, as it is
   where the tool moves files to. What it writes over anything that was in use is **held back**, in the server's
   memory. The disk still has the whole old filesystem.
3. When the tool is done, the server checks the new filesystem in the view.
4. The server sends the journal the blocks that it held back and the new table, each with what is on the disk in that
   place now.
5. Once the journal has them, the server writes them to the disk. This is the **last step**, and takes seconds.

If anything stops it before the last step, there is nothing to put back. If it is stopped in the last step, the
journal has both what was there and what belongs there, so the change can be finished or reversed.

**A change that erases from the start** is formatting a part or writing a disk image. The journal has which change it
is, and for a disk image also how far it has come, so that it can go on. The server writes the first block last, and
until then a note in its place says that the change isn't over. So a disk that is half written isn't taken for a whole
one, by a computer's firmware or in a listing.

## The journal

The server's application attaches a **journal**, which stores a record of each change until the change is over and the
application that asked for it has had the outcome. No change is made without one.

- The library comes with a journal that works in a folder, and one that passes everything to the client, whose
  application attaches one there. An application can write its own. It stores what it is given, gives it back, and
  says when it has it safely.
- When the server's application attaches the journal, the server reads which changes were cut off, and finds their
  disks by model, serial and size.
- While the journal can't be reached, a change that is prepared first goes on up to its last step, and waits there. A
  disk image goes on being written.

## Outcomes

- **Done.** The outcome can say that Windows has to start once before the size can be changed again.
- **Not done:** the disk has what it had, and the outcome says why.
- **Cut off:** something stopped the change after it had begun to erase, or in its last step. The outcome says how far
  it had come, and what stopped it. An error of the disk is told apart from every other.

One that was cut off can be:

- **finished:** the last step is done again, the part is formatted again, or the disk image goes on
- **reversed,** if it was one that is prepared first: the server puts back what was in those blocks
- **forgotten:** the journal's record is erased, and the disk stays as it is, which can be damaged

Before it finishes or reverses a last step, the server reads the sectors that it is about to write. If one holds
neither what was there nor what belongs there, something else has written to the disk since. The server then writes
nothing, and says so.

## Rules

- A server MUST NOT write to a disk outside what the change touches: its part, its free space, or the table.
- A server MUST NOT begin a change before the journal has said that it has the record of it, or the last step before
  the journal has said that it has the blocks.
- Before the last step, and before it says how far a disk image was written, a server MUST have had the disk keep all
  that it wrote before.
- If what is held back is more than the server's application allows, the server MUST stop, and the outcome is *not
  done*.
- From before its checks until the change is over, a server MUST have what the change touches opened so that the
  system doesn't mount it.
- *Done* of a disk image MUST mean that the server read it back from the disk itself, and not from memory, and that it
  was what the application gave.
- A server MUST refuse every other change to a disk that has one that was cut off, until that is finished, reversed or
  forgotten.
- Once the application has said that the computer is to restart, a server MUST begin nothing new, and MUST end each
  last step.
