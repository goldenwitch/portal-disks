// SPDX-License-Identifier: BUSL-1.1
//! Writes a change to a disk in the order that `design/changes.md` gives, so that one that is cut off anywhere can be finished
//! or reversed.

use std::io;

use sha2::{Digest, Sha256};

use crate::bytes::{Bytes, u64_at};
use crate::journal::{Journal, Name};

const MIB: u64 = 1 << 20;

/// What is written whole or not at all.
pub(crate) const SECTOR: usize = 512;

/// How much of a disk image is told to the journal at a time.
pub(crate) const STRETCH: u64 = 16 * MIB;

/// The first bytes of a note, before the change's name.
pub(crate) const NOTE: &[u8; 32] = b"Portal Disks: changed in part.\r\n";

/// A disk to change.
pub(crate) trait Device: Bytes + Send + Sync {
    fn write_at(&self, bytes: &[u8], at: u64) -> io::Result<()>;
    /// Has the disk keep all that was written, past its own memory.
    fn keep(&self) -> io::Result<()>;
    /// Reads from the disk itself, and not from the system's memory.
    fn read_back(&self, into: &mut [u8], at: u64) -> io::Result<()>;
    /// Has the system forget what it read, which can be from before something else wrote to it.
    fn forget(&self) -> io::Result<()> {
        Ok(())
    }
}

/// What is in a place on the disk, before the change and after it. A place starts at a sector and has whole ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) at: u64,
    pub(crate) old: Vec<u8>,
    pub(crate) new: Vec<u8>,
}

/// All that a last step writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Step {
    /// Where the note goes, which is the start of the filesystem that is changed. None of a change to the table alone.
    pub(crate) start: Option<Piece>,
    pub(crate) others: Vec<Piece>,
    /// The two halves of the table, if it changes.
    pub(crate) halves: Option<[Piece; 2]>,
    /// Whether the first half was whole before the change. One that wasn't doesn't count as it was.
    pub(crate) first_was_whole: bool,
    /// What marks something that was there. With no note, it is written after the table.
    pub(crate) marks: Vec<Piece>,
}

/// Which of the two a last step writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    Finish,
    Reverse,
}

/// A record of a change in the journal. The last one is its state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Record {
    /// What was asked for, which the engine doesn't read.
    Begun(Vec<u8>),
    Ready(Step),
    /// What was asked for, and where the change erases.
    Erasing {
        asked: Vec<u8>,
        from: u64,
        length: u64,
    },
    /// The server may write as far as this.
    Most(u64),
    /// The disk has it as far as this, and the digest of what came since the last of these.
    Safe(u64, [u8; 32]),
    /// All else is there, and this belongs in the note's place.
    Belongs(Vec<u8>),
    /// The first MiB of a disk image, which isn't on the disk until the end.
    First(Vec<u8>),
    Done(Vec<u8>),
    /// And why.
    NotDone(Vec<u8>),
    /// Why it went no further, for now.
    Stopped(Vec<u8>),
}

/// Why a change went no further.
#[derive(Debug)]
pub(crate) enum Stopped {
    Journal(io::Error),
    Disk {
        error: io::Error,
        at: u64,
    },
    /// What is there is neither what was there nor what belongs there.
    Disturbed {
        at: u64,
    },
    /// What was read back isn't what was written.
    Differs {
        at: u64,
    },
}

fn at(at: u64) -> impl Fn(io::Error) -> Stopped {
    move |error| Stopped::Disk { error, at }
}

pub(crate) fn tell(journal: &dyn Journal, name: Name, record: &Record) -> Result<(), Stopped> {
    journal
        .add(name, &record.to_bytes())
        .map_err(Stopped::Journal)
}

/// The note, as large as the place that it is in.
fn note(name: Name, length: usize) -> Vec<u8> {
    let mut note = [&NOTE[..], &name.0].concat();
    note.resize(length, 0);
    note
}

/// The change that a note at the start of `bytes` is of.
pub(crate) fn noted(bytes: &[u8]) -> Option<Name> {
    let name = bytes.strip_prefix(NOTE)?.first_chunk()?;
    Some(Name(*name))
}

