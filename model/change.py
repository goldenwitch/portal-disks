#!/usr/bin/env python3
# SPDX-License-Identifier: BUSL-1.1
"""Goes through every way that a change to a disk can go, and checks what design/changes.md says of it.

The power can fail before and after each thing that the server does. The disk then has any of the writes since it last kept
everything, and any of them can be torn, which is half old and half new. The journal then has what was last sent to it, or not.
Afterwards the person chooses anything that they can. The program ends with an error if a rule is broken in any of
these, and also if leaving out one of the precautions breaks none, since it would then be there for nothing.
"""
import sys
from itertools import product

# The places on the disk. FREE is where the old filesystem has nothing, NAME the first sector, which has the change's name
# in a note, START the rest of the first MiB, A and B others that it uses, and T1 and T2 the two halves of the table. Each has
# "old", "new", "note" or "torn". A sector isn't torn.
FREE, NAME, START, A, B, T1, T2 = range(7)
OLD = ("old",) * 7
KEEP = ("keep",)


def write(place, what):
    return ("write", place, what)


def record(what):
    return ("record", what)


def table(disk, what, without):
    """Writes the halves of the table one after the other, and first one that isn't whole."""
    first, last = (T1, T2) if disk[T1] == "torn" else (T2, T1)
    if "torn half first" in without:
        first, last = T2, T1
    between = () if "keep between halves" in without else (KEEP,)
    return (write(first, what), *between, write(last, what))


def noting(without):
    """Puts the note there, its name first, before anything else is written."""
    if "note" in without:
        return ()
    named = () if "keep the name first" in without else (KEEP,)
    noted = () if "keep after the note" in without else (KEEP,)
    return (write(NAME, "note"), *named, write(START, "note"), *noted)


def starting(what, without):
    """Writes what belongs in the note's place, the name's last."""
    before = () if "keep before the start" in without else (KEEP,)
    named = () if "keep before the name's place" in without else (KEEP,)
    return (*before, write(START, what), *named, write(NAME, what))


def last_step(disk, what, kind, without):
    """What was held back, or what was there, goes to the disk."""
    done = record("done" if what == "new" else "not done")
    end = () if "keep before the outcome" in without else (KEEP,)
    if kind == "table":
        return (*table(disk, what, without), *end, done)
    others = (write(A, what), write(B, what), *table(disk, what, without))
    return (*noting(without), *others, *starting(what, without), *end, done)


def prepared(kind, without):
    kept = () if "keep before the blocks are recorded" in without else (KEEP,)
    return (record("begun"), write(FREE, "new"), *kept, record("ready"), ("last step", "new"))


def erasing(kind, without):
    """A disk image of two stretches, A and B, and the start. A record of ("erasing", most, safe) has the most that may have
    been written, and what the disk has for certain."""
    def stretch(n, place):
        ahead = () if "record before writing" in without else (record(("erasing", n, n - 1)),)
        kept = () if "keep before saying how far" in without else (KEEP,)
        return (*ahead, write(place, "new"), *kept, record(("erasing", n, n)))
    end = () if "keep before the outcome" in without else (KEEP,)
    # What it wrote is on the disk before the last record, so there is nothing more to keep before the start.
    return (record(("erasing", 0, 0)), *noting(without), *stretch(1, A), *stretch(2, B),
            *starting("new", without)[1:], *end, record("done"))


def goes_on(kind, disk, journal, without):
    """What can happen to a change that the server finds in the journal as it starts."""
    if journal == "begun":
        return [(record("not done"),)]
    if journal == "ready":
        return [last_step(disk, "new", kind, without), last_step(disk, "old", kind, without)]
    if isinstance(journal, tuple):
        if disk[NAME] == "old":  # The note never came to the disk, so nothing was erased.
            return [(record("not done"),)]
        if disk[NAME] == "new":  # All of it is there.
            return [(record("done"),)]
        steps = erasing(kind, without)
        at = steps.index(record(("erasing", journal[2], journal[2]))) + 1
        return [(*noting(without), *(steps[at:] if journal[2] else steps[1 + len(noting(without)):]))]
    return []


