<!-- SPDX-License-Identifier: BUSL-1.1 -->
# What becomes of a change

A change can be cut off at any point: by the power, the connection, a disk or the end of a program. These charts say
what there is then, and how it goes on. [How it works](how-it-works.md) says what each kind of change does, and [the
vocabulary](vocabulary.md) defines the words.

## The states

The journal's record is the state. What the server has in its memory is not, since that is gone after a power failure.
So there are five states, which are round here, and each arrow between them is something that the journal has been
told and has said that it has. Not done is drawn twice, and is the same state.

```mermaid
%%{init: {"flowchart": {"nodeSpacing": 90, "rankSpacing": 70}}}%%
flowchart TB
    classDef rest stroke-width:4px
    asked[Asked for, and checked]
    begun([Begun]):::rest
    ready([Ready]):::rest
    erasing([Erasing]):::rest
    done([Done]):::rest
    not([Not done]):::rest
    nothing([Not done]):::rest

    asked -- "it is prepared first" --> begun
    asked -- "it erases from the start" --> erasing

    begun -- "stopped, failed<br/>or cut off" --> not
    begun -- "the tool is done: the journal<br/>has the blocks, old and new" --> ready

    ready -- "reversed" --> not
    ready -- "the last step, finished,<br/>or found complete" --> done

    erasing -- "all of it was<br/>read back" --> done
    erasing -- "cut off before the note<br/>was on the disk" --> nothing
```

| State | On the disk | If the server starts again |
| --- | --- | --- |
| **Begun** | what was there | The change is *not done*. |
| **Ready** | what was there, what belongs there, or some of each | The person finishes it, reverses it or forgets it. |
| **Erasing** | a [note](how-it-works.md#the-note), and as much of the new as the journal says | The person finishes it or forgets it. |
| **Done** | what belongs there | The application is told. |
| **Not done** | what was there | The application is told. |

- **Cut off is not a state of its own.** It is Ready or Erasing with no server at work on it. So a change that is cut
  off again while it is finished or reversed is where it was, and the person can choose either again.
- **A record goes** once the application has been told that the change is done or not done, or when the person forgets
  the change. Forgetting one that is Ready or Erasing leaves the disk as it is.
- **While the journal can't be reached,** a change stays in its state, and waits.
- **Before the server looks at a change that was cut off,** it has the disk keep all that was written. After a program
  has ended, the system can still give back what the disk doesn't have yet.

## Prepared first

Before the journal is told that the change is Ready, the disk has to have kept what the tool wrote. Then comes the
last step. It writes the new when the change is made or finished, and the old when it is reversed, in one order:

```mermaid
flowchart TB
    note["the note: its first sector, then the rest"] --> blocks[the other blocks]
    blocks --> half[one half of the table]
    half --> other[the other half]
    other --> rest["what belongs in the note's place, its first sector last"]
    rest --> told([Done or Not done])
```

- **The disk keeps each of these before the next is written,** and the first part of the note, and of what belongs in
  its place, before the second. The one exception is that the blocks and the first half of the table can go together.
- **A half of the table that isn't whole is written first.** Otherwise a power failure could leave neither whole. One
  that was damaged before the change isn't whole, though it is as it was.
- **A last step that is found complete is Done,** whichever way the person goes on: only the journal didn't know. What
  it made can have been used since, and to reverse it would take that away. A part that is being made isn't taken back
  either once the half of the table that a system goes by has it. It is finished.
- **To discard the sleep of a Linux** writes one sector and nothing else, so it needs no note either.
- **Making a part, deleting one and formatting a disk have no note.** They write the two halves, and then any
  [marks](how-it-works.md#marks-of-what-was-there) that are to be taken out. A filesystem on a part that is made is
  written before the change is Ready, since it is in free space.

## Erasing

1. The journal has the change as Erasing, with nothing written.
2. The note is written: its first sector, which has the change's name, and then the rest. After it, the marks are
   taken out.
3. For each stretch, the journal is first told that it may be written, and then, once the disk has it, that it is
   there. Formatting a part is one stretch.
4. The disk has kept all that the tool or the stretches wrote, and the stretches are read back. If one differs, the
   journal is told that the disk image is there only as far as that one, and it goes on from there. Then the journal
   is told what belongs in the note's place. It has had the first MiB of a disk image since that came, as it isn't on
   the disk until the end.
5. That is written, its first sector last, and read back.

If the server starts again, the journal's record says where to go on, and the change that was cut off at 5 does 5
again. If the journal has no stretch, and the disk doesn't have the note, nothing was erased, and the change is *not
done*. The server doesn't go by whether a sector is the old one or the new one, as the two can be the same: the first
sector of an ext4 filesystem is often empty.

## How it is checked

[`model/change.py`](../model/change.py) goes through what can happen in this order. Before and after each thing, the
power fails or the server's program ends. After a power failure, any of the writes since the disk last kept everything
are lost or torn. The journal's answer can be lost too. In each of these:

- until the last step, and once a change is not done, the disk is as it was
- what is done is on the disk
- what is half changed doesn't look whole, and a filesystem that looks whole is of the size that the table says
- one half of the table is whole, unless the whole disk is erased
- past the first MiB and the marks, no more was written over than the journal says, and the disk has what the journal
  says that it has

It also leaves out each precaution in turn, and fails if every rule still holds without it.

It takes some things for granted: that a tool writes only through the view, that a sector is written whole or not at
all, and that a disk which says that it has kept something has done so. It doesn't have a journal that is lost, a
change that is forgotten, a disk that fails, or what another program writes to the disk meanwhile.
