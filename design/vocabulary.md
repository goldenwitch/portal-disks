<!-- SPDX-License-Identifier: BUSL-1.1 -->
# Vocabulary

*Session* is as in [Portal's vocabulary](https://github.com/goldenwitch/portal/blob/main/spec/vocabulary.md).
*Application* and *attach* are used as in [Portal
Files'](https://github.com/goldenwitch/portal-files/blob/main/design/vocabulary.md), for this library.

- **Server** and **client**: the computer that has the disks, and the one that the person is at.
- **Part**: a partition of a disk.
- **Table**: what a disk has at its start and its end to say which parts it has.
- **Free space**: a stretch of a disk that is in no part.
- **Disk image**: the whole contents of a disk or of a part, such as a system that is ready to start.
- **Listing**: what the server says of its disks when it is asked.
- **Etag**: the server's mark for a disk as a listing described it. The client can only compare it with another of the
  same disk's, and send it back.
- **In use**: held by something on the server: mounted, used as swap, built into another device, or open in a program.
- **Asleep**: said of a system that isn't running, and left its memory on a disk to go on from there. That memory is
  its **sleep**.
- **Protected**: said by the server's application not to be for changing.
- **Change**: one thing that is asked for to one disk: a part made, deleted, resized or formatted, a disk formatted, a
  disk image written, a filesystem mended, or a sleep discarded.
- **Block**: 4,096 bytes of a disk, at a multiple of that.
- **Held back**: written by a tool to a place where the old filesystem has something, and kept in memory, not yet
  written to the disk.
- **Last step**: writing to the disk what was held back, and the new table.
- **Note**: what the server puts at the start of a part or a disk while it is half changed, in place of what belongs
  there.
- **Name** of a change: random bytes by which both computers know it.
- **Journal**: the record of the changes that aren't over.
- **Cut off**: stopped where it has to be finished or reversed: once the journal has the blocks for the last step, or
  once something was erased.
- **Outcome**: what came of a change: done, not done, cut off, or not known, where the journal can't be read.
- **Finish**, **reverse** and **forget**: to bring a change that was cut off to its end, to put back what was there,
  and to erase the record of it.