/// Puts the note at `from`, its first sector before the rest.
fn put_note(disk: &dyn Device, name: Name, from: u64, length: usize) -> Result<(), Stopped> {
    let note = note(name, length);
    let (first, rest) = note.split_at(SECTOR.min(length));
    disk.write_at(first, from)
        .and_then(|()| disk.keep())
        .map_err(at(from))?;
    disk.write_at(rest, from + first.len() as u64)
        .and_then(|()| disk.keep())
        .map_err(at(from))
}

/// Writes what belongs in the note's place, its first sector last.
fn put_start(disk: &dyn Device, from: u64, bytes: &[u8]) -> Result<(), Stopped> {
    let (first, rest) = bytes.split_at(SECTOR.min(bytes.len()));
    disk.write_at(rest, from + first.len() as u64)
        .and_then(|()| disk.keep())
        .map_err(at(from))?;
    disk.write_at(first, from)
        .and_then(|()| disk.keep())
        .map_err(at(from))
}

impl Piece {
    fn way(&self, way: Way) -> &[u8] {
        match way {
            Way::Finish => &self.new,
            Way::Reverse => &self.old,
        }
    }

    fn write(&self, disk: &dyn Device, way: Way) -> Result<(), Stopped> {
        disk.write_at(self.way(way), self.at).map_err(at(self.at))
    }

    /// Whether the disk has all of `bytes` in its place. One that can't be read doesn't.
    fn has(&self, disk: &dyn Device, bytes: &[u8]) -> bool {
        let mut now = vec![0; bytes.len()];
        disk.read_at(&mut now, self.at).is_ok() && now == bytes
    }

    /// Whether the disk has the new, where that isn't the same as the old.
    fn is_written(&self, disk: &dyn Device) -> bool {
        self.old != self.new && self.has(disk, &self.new)
    }

    /// Finds a sector that is neither the old, the new nor `also`.
    fn undisturbed(&self, disk: &dyn Device, also: &[u8]) -> Result<(), Stopped> {
        let mut now = [0; SECTOR];
        for from in (0..self.new.len()).step_by(SECTOR) {
            let at = self.at + from as u64;
            // A power failure can leave one that can't be read, and it is to be written.
            if disk.read_at(&mut now, at).is_err() {
                continue;
            }
            let is = |bytes: &[u8]| {
                bytes
                    .get(from..from + SECTOR)
                    .is_some_and(|bytes| bytes == now)
            };
            if !is(&self.old) && !is(&self.new) && !is(also) {
                return Err(Stopped::Disturbed { at });
            }
        }
        Ok(())
    }
}

impl Step {
    fn pieces(&self) -> impl Iterator<Item = &Piece> {
        self.others
            .iter()
            .chain(&self.marks)
            .chain(self.halves.iter().flatten())
    }

    /// Whether the half of the table that a system goes by has the change, so that someone can have used what it made. That is the first,
    /// unless it isn't whole.
    pub(crate) fn is_shown(&self, disk: &dyn Device) -> bool {
        self.halves.as_ref().is_some_and(|[first, second]| {
            let is_as_it_was = self.first_was_whole && first.has(disk, &first.old);
            first.is_written(disk) || !is_as_it_was && second.is_written(disk)
        })
    }

    /// Whether all of it was written, and only the journal doesn't know. What it changed can have been used since.
    pub(crate) fn is_complete(&self, disk: &dyn Device, name: Name) -> bool {
        let Some(start) = &self.start else {
            return self.pieces().all(|piece| piece.has(disk, &piece.new));
        };
        let mut first = [0; SECTOR];
        // What belongs in the note's place comes after all else, and its first sector last.
        disk.read_at(&mut first, start.at).is_ok()
            && noted(&first) != Some(name)
            && match &self.halves {
                Some(halves) if halves.iter().all(|half| half.old != half.new) => {
                    halves.iter().all(|half| half.is_written(disk))
                }
                _ => self
                    .pieces()
                    .chain([start])
                    .all(|piece| piece.has(disk, &piece.new)),
            }
    }

