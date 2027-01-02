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
- **The connection is lost, and the session goes on:** nothing ends. A disk image waits for its next bytes, for as
  long as the session lasts.
- **The session ends:** a disk image is cut off. Other changes go on, and the application asks for the outcome in the
  next session. If the journal is the client's, a change waits before its last step until then.
- **The disk fails:** the change stops, and the outcome says that it was the disk, and where on it.

## See the disks

1. The application asks for the disks, and gets each as soon as the server has read it.
2. The person sees each disk's parts and free space, in the order that they have on the disk.

- **A disk doesn't answer:** the others are listed meanwhile, and that one is listed as not read.
- **It has a table for sectors of another size:** the listing says that, and not that the disk is empty or unknown.

## Open the files of a part

1. The person chooses a part. The application asks for its files, with the etag from the listing that it showed.
2. The server sees that nothing has the part in use, and that no change to the disk is under way, and has the part for
   itself.
3. Its system opens the filesystem, and applies its log in memory. The application gets the folder.
4. The person looks through the files, and copies some. The application closes them.

- **It is encrypted, empty, or of a RAID or LVM:** the person is told that it has no files that can be opened.
- **It is mounted already:** the person is told where, and the files can be read there.
- **It is an NTFS whose log can't be applied:** the files are opened, and the person is told that the newest can be
  missing.
- **Its filesystem is on other disks too:** it isn't opened, and the person is told why.
- **The disk fails as a file is read:** reading that file fails. The others can still be read.
- **The session ends, or the computer is to restart:** the files are closed, also where one is being read.

## Make room beside a system

1. The person chooses a part. The application asks how small it can be.
2. The server has the filesystem's tool look, and answers. The person chooses a size that leaves the room they want.
3. The application asks for the resize.
4. The tool moves what is past the new end, in the view. Then comes the last step: the filesystem's blocks and the
   table.
5. The space after the part is free.

- **Windows is asleep:** after an ordinary shutdown, Windows can have left its memory on the disk, to start faster.
  The person is told to start Windows, and to choose *Restart* there, and not *Shut down*. If Windows doesn't start,
  or they don't want to, they can [discard its sleep](#discard-a-sleep).
- **An ext4 filesystem wasn't closed properly:** the person is asked whether to mend it first, which is a change of
  its own. A Linux that is asleep where the server can't tell would damage it when it wakes.
- **Windows has to check the disk:** it was resized since Windows last ran, or Windows was cut off. The person is told
  to start Windows once.
- **It is encrypted:** the person is told to turn the encryption off in the system that has it, and that the part can
  otherwise only be erased.
- **It can't be that small:** they are told the smallest size, before anything is changed.
- **More is held back than the application allows:** nothing is changed. The person can resize in several goes, by
  less each time. Windows has to start between two of them.

## Discard a sleep

1. The person chooses a change to a disk that a system is asleep on, or sees in the listing that one is. The
   application says which system it is, and that discarding its sleep loses what wasn't saved in it, such as an open
   document, and can lose files that were saved shortly before. Starting that system is safer, if it can be.
2. They agree. The server discards it, and the application lists the disks again.
3. If no other system sleeps on the disk, it can be changed as any other. The person asks for the change that they
   wanted.

- **The filesystem can't be brought in order:** nothing is changed. The person can start that system, or erase the
  part.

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

1. The person chooses a disk image, and a disk or a part. The application says how long the image is, and shows
   whether it fits. If it doesn't know, it says that before the person agrees.
2. Once the server has begun, the application gives the disk image's bytes as they come, from wherever it has them.
   The server takes them as fast as the disk does, so what else the applications do in the session goes on.
3. The server looks at the first bytes before it erases anything. If they have a table for a disk with sectors of
   another size, no computer would start from it there, and the server refuses it.
4. It writes, and tells the journal how far it has come, each time that the disk has kept some more.
5. Once the application has said that it has given all of it, the server reads the disk image back and compares it.
   Then it writes what belongs in the note's place, and reads that back too.

- **The person stops it, or the application can't get the rest:** it is cut off. The person is told how much was
  written over at most, and that what is past that has what it had before, but for the
  [marks](how-it-works.md#marks-of-what-was-there) that were taken out.
- **It is longer than was said, or than the disk:** it is cut off, and the person is told that.
- **What is read back is something else:** it is cut off, and the outcome says that it was the disk. Finishing it
  writes from the first stretch that differs.

## Go on after a change was cut off

1. The server starts again, and its application attaches the journal. If that is the client's, it does so once there
   is a session.
2. The application asks which changes were cut off, and shows each: which disk, which change, and how far it had come.
3. The person chooses to finish it, to reverse it where that can be, or to forget it.

- **It was still being prepared:** the change is *not done*, and the person can ask for it again.
- **It was a disk image:** to finish it, the application gives the same one again. What the disk has already is
  compared and not sent. If it is another one, nothing is written, and the person is told that they need the same one
  or have to begin again.
- **The disk isn't there:** the change stays in the journal until the disk is back, or the person forgets it.
- **The journal is lost, or is another client's:** the note still shows in the listing that something was cut off
  there. The person can wait for the journal, or erase what has the note.

## Restart the server

1. Someone asks for a restart. The server's application asks the library what is under way, and tells them what the
   restart would do: which changes would be *not done*, and which would be cut off.
2. They say yes, and the application tells the library. The server begins nothing new, stops what can be stopped, and
   brings each last step to its end.
3. The library says when that is so, and the application restarts the computer.
