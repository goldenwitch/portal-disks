<!-- SPDX-License-Identifier: BUSL-1.1 -->
# What becomes of a change

A change can be cut off at any point: by the power, the connection, a disk or the end of a program. These charts say
what there is then, and how it goes on. [How it works](how-it-works.md) says what each kind of change does, and [the
vocabulary](vocabulary.md) defines the words.

## The states

The journal's record is the state. What the server has in its memory is not, since that is gone after a power failure.
So there are five states, which are round here, and each arrow between them is something that the journal has been told
and has said that it has. Not done is drawn twice, and is the same state.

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
    ready -- "the last step,<br/>or finished" --> done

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

## The last step

What is written is the new when the change is made or finished, and the old when it is reversed. The order is the same:

```mermaid
flowchart TB
    note["the note: its first sector, then the rest"] --> blocks[the other blocks]
    blocks --> half[one half of the table]
    half --> other[the other half]
    other --> rest["what belongs in the note's place, its first sector last"]
    rest --> told([Done or Not done])
```

- **After each of these the server has the disk keep what it wrote,** and between the two parts of the note and of
  what belongs in its place. Only the blocks and the first half of the table can go together.
- **A half of the table that isn't whole is written first.** Otherwise a power failure could leave neither whole.
- **A change to the table alone** has no note, and only writes the two halves.

## Erasing

1. The journal has the change as Erasing, with nothing written.
2. The note is written: its first sector, which has the change's name, and then the rest.
3. For each stretch, the journal is first told that it may be written, and then, once the disk has it, that it is there.
4. What belongs in the note's place is written, its first sector last.

If the server starts again and the first sector is the old one, nothing was erased, and the change is *not done*. If it
is the new one, all of it is there, and the change is *done*. Formatting a part has no stretches: finishing it formats
the part again.

## How it is checked

[`model/change.py`](../model/change.py) goes through every order in which these things can happen. The power fails
before and after each, any of the writes since the disk last kept everything are lost or torn, and the journal's answer
is lost. In each of these:

- until the last step, and once a change is not done, the disk is as it was
- what is done is on the disk
- what is half changed doesn't look whole, and a filesystem that looks whole is of the size that the table says
- one half of the table is whole
- no more was written over than the journal says, and the disk has what the journal says that it has

It also leaves out each precaution in turn, and fails if every rule still holds without it.

It takes some things for granted: that a tool writes only through the view, that a sector is written whole or not at
all, and that a disk which says that it has kept something has done so. It doesn't have what another program writes to
the disk meanwhile.