    /// Checks that nothing else wrote where this writes.
    pub(crate) fn undisturbed(&self, disk: &dyn Device, name: Name) -> Result<(), Stopped> {
        self.pieces()
            .try_for_each(|piece| piece.undisturbed(disk, &[]))?;
        let start = self.start.as_ref();
        start.map_or(Ok(()), |start| {
            start.undisturbed(disk, &note(name, start.new.len()))
        })
    }

    /// Writes all of it, one way or the other. Stopped anywhere, it can be done again, either way.
    pub(crate) fn write(&self, disk: &dyn Device, name: Name, way: Way) -> Result<(), Stopped> {
        // What a program wrote that ended meanwhile can be read, though the disk doesn't have it yet.
        disk.keep().map_err(at(0))?;
        if let Some(start) = &self.start {
            put_note(disk, name, start.at, start.new.len())?;
            self.marks
                .iter()
                .try_for_each(|piece| piece.write(disk, way))?;
        }
        self.others
            .iter()
            .try_for_each(|piece| piece.write(disk, way))?;
        if let Some([first, second]) = &self.halves {
            // One that isn't whole goes first, or there could be a time at which neither is.
            let is_whole =
                first.has(disk, &first.new) || self.first_was_whole && first.has(disk, &first.old);
            let order = if is_whole {
                [second, first]
            } else {
                [first, second]
            };
            order[0].write(disk, way)?;
            disk.keep().map_err(at(order[0].at))?;
            order[1].write(disk, way)?;
        }
        if let Some(start) = &self.start {
            disk.keep().map_err(at(start.at))?;
            return put_start(disk, start.at, start.way(way));
        }
        self.marks
            .iter()
            .try_for_each(|piece| piece.write(disk, way))?;
        disk.keep().map_err(at(0))
    }
}

/// How far a change that erases has come, by the journal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Far {
    pub(crate) most: u64,
    pub(crate) safe: u64,
    /// Each stretch by its end, with its digest.
    pub(crate) stretches: Vec<(u64, [u8; 32])>,
}

/// A change that writes over a part or a disk from the start. The first MiB is held back, and written last.
pub(crate) struct Erasing<'a> {
    disk: &'a dyn Device,
    journal: &'a dyn Journal,
    name: Name,
    /// Where on the disk it is.
    from: u64,
    length: u64,
    far: Far,
}

/// How much is held back at the start.
pub(crate) fn held(length: u64) -> u64 {
    length.min(MIB)
}

impl<'a> Erasing<'a> {
    /// Begins, once the journal has it. `clear` is what else is written with zeros, as places on the disk: the marks of what was
    /// there.
    pub(crate) fn begin(
        disk: &'a dyn Device,
        journal: &'a dyn Journal,
        name: Name,
        (from, length): (u64, u64),
        asked: Vec<u8>,
        clear: &[(u64, u64)],
    ) -> Result<Self, Stopped> {
        tell(
            journal,
            name,
            &Record::Erasing {
                asked,
                from,
                length,
            },
        )?;
        let erasing = Self {
            disk,
            journal,
            name,
            from,
            length,
            far: Far::default(),
        };
        erasing.note(clear)?;
        Ok(erasing)
    }

    fn note(&self, clear: &[(u64, u64)]) -> Result<(), Stopped> {
        put_note(self.disk, self.name, self.from, held(self.length) as usize)?;
        for &(place, length) in clear {
            self.disk
                .write_at(&vec![0; length as usize], place)
                .map_err(at(place))?;
        }
        self.disk.keep().map_err(at(self.from))
    }

    /// Goes on with one that was cut off; none if nothing was erased, as the note never came to the disk.
    pub(crate) fn again(
        disk: &'a dyn Device,
        journal: &'a dyn Journal,
        name: Name,
        (from, length): (u64, u64),
        far: Far,
        clear: &[(u64, u64)],
    ) -> Result<Option<Self>, Stopped> {
        disk.keep().map_err(at(from))?;
        let mut first = [0; SECTOR];
        disk.read_at(&mut first, from).map_err(at(from))?;
        if noted(&first) != Some(name) {
            return if far.most == 0 {
                Ok(None)
            } else {
                Err(Stopped::Disturbed { at: from })
            };
        }
        let erasing = Self {
            disk,
            journal,
            name,
            from,
            length,
            far,
        };
        if erasing.far.safe == 0 {
            erasing.note(clear)?;
        }
        Ok(Some(erasing))
    }