def broken(kind, disk, journal):
    """The rule that a disk breaks, if the power failed and this is what it and the journal have."""
    fs, halves = disk[NAME:B + 1], (disk[T1], disk[T2])
    if kind != "erase" and halves == ("torn", "torn"):
        return "one half of the table is whole"
    if journal in ("none", "begun", "not done") and (fs != OLD[NAME:B + 1] or disk[T1] != "old" or disk[T2] != "old"):
        return "until the last step, and once it is not done, the disk is as it was"
    if journal == "done" and kind == "table" and (disk[FREE], *halves) != ("new",) * 3:
        return "what is done is on the disk"
    if journal == "done" and kind == "resize" and disk != ("new",) * 7:
        return "what is done is on the disk"
    if journal == "done" and kind == "erase" and fs != ("new",) * 4:
        return "what is done is on the disk"
    # A filesystem is known by its first sector or by one soon after it, as NTFS and ext4 are.
    for mark in (disk[NAME], disk[START]):
        if kind != "table" and mark in ("old", "new"):
            if (disk[A], disk[B]) != (mark, mark):
                return "what is half changed is not taken for whole"
            if kind == "resize" and (disk[T2] if disk[T1] == "torn" else disk[T1]) != mark:
                return "a filesystem that looks whole is of the size that the table says"
    if kind == "erase" and journal != "done" and disk[NAME] == "old" and fs != OLD[NAME:B + 1]:
        return "what was erased says so"
    if kind == "erase" and disk[NAME] == "new" and fs != ("new",) * 4:
        return "what is half changed is not taken for whole"
    if isinstance(journal, tuple):
        for n, place in ((1, A), (2, B)):
            if n > journal[1] and disk[place] != "old":
                return "no more was written over than the journal says"
            if n <= journal[2] and disk[place] != "new":
                return "the disk has what the journal says that it has"
    return None


def after_cut(disk, pending):
    """Each state that the disk can be in after the power failed."""
    each = [{disk[place], *writes} | (set() if place == NAME else {"torn"}) for place, writes in pending]
    for chosen in product(*each):
        now = list(disk)
        for (place, _), what in zip(pending, chosen):
            now[place] = what
        yield tuple(now)


def check(kind, without=()):
    """How many states there are, how they end, and the first rule that is broken."""
    start = (OLD, (), "none", (erasing if kind == "erase" else prepared)(kind, without))
    seen, todo, ends = {start}, [start], set()

    def add(state):
        if state not in seen:
            seen.add(state)
            todo.append(state)

    while todo:
        disk, pending, journal, steps = todo.pop()
        journals = {journal}
        if steps and steps[0][0] == "record":
            journals.add(steps[0][1])  # It was sent, and its answer was lost.
        for kept in after_cut(disk, pending):
            for has in journals:
                if rule := broken(kind, kept, has):
                    return len(seen), ends, rule
                # The server starts again.
                for on in goes_on(kind, kept, has, without):
                    add((kept, (), has, on))
        if not steps:
            ends.add(journal)
            continue
        step, rest = steps[0], steps[1:]
        if step[0] == "write":
            writes = dict(pending)
            writes[step[1]] = tuple(dict.fromkeys((*writes.get(step[1], ()), step[2])))
            add((disk, tuple(sorted(writes.items())), journal, rest))
        elif step[0] == "keep":
            now = list(disk)
            for place, writes in pending:
                now[place] = writes[-1]
            add((tuple(now), (), journal, rest))
        elif step[0] == "record":
            add((disk, pending, step[1], rest))
            if step[1] == "begun":  # The person stops it, or the tool can't do it.
                add((disk, pending, step[1], (record("not done"),)))
        else:
            now = list(disk)
            for place, writes in pending:
                now[place] = writes[-1]
            add((disk, pending, journal, last_step(tuple(now), step[1], kind, without)))
    return len(seen), ends, None


PRECAUTIONS = {
    "table": ["torn half first", "keep between halves", "keep before the blocks are recorded", "keep before the outcome"],
    "resize": ["note", "keep after the note", "keep before the start", "torn half first", "keep between halves",
               "keep before the blocks are recorded", "keep before the outcome"],
    "erase": ["note", "keep the name first", "keep after the note", "keep before the name's place", "record before writing", "keep before saying how far", "keep before the outcome"],
}


def main():
    wrong = 0
    for kind, precautions in PRECAUTIONS.items():
        states, ends, rule = check(kind)
        print(f"{kind}: {states} states, ends {', '.join(sorted(ends))}: {'BROKEN: ' + rule if rule else 'every rule holds'}")
        wrong += rule is not None or "done" not in ends or "not done" not in ends
        for left_out in precautions:
            rule = check(kind, (left_out,))[2]
            print(f"  without '{left_out}': {rule or 'NOTHING BREAKS'}")
            wrong += rule is None
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
