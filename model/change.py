#!/usr/bin/env python3
# SPDX-License-Identifier: BUSL-1.1
"""Goes through every way that a change to a disk can go, and checks what design/changes.md says of it.

The power can fail, or the server's program end, before and after each thing that the server does. After a power failure
the disk has any of the writes since it last kept everything, and any of them can be torn, which is half old and half new.
The journal then has what was last sent to it, or not. Afterwards the person chooses anything that they can. The check fails
if a rule is broken in any of these. It also fails if every rule still holds without one of the precautions, since that
one would then be there for nothing.
"""
import sys
from itertools import product

# The places on the disk. FREE is where the old filesystem has nothing, NAME the first sector, which has the change's name
# in a note, START the rest of the first MiB, A and B others that the filesystem uses, T1 and T2 the two halves of the table,
# and MARK what tells of something that was there before. Each has "old", "new", "note" or "torn". A sector isn't torn.
FREE, NAME, START, A, B, T1, T2, MARK = range(8)
OLD, NEW = ("old",) * 8, ("new",) * 8
KEEP = ("keep",)
# The server starts again, and looks at the disk and the journal.
LOOK = ("look",)


def write(place, what):
    return ("write", place, what)


def record(what):
    return ("record", what)


class Server:
    """What the server does for a kind of change, without some of its precautions."""

    def __init__(self, kind, without=()):
        self.kind, self.without = kind, without

    def keep(self, why):
        """Has the disk keep what was written, as a precaution that can be left out."""
        return () if why in self.without else (KEEP,)

    def noting(self):
        if "note" in self.without:
            return ()
        return (write(NAME, "note"), *self.keep("keep the name first"), write(START, "note"), *self.keep("keep after the note"))

    def starting(self, what):
        return (write(START, what), *self.keep("keep before the name's place"), write(NAME, what))

    def table(self, disk, what):
        first, last = (T1, T2) if disk[T1] == "torn" and "torn half first" not in self.without else (T2, T1)
        return (write(first, what), *self.keep("keep between halves"), write(last, what))

    def last_step(self, disk, what):
        """What was held back, or what was there, goes to the disk."""
        done = record("done" if what == "new" else "not done")
        end = (*self.keep("keep before the outcome"), done)
        if self.kind == "table":
            return (*self.table(disk, what), write(MARK, what), *end)
        others = (write(MARK, what), write(A, what), write(B, what), *self.table(disk, what))
        return (*self.noting(), *others, *self.keep("keep before the start"), *self.starting(what), *end)

    def stretches(self):
        if self.kind == "format":  # The tool writes all over the part.
            return (((A, B), 1),)
        return (((A,), 1), ((B,), 2))

    def erasing(self, after):
        """What is left of a change that erases, once the disk has the first `after` stretches. A record of ("erasing", most,
        safe) has the most stretches that may have been written, and those that the disk has."""
        steps = ()
        for places, n in self.stretches():
            if n > after:
                ahead = () if "record before writing" in self.without else (record(("erasing", n, n - 1)),)
                writes = tuple(write(place, "new") for place in places)
                steps += (*ahead, *writes, *self.keep("keep before saying how far"), record(("erasing", n, n)))
        belongs = () if "record what belongs there" in self.without else (record("starting"),)
        return (*steps, *belongs, *self.ending())

    def ending(self):
        return (*self.starting("new"), *self.keep("keep before the outcome"), ("read back",), record("done"))

    def noted(self):
        """The note, and then what marked the disk before."""
        marks = (write(MARK, "new"),)
        if "marks after the note" in self.without:
            return (*marks, *self.noting())
        return (*self.noting(), *marks)

    def begins(self):
        if self.kind in ("image", "format"):
            return (record(("erasing", 0, 0)), *self.noted(), *self.erasing(0))
        kept = self.keep("keep before the blocks are recorded")
        return (record("begun"), write(FREE, "new"), *kept, record("ready"), ("last step",))

    def goes_on(self, disk, journal):
        """What can happen to a change that the server finds in the journal as it starts."""
        if journal == "begun":
            return [(record("not done"),)]
        if journal == "ready":
            return [self.last_step(disk, "new"), self.last_step(disk, "old")]
        if journal == "starting":
            return [self.ending()]
        if isinstance(journal, tuple):
            _, most, safe = journal
            # An old sector can be the same as a new one, so it only tells whether it is the note.
            if most == 0 and disk[NAME] != "note":
                return [(record("not done"),)]
            # What marked the disk before is taken out again, as it isn't told of.
            return [(*(self.noted() if most == 0 else (write(MARK, "new"),)), *self.erasing(safe))]
        return []