    /// The same, with another way to the journal.
    pub(crate) fn with<'b>(self, journal: &'b dyn Journal) -> Erasing<'b>
    where
        'a: 'b,
    {
        Erasing {
            disk: self.disk,
            journal,
            name: self.name,
            from: self.from,
            length: self.length,
            far: self.far,
        }
    }

    /// Tells the journal that it may be written as far as `most`, before anything is.
    pub(crate) fn allow(&mut self, most: u64) -> Result<(), Stopped> {
        if most > self.far.most {
            tell(self.journal, self.name, &Record::Most(most))?;
            self.far.most = most;
        }
        Ok(())
    }

    /// Writes the next stretch, which starts where the last one ended. What is in the first MiB is for `end`.
    pub(crate) fn stretch(&mut self, bytes: &[u8]) -> Result<(), Stopped> {
        let from = self.far.safe;
        let end = from + bytes.len() as u64;
        self.allow(end)?;
        let skipped = held(self.length)
            .saturating_sub(from)
            .min(bytes.len() as u64);
        let place = self.from + from + skipped;
        self.disk
            .write_at(&bytes[skipped as usize..], place)
            .map_err(at(place))?;
        self.disk.keep().map_err(at(place))?;
        let digest = Sha256::digest(bytes).into();
        tell(self.journal, self.name, &Record::Safe(end, digest))?;
        self.far.safe = end;
        self.far.stretches.push((end, digest));
        Ok(())
    }

    /// Compares all that was written with the digests, but for the first MiB, which is `start`.
    fn read_back(&self, start: &[u8]) -> Result<(), Stopped> {
        let mut from = 0;
        for &(end, digest) in &self.far.stretches {
            let mut sum = Sha256::new();
            let mut at_now = from;
            while at_now < end {
                let known = start.get(at_now as usize..).filter(|rest| !rest.is_empty());
                let piece = (end - at_now).min(MIB);
                if let Some(known) = known {
                    let piece = known.len().min(piece as usize);
                    sum.update(&known[..piece]);
                    at_now += piece as u64;
                    continue;
                }
                let mut bytes = vec![0; piece as usize];
                let place = self.from + at_now;
                self.disk.read_back(&mut bytes, place).map_err(at(place))?;
                sum.update(&bytes);
                at_now += piece;
            }
            if <[u8; 32]>::from(sum.finalize()) != digest {
                return Err(Stopped::Differs {
                    at: self.from + from,
                });
            }
            from = end;
        }
        Ok(())
    }

    /// Has the journal know that the disk has the image only as far as the stretch that starts at `from`. It is gone on with from there.
    fn forget_from(&self, from: u64) -> Result<(), Stopped> {
        let before = self.far.stretches.iter().find(|(end, _)| *end == from);
        let digest = before.map_or_else(|| Sha256::digest([]).into(), |(_, digest)| *digest);
        tell(self.journal, self.name, &Record::Safe(from, digest))
    }

    /// Ends it: checks what was written, and writes what belongs in the note's place.
    pub(crate) fn end(self, start: &[u8]) -> Result<(), Stopped> {
        // What a tool wrote isn't kept yet.
        self.disk.keep().map_err(at(self.from))?;
        if let Err(stopped) = self.read_back(start) {
            if let Stopped::Differs { at } = stopped {
                self.forget_from(at - self.from)?;
            }
            return Err(stopped);
        }
        // Past the end of a short disk image is what was there, which the note took the place of. It has no use now.
        let mut belongs = start.to_vec();
        belongs.resize(held(self.length) as usize, 0);
        tell(self.journal, self.name, &Record::Belongs(belongs.clone()))?;
        belong(self.disk, self.from, &belongs)
    }
}

