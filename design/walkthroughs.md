<!-- SPDX-License-Identifier: BUSL-1.1 -->
# Walkthroughs

What happens, step by step, when a person does each of these. They are the [journeys](README.md) seen from inside.
[How it works](how-it-works.md) has the rules that they follow, and [the vocabulary](vocabulary.md) defines the words.

The person is at the **client**, and the disks are the **server's**. On both, the application is what the person sees,
and the library is what it calls.

## In every change

1. The person chooses a change. The application shows which disk or part it is, with its model, serial, size and what
   is on it, and what the change erases.
2. They agree. The application asks for the change, with the etag from the listing that it showed.
3. The server makes [its checks](how-it-works.md#what-is-refused), and has the journal keep a record of the change.
4. The change goes on as below. The person sees how far it has come.
5. The application gets the outcome, and lists the disks again.

- **The server refuses:** nothing is changed, and the person is told why. If the etag was another, the application
  shows the disk as it is now, and asks again.
- **The person stops it:** a change that is [prepared first](how-it-works.md#two-ways-to-change-a-disk) is *not done*,
  unless it is in its last step, which is finished. One that erases from the start is *cut off*.
- **The connection is lost, and the session goes on:** nothing ends. A disk image waits for its next bytes.
- **The session ends:** a disk image is cut off. Other changes go on, and the application asks for the outcome in the
  next session. If the journal is the client's, a change waits before its last step until then.
- **The disk fails:** the change stops, and the outcome says that it was the disk, and where on it.

## See the disks

1. The application asks for the disks, and gets each as soon as the server has read it.
2. The person sees each disk's parts and free space, in the order that they have on the disk.

- **A disk doesn't answer:** the others are listed meanwhile, and that one is listed as not read.
- **A change to it was cut off:** the listing says so, with the change's name if the journal has it.

## Make room beside a system

1. The person chooses a part. The application asks how small it can be.
2. The server has the filesystem's tool look, and answers. The person chooses a size that leaves the room they want.
3. The application asks for the resize. If an ext4 filesystem wasn't closed properly, the server first has its tool
   mend it, as Linux does at a start, in a last step of its own.
4. The tool moves what is past the new end, in the view. Then comes the last step: the filesystem's blocks and the
   table.
5. The space after the part is free.

- **Windows is asleep:** after an ordinary shutdown, Windows can have left its memory on the disk, to start faster.
  The person is told to start Windows, and to choose *Restart* there, and not *Shut down*.
- **Windows has to check the disk:** it was resized since Windows last ran, or Windows was cut off. The person is told
  to start Windows once.
- **It is encrypted:** the person is told to turn the encryption off in the system that has it.
- **It can't be that small:** they are told the smallest size, before anything is changed.
- **More is held back than the application allows:** nothing is changed. The person can resize in several goes, by
  less each time.

## Make a part

1. The person chooses free space, a size, and a filesystem or none.
2. The server makes the filesystem in the free space, where it is no part yet, and then adds the part to the table, in
   one last step.

- **The table is for a smaller disk,** as after a disk image that was smaller than the disk: the server moves its
  second half to the end of the disk in the same last step. The rest of the disk is listed as free space before that
  too.

## Grow a part

This is a resize as well. The new end can be as far as the free space after the part goes. If the filesystem is
smaller than its part, as after a disk image, a resize to the size that the part has already fits it.

## Write a disk image

1. The person chooses a disk image, and a disk or a part. The application says how long the image is, if it knows, and
   shows whether it fits.
2. Once the server has begun, the application gives the disk image's bytes as they come, from wherever it has them.
   The server takes them as fast as the disk does, so what else the applications do in the session goes on.
3. The server looks at the first bytes before it erases anything. If they have a table for a disk with sectors of
   another size, no computer would start from it there, and the server refuses it.
4. It writes, and tells the journal how far it has come, each time that the disk has kept some more.
5. At the end it reads all of it back, compares, and writes the first block.
6. If it was a whole disk, the server has its system take up the new table, and the listing shows the parts.

- **The person stops it, or its bytes stop coming:** it is cut off. The person is told how much was written over, and
  that the rest has what it had before.
- **It is longer than was said, or than the disk:** it is cut off, and the person is told that.
- **What is read back is something else:** it is cut off, and the outcome says that it was the disk.

## Go on after a change was cut off

1. The server starts again, and its application attaches the journal. If that is the client's, it does so once there
   is a session.
2. The application asks which changes were cut off, and shows each: which disk, which change, and how far it had come.
3. The person chooses to finish it, to reverse it where that can be, or to forget it.

- **It was cut off before its last step:** it is *not done*, the disk is as it was, and the person can ask for it
  again.
- **It was a disk image:** to finish it, the application gives the same one, from the place that the server names. An
  image carries an etag, from Portal Files or a web server for example. If that is another now, the application says
  so, and the person can write the new one from the start.
- **The disk isn't there:** the change stays in the journal until the disk is back, or the person forgets it.
- **The journal is lost:** a disk image or a format that was cut off still shows in the listing. The disk can be
  written again, or formatted.

## Restart the server

1. Someone asks for a restart. The server's application asks the library what is under way, and tells them what the
   restart would do: which changes would be *not done*, and which would be cut off.
2. They say yes, and the application tells the library. The server begins nothing new, stops what can be stopped, and
   ends each last step.
3. The library says when that is so, and the application restarts the computer.