def broken(kind, disk, journal):
    """The rule that is broken, if the power failed and this is what the disk and the journal have."""
    fs, halves = disk[NAME:B + 1], (disk[T1], disk[T2])
    erases = kind in ("image", "format")
    if not erases and halves == ("torn", "torn"):
        return "one half of the table is whole"
    if journal in ("none", "begun", "not done") and disk[NAME:] != OLD[NAME:]:
        return "until the last step, and once it is not done, the disk is as it was"
    if journal == "done":
        places = {"table": (FREE, T1, T2, MARK), "resize": range(8)}.get(kind, (NAME, START, A, B, MARK))
        if any(disk[place] != "new" for place in places):
            return "what is done is on the disk"
    # A filesystem is known by its first sector or by one soon after it, as NTFS and ext4 are.
    marks = [disk[START]] if disk[NAME] == "note" else [disk[NAME]]
    for what in marks:
        if kind != "table" and what in ("old", "new"):
            if any(place != what for place in fs[len(fs) - 3 if disk[NAME] == "note" else 0:]):
                return "what is half changed is not taken for whole"
            if kind == "resize" and (disk[T2] if disk[T1] == "torn" else disk[T1]) != what:
                return "a filesystem that looks whole is of the size that the table says"
    if isinstance(journal, tuple):
        _, most, safe = journal
        for n, place in ((1, A), (1 if kind == "format" else 2, B)):
            if n > most and disk[place] != "old":
                return "no more was written over than the journal says"
            if n <= safe and disk[place] != "new":
                return "the disk has what the journal says that it has"
        if most > 0 and disk[NAME] != "note":
            return "the disk has what the journal says that it has"
        if most == 0 and disk[NAME] != "note" and disk[NAME:] != OLD[NAME:]:
            return "what was erased says so"
    return None


def after_cut(disk, pending):
    """Each state that the disk can be in after the power failed."""
    def ways(place, writes):
        # What is written again as it is there already can't be torn.
        whole = place == NAME or all(what == disk[place] for what in writes)
        return {disk[place], *writes} | (set() if whole else {"torn"})
    for chosen in product(*(ways(place, writes) for place, writes in pending)):
        now = list(disk)
        for (place, _), what in zip(pending, chosen):
            now[place] = what
        yield tuple(now)


def as_read(disk, pending):
    """What a program reads, which is what was last written, whether or not the disk has kept it."""
    now = list(disk)
    for place, writes in pending:
        now[place] = writes[-1]
    return tuple(now)


def check(kind, without=()):
    """How many states there are, how they end, and the first rule that is broken."""
    server = Server(kind, without)
    start = (OLD, (), "none", server.begins())
    seen, todo, ends = {start}, [start], set()

    def add(*state):
        if state not in seen:
            seen.add(state)
            todo.append(state)

    again = (*server.keep("keep at the start"), LOOK)
    while todo:
        disk, pending, journal, steps = todo.pop()
        journals = {journal}
        if steps and steps[0][0] == "record":
            journals.add(steps[0][1])  # It was sent, and its answer was lost.
        for has in journals:
            for kept in after_cut(disk, pending):
                if rule := broken(kind, kept, has):
                    return len(seen), ends, rule
                add(kept, (), has, again)
            add(disk, pending, has, again)  # The program ended, and the power didn't fail.
        if not steps:
            ends.add(journal)
            continue
        step, rest = steps[0], steps[1:]
        if step[0] == "write":
            writes = dict(pending)
            writes[step[1]] = tuple(dict.fromkeys((*(what for what in writes.get(step[1], ()) if what != step[2]), step[2])))
            add(disk, tuple(sorted(writes.items())), journal, rest)
        elif step[0] == "keep":
            add(as_read(disk, pending), (), journal, rest)
        elif step[0] == "record":
            add(disk, pending, step[1], rest)
            if step[1] == "begun":  # The person stops it, or the tool can't do it.
                add(disk, pending, step[1], (record("not done"),))
        elif step[0] == "read back":
            read = as_read(disk, pending)
            if any(read[place] != "new" for place in (NAME, START, A, B)):
                return len(seen), ends, "what is read back is what was to be written"
            add(disk, pending, journal, rest)
        elif step[0] == "last step":
            add(disk, pending, journal, server.last_step(as_read(disk, pending), "new"))
        else:
            ways = server.goes_on(as_read(disk, pending), journal)
            for on in ways:
                add(disk, pending, journal, on)
            if not ways:
                ends.add(journal)
    return len(seen), ends, None


PREPARED = ["torn half first", "keep between halves", "keep before the blocks are recorded", "keep before the outcome"]
NOTE = ["note", "keep the name first", "keep after the note", "keep before the name's place"]
ERASES = ["marks after the note", "record before writing", "keep before saying how far",
          "record what belongs there", "keep before the outcome"]
PRECAUTIONS = {
    # With a note, writing it has the disk keep the rest.
    "table": [*PREPARED, "keep at the start"],
    "resize": [*PREPARED, *NOTE, "keep before the start"],
    "image": [*NOTE, *ERASES],
    "format": [*NOTE, *ERASES],
}


def main():
    wrong = 0
    for kind, precautions in PRECAUTIONS.items():
        states, ends, rule = check(kind)
        print(f"{kind}: {states} states: {'BROKEN: ' + rule if rule else 'every rule holds'}")
        wrong += rule is not None or not {"done", "not done"} <= ends
        for left_out in precautions:
            rule = check(kind, (left_out,))[2]
            print(f"  without '{left_out}': {rule or 'NOTHING BREAKS'}")
            wrong += rule is None
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