/// Checks that nothing else wrote in the note's place.
pub(crate) fn belongs_there(
    disk: &dyn Device,
    name: Name,
    from: u64,
    belongs: &[u8],
) -> Result<(), Stopped> {
    let piece = Piece {
        at: from,
        old: belongs.to_vec(),
        new: belongs.to_vec(),
    };
    piece.undisturbed(disk, &note(name, belongs.len()))
}

/// Writes what belongs in the note's place, and reads it back.
pub(crate) fn belong(disk: &dyn Device, from: u64, belongs: &[u8]) -> Result<(), Stopped> {
    disk.keep().map_err(at(from))?;
    put_start(disk, from, belongs)?;
    let mut back = vec![0; belongs.len()];
    disk.read_back(&mut back, from).map_err(at(from))?;
    if back == belongs {
        Ok(())
    } else {
        Err(Stopped::Differs { at: from })
    }
}

/// Reads records one field after another.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn number(&mut self) -> Option<u64> {
        let (number, rest) = self.0.split_at_checked(8)?;
        self.0 = rest;
        Some(u64_at(number, 0))
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let length = usize::try_from(self.number()?).ok()?;
        let (bytes, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(bytes.to_vec())
    }

    fn piece(&mut self) -> Option<Piece> {
        let (at, old, new) = (self.number()?, self.bytes()?, self.bytes()?);
        (old.len() == new.len() && new.len().is_multiple_of(SECTOR)).then_some(Piece {
            at,
            old,
            new,
        })
    }

    fn pieces(&mut self) -> Option<Vec<Piece>> {
        let count = self.number()?;
        (0..count).map(|_| self.piece()).collect()
    }
}

fn number(into: &mut Vec<u8>, number: u64) {
    into.extend(number.to_le_bytes());
}

fn bytes(into: &mut Vec<u8>, bytes: &[u8]) {
    number(into, bytes.len() as u64);
    into.extend(bytes);
}

fn pieces<'a>(into: &mut Vec<u8>, pieces: impl ExactSizeIterator<Item = &'a Piece>) {
    number(into, pieces.len() as u64);
    for piece in pieces {
        number(into, piece.at);
        bytes(into, &piece.old);
        bytes(into, &piece.new);
    }
}

impl Record {
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut to = Vec::new();
        match self {
            Self::Begun(asked) => {
                to.push(1);
                bytes(&mut to, asked);
            }
            Self::Ready(step) => {
                to.push(2);
                pieces(&mut to, step.start.as_slice().iter());
                pieces(&mut to, step.others.iter());
                pieces(
                    &mut to,
                    step.halves.as_ref().map_or(&[][..], |halves| halves).iter(),
                );
                pieces(&mut to, step.marks.iter());
                number(&mut to, step.first_was_whole.into());
            }
            Self::Erasing {
                asked,
                from,
                length,
            } => {
                to.push(3);
                bytes(&mut to, asked);
                number(&mut to, *from);
                number(&mut to, *length);
            }
            Self::Most(most) => {
                to.push(4);
                number(&mut to, *most);
            }
            Self::Safe(safe, digest) => {
                to.push(5);
                number(&mut to, *safe);
                bytes(&mut to, digest);
            }
            Self::Belongs(belongs) => {
                to.push(6);
                bytes(&mut to, belongs);
            }
            Self::Done(said) => {
                to.push(7);
                bytes(&mut to, said);
            }
            Self::NotDone(why) => {
                to.push(8);
                bytes(&mut to, why);
            }
            Self::Stopped(why) => {
                to.push(10);
                bytes(&mut to, why);
            }
            Self::First(first) => {
                to.push(9);
                bytes(&mut to, first);
            }
        }
        to
    }

    pub(crate) fn from_bytes(from: &[u8]) -> Option<Self> {
        let (kind, rest) = from.split_first()?;
        let mut fields = Fields(rest);
        let record = match kind {
            1 => Self::Begun(fields.bytes()?),
            2 => {
                let (mut start, others) = (fields.pieces()?, fields.pieces()?);
                let halves = match fields.pieces()? {
                    none if none.is_empty() => None,
                    halves => Some(halves.try_into().ok()?),
                };
                Self::Ready(Step {
                    start: start.pop(),
                    others,
                    halves,
                    marks: fields.pieces()?,
                    first_was_whole: fields.number()? == 1,
                })
            }
            3 => Self::Erasing {
                asked: fields.bytes()?,
                from: fields.number()?,
                length: fields.number()?,
            },
            4 => Self::Most(fields.number()?),
            5 => Self::Safe(fields.number()?, fields.bytes()?.try_into().ok()?),
            6 => Self::Belongs(fields.bytes()?),
            7 => Self::Done(fields.bytes()?),
            8 => Self::NotDone(fields.bytes()?),
            9 => Self::First(fields.bytes()?),
            10 => Self::Stopped(fields.bytes()?),
            _ => return None,
        };
        fields.0.is_empty().then_some(record)
    }
}

/// Where a change is, by its records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Begun {
        asked: Vec<u8>,
    },
    Ready {
        asked: Vec<u8>,
        step: Step,
    },
    Erasing {
        asked: Vec<u8>,
        from: u64,
        length: u64,
        far: Far,
        belongs: Option<Vec<u8>>,
    },
    Done {
        asked: Vec<u8>,
        said: Vec<u8>,
    },
    NotDone {
        asked: Vec<u8>,
        why: Vec<u8>,
    },
}

impl State {
    /// The state that the records say; none if they are no change's.
    pub(crate) fn of(records: &[Vec<u8>]) -> Option<Self> {
        let mut state = None;
        for record in records {
            let record = Record::from_bytes(record)?;
            if matches!(record, Record::Stopped(_)) {
                continue;
            }
            state = Some(match (state, record) {
                // Once it is over, it stays so. One that comes late, from a session that was lost, changes nothing.
                (Some(over @ (Self::Done { .. } | Self::NotDone { .. })), _) => over,
                (None, Record::Begun(asked)) => Self::Begun { asked },
                (
                    None,
                    Record::Erasing {
                        asked,
                        from,
                        length,
                    },
                ) => Self::Erasing {
                    asked,
                    from,
                    length,
                    far: Far::default(),
                    belongs: None,
                },
                // The first one can be there twice, if the journal's answer was lost, and the second can come late.
                (Some(state), Record::Begun(_) | Record::Erasing { .. }) => state,
                (Some(Self::Begun { asked } | Self::Ready { asked, .. }), Record::Ready(step)) => {
                    Self::Ready { asked, step }
                }
                (
                    Some(Self::Erasing {
                        asked,
                        from,
                        length,
                        mut far,
                        belongs,
                    }),
                    record,
                ) if !record.is_end() => {
                    let mut now = belongs;
                    match record {
                        Record::Most(most) => far.most = far.most.max(most),
                        Record::Safe(safe, digest) => {
                            // Finishing writes again from the first stretch that differs, so what was said past it is no more.
                            let kept = far
                                .stretches
                                .iter()
                                .take_while(|(end, _)| *end < safe)
                                .count();
                            far.stretches.truncate(kept);
                            far.stretches.push((safe, digest));
                            far.safe = safe;
                        }
                        Record::Belongs(belongs) => now = Some(belongs),
                        Record::First(_) => {}
                        _ => return None,
                    }
                    Self::Erasing {
                        asked,
                        from,
                        length,
                        far,
                        belongs: now,
                    }
                }
                (Some(state), Record::Done(said)) => Self::Done {
                    asked: state.asked(),
                    said,
                },
                (Some(state), Record::NotDone(why)) => Self::NotDone {
                    asked: state.asked(),
                    why,
                },
                _ => return None,
            });
        }
        state
    }

    /// What was asked for.
    pub(crate) fn asked(self) -> Vec<u8> {
        match self {
            Self::Begun { asked }
            | Self::Ready { asked, .. }
            | Self::Erasing { asked, .. }
            | Self::Done { asked, .. }
            | Self::NotDone { asked, .. } => asked,
        }
    }
}

impl Record {
    /// Whether bytes are of a record that is a change's first.
    pub(crate) fn is_first(bytes: &[u8]) -> bool {
        matches!(bytes.first(), Some(1 | 3))
    }

    fn is_end(&self) -> bool {
        matches!(self, Self::Done(_) | Self::NotDone(_))
    }
}
