// SPDX-License-Identifier: BUSL-1.1
//! What is asked for, and what comes of it. Both computers have these.

use std::fmt;

use crate::disk::{Disk, Etag, Has, Holds, Part, Space, Table, Use};

/// One thing to do to one disk. Places and lengths are in bytes, and are rounded down to whole MiB where a part ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Makes a part in free space, from `start` on, with an empty filesystem or with nothing. On a disk that is empty, a table is made
    /// first.
    Make {
        start: u64,
        length: u64,
        format: Option<Format>,
        name: String,
    },
    /// Deletes the part of this number.
    Delete { number: u64 },
    /// Moves a part's end, and fits its filesystem to it.
    Resize { number: u64, length: u64 },
    /// Puts an empty filesystem on a part, or empties it if `format` is none. Without a number, it gives the whole disk an empty table, and
    /// `format` has to be none.
    Format {
        number: Option<u64>,
        format: Option<Format>,
        name: String,
    },
    /// Writes a disk image to a part, or to the whole disk. Its length is none if it isn't known. `mark` is what the application knows the disk image by, such as its etag.
    Image {
        number: Option<u64>,
        length: Option<u64>,
        mark: Vec<u8>,
    },
    /// Discards what a system that is asleep left on a part, so that it starts anew.
    Discard { number: u64 },
    /// Mends an ext2, ext3 or ext4 filesystem that wasn't closed properly, as Linux does at a start.
    Mend { number: u64 },
}

/// A filesystem that the library makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Ntfs,
    Ext4,
    Fat,
}

/// The disk that a change is to, as the person saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub(crate) model: String,
    pub(crate) serial: String,
    pub(crate) length: u64,
    pub(crate) etag: Etag,
}

impl Target {
    /// Whether they are the same disk, however it was changed in between.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        (&self.model, &self.serial, self.length) == (&other.model, &other.serial, other.length)
    }
}

impl Disk {
    /// Whether this is the disk that `target` was, however it was changed since. Another of the same model, serial and size can't be told from
    /// it.
    #[must_use]
    pub fn is(&self, target: &Target) -> bool {
        (&self.model, &self.serial, self.length) == (&target.model, &target.serial, target.length)
    }

    /// This disk, to ask for a change to it. If it is another by then, the change isn't made.
    #[must_use]
    pub fn target(&self) -> Target {
        Target {
            model: self.model.clone(),
            serial: self.serial.clone(),
            length: self.length,
            etag: self.etag,
        }
    }

    /// The part of this number.
    #[must_use]
    pub fn part(&self, number: u64) -> Option<&Part> {
        let Has::Parts(_, spaces) = &self.has else {
            return None;
        };
        spaces.iter().find_map(|space| match space {
            Space::Part(part) if part.number == number => Some(part),
            _ => None,
        })
    }

    /// How much free space is right after a part, in bytes.
    pub(crate) fn free_after(&self, part: &Part) -> u64 {
        let end = part.start + part.length;
        let Has::Parts(_, spaces) = &self.has else {
            return 0;
        };
        let mut free = spaces.iter().filter_map(|space| match space {
            Space::Free { start, length } if *start == end => Some(*length),
            _ => None,
        });
        free.next().unwrap_or_default()
    }

    /// All its parts, in the order that they have on the disk.
    pub fn parts(&self) -> impl Iterator<Item = &Part> {
        let spaces = match &self.has {
            Has::Parts(_, spaces) => &spaces[..],
            _ => &[],
        };
        spaces.iter().filter_map(|space| match space {
            Space::Part(part) => Some(part),
            Space::Free { .. } => None,
        })
    }

    /// The parts that `change` erases, to show a person before they agree. One that erases a disk with no table gives none, and
    /// `true`, as it does for every change to the whole disk.
    #[must_use]
    pub fn erased_by(&self, change: &Change) -> (Vec<&Part>, bool) {
        match change {
            Change::Make { .. }
            | Change::Resize { .. }
            | Change::Discard { .. }
            | Change::Mend { .. } => (Vec::new(), false),
            Change::Delete { number }
            | Change::Format {
                number: Some(number),
                ..
            }
            | Change::Image {
                number: Some(number),
                ..
            } => (self.part(*number).into_iter().collect(), false),
            Change::Format { number: None, .. } | Change::Image { number: None, .. } => {
                (self.parts().collect(), true)
            }
        }
    }

    /// Whether the change is to nothing that the server's application protects.
    pub(crate) fn leaves_be(&self, change: &Change) -> Result<(), Why> {
        let (parts, whole) = match change {
            Change::Make { .. } => (Vec::new(), false),
            Change::Delete { number }
            | Change::Resize { number, .. }
            | Change::Discard { number }
            | Change::Mend { number } => (vec![*number], false),
            Change::Format { number, .. } | Change::Image { number, .. } => {
                (number.iter().copied().collect(), number.is_none())
            }
        };
        let parts = self
            .parts()
            .filter(|part| whole || parts.contains(&part.number));
        let mut why = self
            .protected
            .iter()
            .chain(parts.filter_map(|part| part.protected.as_ref()));
        why.next()
            .map_or(Ok(()), |why| Err(Why::Protected(why.clone())))
    }

    /// Why this disk can't be changed so, by what the listing says of it. The server checks this and more.
    ///
    /// # Errors
    ///
    /// What is in the way.
    pub fn allows(&self, change: &Change) -> Result<(), Why> {
        if self.read_only {
            return Err(Why::ReadOnly);
        }
        // What is protected often is in use as well, and stopping that wouldn't help.
        self.leaves_be(change)?;
        change.is_short()?;
        let whole = matches!(
            change,
            Change::Format { number: None, .. } | Change::Image { number: None, .. }
        );
        if matches!(
            change,
            Change::Format {
                number: None,
                format: Some(_),
                ..
            }
        ) {
            return Err(Why::OnlyPart);
        }
        if whole {
            // Every part has to be free too.
            let mut uses = self
                .uses
                .iter()
                .chain(self.parts().flat_map(|part| &part.uses));
            if let Some(by) = uses.next() {
                return Err(Why::InUse(by.clone()));
            }
            return self.fits(change, self.length);
        }
        if self.also.is_some() {
            return Err(Why::OnlyWhole);
        }
        // Something that has the disk as a whole can have any of it, and so has what the system still sees where the table has nothing. A
        // program that only has it open can be one that watches it.
        let holds_all = |by: &&Use| !matches!(by, Use::Open(_));
        if let Some(by) = self.uses.iter().find(holds_all) {
            return Err(Why::InUse(by.clone()));
        }
        // There can be several, as where both Windows and Linux are.
        let sleeps_beside = |number| {
            let mut others = self.parts().filter(|part| Some(part.number) != number);
            others.any(|part| part.holds.is_asleep())
        };
        let number = match change {
            Change::Make { start, length, .. } => {
                if sleeps_beside(None) {
                    return Err(Why::Asleep);
                }
                self.is_free(*start, *length)?;
                return self.has_room(*start, *length);
            }
            Change::Delete { number }
            | Change::Resize { number, .. }
            | Change::Discard { number }
            | Change::Mend { number } => *number,
            Change::Format { number, .. } | Change::Image { number, .. } => {
                number.unwrap_or_default()
            }
        };
        let part = self.part(number).ok_or(Why::NoPart)?;
        self.is_free(part.start, part.length)?;
        // What is written to one part would be written over another too, or over the table.
        if part.start < self.sector || self.overlapping(part.start, part.length).count() > 1 {
            return Err(Why::OddTable);
        }
        // To discard a sleep touches nothing but that part, or of two sleepers neither could be discarded.
        if sleeps_beside(Some(number)) && !matches!(change, Change::Discard { .. }) {
            return Err(Why::Asleep);
        }
        let mbr = matches!(self.has, Has::Parts(Table::Mbr, _));
        match change {
            Change::Delete { .. } | Change::Resize { .. } if mbr => Err(Why::OldTable),
            Change::Resize { length, .. } => {
                let kind = match &part.holds {
                    holds if holds.is_asleep() => return Err(Why::Asleep),
                    Holds::Filesystem { kind, .. } => kind.as_str(),
                    _ => "",
                };
                if !matches!(kind, "ntfs" | "ext2" | "ext3" | "ext4") {
                    return Err(Why::NotResizable);
                }
                let grown = length.saturating_sub(part.length);
                let room = if grown == 0 {
                    Ok(())
                } else {
                    self.has_room(part.start + part.length, grown)
                };
                if *length < MIB {
                    Err(Why::NoRoom)
                } else {
                    room
                }
            }
            Change::Mend { .. } => match &part.holds {
                Holds::Filesystem { kind, .. } if kind.starts_with("ext") => Ok(()),
                _ => Err(Why::NotMendable),
            },
            Change::Discard { .. } => match &part.holds {
                holds if holds.is_asleep() => Ok(()),
                // The server looks again where the listing couldn't tell.
                Holds::Filesystem {
                    kind, asleep: None, ..
                } if kind == "ntfs" => Ok(()),
                _ => Err(Why::NotAsleep),
            },
            _ => self.fits(change, part.length),
        }
    }

    /// Whether nothing uses a part that has any of these bytes. In some tables, one part lies in another.
    pub(crate) fn is_free(&self, start: u64, length: u64) -> Result<(), Why> {
        let used = self
            .overlapping(start, length)
            .find_map(|part| part.uses.first());
        used.map_or(Ok(()), |by| Err(Why::InUse(by.clone())))
    }

    /// The parts that have any of these bytes.
    fn overlapping(&self, start: u64, length: u64) -> impl Iterator<Item = &Part> {
        let end = start.saturating_add(length);
        self.parts()
            .filter(move |part| part.start < end && start < part.start.saturating_add(part.length))
    }

    fn fits(&self, change: &Change, room: u64) -> Result<(), Why> {
        match change {
            Change::Image {
                length: Some(length),
                ..
            } if *length > room => Err(Why::NoRoom),
            _ => Ok(()),
        }
    }

    fn has_room(&self, start: u64, length: u64) -> Result<(), Why> {
        let end = start.checked_add(length).ok_or(Why::NoRoom)?;
        let within = |from: u64, room: u64| {
            length >= MIB && start.is_multiple_of(MIB) && start >= from && end <= from + room
        };
        match &self.has {
            Has::Parts(Table::Mbr, _) => Err(Why::OldTable),
            Has::Parts(Table::Gpt, spaces) => {
                let mut free = spaces.iter().filter_map(|space| match space {
                    Space::Free { start, length } => Some((*start, *length)),
                    Space::Part(_) => None,
                });
                if free.any(|(from, room)| within(from, room)) {
                    Ok(())
                } else {
                    Err(Why::NoRoom)
                }
            }
            Has::Whole(Holds::Empty)
                if within(MIB, (self.length / MIB).saturating_sub(2) * MIB) =>
            {
                Ok(())
            }
            Has::Whole(Holds::Empty) => Err(Why::NoRoom),
            _ => Err(Why::OnlyWhole),
        }
    }
}

const MIB: u64 = 1 << 20;

/// Why a change isn't made, or went no further.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// The disk isn't there, or isn't as it was when it was listed.
    Changed,
    InUse(Use),
    /// The server's application says why.
    Protected(String),
    /// Two disks there have the same model, serial and size.
    Twins,
    /// What was there is gone, so it can only be finished.
    NotReversible,
    /// The filesystem wasn't closed properly, and has to be mended first, by [`Change::Mend`]. A system that is asleep can have it in use, where
    /// the server can't tell.
    Unclosed,
    /// It isn't an ext filesystem.
    NotMendable,
    /// The table isn't laid out as the library writes one, or the part lies over another or over the table, and something would be lost.
    OddTable,
    /// A name or a mark is too long.
    TooLong,
    /// A system is asleep on the disk.
    Asleep,
    /// A Windows can be asleep on the disk. The server can't tell, as without the tool for it.
    Unsure,
    /// No system is asleep on that part.
    NotAsleep,
    /// Windows has to start and check the filesystem first.
    Unchecked,
    /// What is on the part can't be resized.
    NotResizable,
    /// The table is an MBR, which can only be replaced as a whole.
    OldTable,
    /// The disk can only be formatted, or have a disk image written to it, as a whole.
    OnlyWhole,
    NoPart,
    NoRoom,
    ReadOnly,
    /// Another change to that disk is under way, or was cut off.
    Busy,
    /// The server has no journal.
    NoJournal,
    /// The journal can't be reached.
    Journal(String),
    /// More has to be held back than the server has room for. A resize can be done in several goes.
    TooMuch,
    /// Someone stopped it, or the server's program ended.
    Stopped,
    /// The disk itself failed, at this place on it, and what the system says of it.
    Disk {
        at: u64,
        said: String,
    },
    /// What was read back from the disk isn't what was written, from about this place on.
    Differs {
        at: u64,
    },
    /// Something else wrote there since the change was cut off.
    Disturbed {
        at: u64,
    },
    /// The disk image has another length, or is another one, than was said.
    OtherImage,
    /// The disk image is divided for sectors of another size, so no computer would start from it there.
    Missized,
    /// The server doesn't have this tool.
    Missing(String),
    /// The filesystem is damaged, or its tool failed, and what it said.
    Tool(String),
    /// The server can't tell which disks it has, and why.
    Unlisted(String),
    /// The name is another change's. The application gives each a new one.
    OtherChange,
    /// Only a part can have a filesystem put on it. A disk that is formatted has an empty table.
    OnlyPart,
    /// It has no files that the server can open: nothing, something encrypted, or something that isn't a filesystem.
    NoFiles,
    /// Its filesystem is on other disks too, which would be written to if it were opened.
    Spread,
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changed => f.write_str("the disk isn't as it was when it was listed"),
            Self::InUse(by) => match by {
                Use::Mounted(at) => write!(f, "it is mounted at {at}"),
                Use::Swap => f.write_str("it is used as swap"),
                Use::Under(device) => write!(f, "{device} is built on it"),
                Use::Open(program) => write!(f, "{program} has it open"),
                Use::Held => f.write_str("something has it in use"),
            },
            Self::Protected(why) => f.write_str(why),
            Self::Twins => f.write_str("another disk there has the same model, serial and size"),
            Self::NotReversible => {
                f.write_str("what was there is gone, so it can only be finished")
            }
            Self::TooLong => f.write_str("the name or the mark is too long"),
            Self::Unclosed => {
                f.write_str("the filesystem wasn't closed properly, and has to be mended first")
            }
            Self::NotMendable => f.write_str("only an ext filesystem can be mended"),
            Self::OddTable => {
                f.write_str("the table is laid out in a way that this can't change without loss")
            }
            Self::Asleep => f.write_str(
                "a system is asleep on the disk, and has to be started or have its sleep discarded",
            ),
            Self::Unsure => {
                f.write_str("the other computer can't tell whether a Windows is asleep on the disk")
            }
            Self::NotAsleep => f.write_str("no system is asleep there"),
            Self::Unchecked => f.write_str("Windows has to start and check it first"),
            Self::NotResizable => f.write_str("what is on it can't be resized"),
            Self::OldTable => {
                f.write_str("the disk has an MBR, which can only be replaced as a whole")
            }
            Self::OnlyWhole => {
                f.write_str("the disk can only be formatted or written to as a whole")
            }
            Self::NoPart => f.write_str("the disk has no such part"),
            Self::NoRoom => f.write_str("there isn't room"),
            Self::ReadOnly => f.write_str("the disk can't be written to"),
            Self::Busy => f.write_str("another change to that disk is under way or was cut off"),
            Self::NoJournal => f.write_str("there is no journal to record it in"),
            Self::Journal(said) => write!(f, "the journal can't be reached: {said}"),
            Self::TooMuch => f.write_str("too much has to be moved at once"),
            Self::Stopped => f.write_str("it was stopped"),
            Self::Disk { at, said } => write!(f, "the disk failed at byte {at}: {said}"),
            Self::Differs { at } => {
                write!(f, "the disk didn't keep what was written from byte {at} on")
            }
            Self::Disturbed { at } => {
                write!(f, "something else wrote to the disk since, at byte {at}")
            }
            Self::OtherImage => f.write_str("the disk image isn't the one that was said"),
            Self::Missized => f.write_str("the disk image is divided for sectors of another size"),
            Self::Missing(tool) => write!(f, "the other computer has no {tool}"),
            Self::Tool(said) => f.write_str(said),
            Self::OtherChange => f.write_str("the name is another change's"),
            Self::OnlyPart => f.write_str("only a part can have a filesystem put on it"),
            Self::NoFiles => f.write_str("it has no files that can be opened"),
            Self::Spread => f.write_str("its filesystem is on other disks too"),
            Self::Unlisted(why) => {
                write!(f, "the other computer can't tell which disks it has: {why}")
            }
        }
    }
}

impl std::error::Error for Why {}

/// What came of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done {
        /// Windows has to start once before the part's size can be changed again.
        windows_checks: bool,
        /// The server's system still sees the parts as they were, until it restarts.
        restart: bool,
    },
    /// The disk has what it had.
    NotDone(Why),
    /// The journal can't be read, or the server failed at the change, and why. It can have been begun, so it is asked for again by the same
    /// name once there is a journal.
    NotKnown(Why),
    /// It has to be finished, reversed or forgotten.
    CutOff(CutOff),
}

/// A change that was cut off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutOff {
    pub why: Why,
    /// Whether it can be reversed. If not, what was there is gone.
    pub reversible: bool,
    /// How much of a disk image is there for certain, and how much was written over at most, in bytes.
    pub written: u64,
    pub most: u64,
}

/// Fields one after another, each with its length.
pub(crate) struct Fields<'a>(pub(crate) &'a [u8]);

impl Fields<'_> {
    pub(crate) fn bytes(&mut self) -> Option<Vec<u8>> {
        let (length, rest) = self.0.split_first_chunk()?;
        let (bytes, rest) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
        self.0 = rest;
        Some(bytes.to_vec())
    }

    pub(crate) fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }

    pub(crate) fn number(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes()?.try_into().ok()?))
    }

    fn number_or_none(&mut self) -> Option<Option<u64>> {
        let bytes = self.bytes()?;
        if bytes.is_empty() {
            return Some(None);
        }
        Some(Some(u64::from_le_bytes(bytes.try_into().ok()?)))
    }
}

pub(crate) fn field(into: &mut Vec<u8>, bytes: &[u8]) {
    into.extend((bytes.len() as u32).to_le_bytes());
    into.extend(bytes);
}

pub(crate) fn number(into: &mut Vec<u8>, number: u64) {
    field(into, &number.to_le_bytes());
}

/// No number is taken for none. A change to part 0, which there isn't, would otherwise be one to the whole disk.
fn number_or_none(into: &mut Vec<u8>, value: Option<u64>) {
    match value {
        Some(value) => number(into, value),
        None => field(into, &[]),
    }
}

impl Format {
    fn code(this: Option<Self>) -> u64 {
        match this {
            None => 0,
            Some(Self::Ntfs) => 1,
            Some(Self::Ext4) => 2,
            Some(Self::Fat) => 3,
        }
    }

    fn of(code: u64) -> Option<Option<Self>> {
        Some(match code {
            0 => None,
            1 => Some(Self::Ntfs),
            2 => Some(Self::Ext4),
            3 => Some(Self::Fat),
            _ => return None,
        })
    }
}

impl Change {
    /// The most bytes of a name for a part or a filesystem, and of a disk image's mark.
    const TEXT: usize = 256;

    /// Checks that a name or a mark in it isn't too long.
    pub(crate) fn is_short(&self) -> Result<(), Why> {
        // The table has room for so much of a part's name.
        if matches!(self, Self::Make { name, .. } if name.encode_utf16().count() > 36) {
            return Err(Why::TooLong);
        }
        let length = match self {
            Self::Make { name, .. } | Self::Format { name, .. } => name.len(),
            Self::Image { mark, .. } => mark.len(),
            _ => 0,
        };
        if length > Self::TEXT {
            Err(Why::TooLong)
        } else {
            Ok(())
        }
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut to = Vec::new();
        match self {
            Self::Make {
                start,
                length,
                format,
                name,
            } => {
                [1, *start, *length, Format::code(*format)]
                    .into_iter()
                    .for_each(|value| number(&mut to, value));
                field(&mut to, name.as_bytes());
            }
            Self::Delete { number: part } => {
                [2, *part]
                    .into_iter()
                    .for_each(|value| number(&mut to, value));
            }
            Self::Resize {
                number: part,
                length,
            } => {
                [3, *part, *length]
                    .into_iter()
                    .for_each(|value| number(&mut to, value));
            }
            Self::Format {
                number: part,
                format,
                name,
            } => {
                number(&mut to, 4);
                number_or_none(&mut to, *part);
                number(&mut to, Format::code(*format));
                field(&mut to, name.as_bytes());
            }
            Self::Image {
                number: part,
                length,
                mark,
            } => {
                number(&mut to, 5);
                number_or_none(&mut to, *part);
                number_or_none(&mut to, *length);
                field(&mut to, mark);
            }
            Self::Mend { number: part } => {
                [7, *part]
                    .into_iter()
                    .for_each(|value| number(&mut to, value));
            }
            Self::Discard { number: part } => {
                [6, *part]
                    .into_iter()
                    .for_each(|value| number(&mut to, value));
            }
        }
        to
    }

    pub(crate) fn from_bytes(from: &[u8]) -> Option<Self> {
        let mut from = Fields(from);
        let change = match from.number()? {
            1 => Self::Make {
                start: from.number()?,
                length: from.number()?,
                format: Format::of(from.number()?)?,
                name: from.text()?,
            },
            2 => Self::Delete {
                number: from.number()?,
            },
            3 => Self::Resize {
                number: from.number()?,
                length: from.number()?,
            },
            4 => Self::Format {
                number: from.number_or_none()?,
                format: Format::of(from.number()?)?,
                name: from.text()?,
            },
            5 => Self::Image {
                number: from.number_or_none()?,
                length: from.number_or_none()?,
                mark: from.bytes()?,
            },
            6 => Self::Discard {
                number: from.number()?,
            },
            7 => Self::Mend {
                number: from.number()?,
            },
            _ => return None,
        };
        (from.0.is_empty() && change.is_short().is_ok()).then_some(change)
    }
}

impl Target {
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    #[must_use]
    pub fn serial(&self) -> &str {
        &self.serial
    }

    /// In bytes.
    #[must_use]
    pub fn length(&self) -> u64 {
        self.length
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut to = Vec::new();
        field(&mut to, self.model.as_bytes());
        field(&mut to, self.serial.as_bytes());
        number(&mut to, self.length);
        field(&mut to, &self.etag.0);
        to
    }

    pub(crate) fn from_bytes(from: &[u8]) -> Option<Self> {
        let mut from = Fields(from);
        let target = Self {
            model: from.text()?,
            serial: from.text()?,
            length: from.number()?,
            etag: Etag(from.bytes()?.try_into().ok()?),
        };
        from.0.is_empty().then_some(target)
    }
}

impl Why {
    /// As a number, a text and a place, for a message or a record.
    pub(crate) fn code(&self) -> (u64, String, u64) {
        let plain = |code| (code, String::new(), 0);
        match self {
            Self::Changed => plain(1),
            Self::InUse(Use::Mounted(at)) => (2, at.clone(), 0),
            Self::InUse(Use::Swap) => plain(3),
            Self::InUse(Use::Under(device)) => (4, device.clone(), 0),
            Self::InUse(Use::Open(program)) => (5, program.clone(), 0),
            Self::InUse(Use::Held) => plain(6),
            Self::Protected(why) => (7, why.clone(), 0),
            Self::Twins => plain(8),
            Self::Asleep => plain(9),
            Self::NotAsleep => plain(10),
            Self::Unchecked => plain(11),
            Self::NotResizable => plain(12),
            Self::OldTable => plain(13),
            Self::OnlyWhole => plain(14),
            Self::NoPart => plain(15),
            Self::NoRoom => plain(16),
            Self::ReadOnly => plain(17),
            Self::Busy => plain(18),
            Self::NoJournal => plain(19),
            Self::Journal(said) => (20, said.clone(), 0),
            Self::TooMuch => plain(21),
            Self::Stopped => plain(22),
            Self::Disk { at, said } => (23, said.clone(), *at),
            Self::Differs { at } => (24, String::new(), *at),
            Self::Disturbed { at } => (25, String::new(), *at),
            Self::OtherImage => plain(26),
            Self::Missized => plain(27),
            Self::Missing(tool) => (28, tool.clone(), 0),
            Self::Tool(said) => (29, said.clone(), 0),
            Self::NotReversible => plain(30),
            Self::TooLong => plain(31),
            Self::Unclosed => plain(32),
            Self::NotMendable => plain(33),
            Self::OddTable => plain(34),
            Self::Unlisted(why) => (35, why.clone(), 0),
            Self::OnlyPart => plain(36),
            Self::OtherChange => plain(37),
            Self::Unsure => plain(38),
            Self::NoFiles => plain(39),
            Self::Spread => plain(40),
        }
    }

    pub(crate) fn of(code: u64, text: String, at: u64) -> Option<Self> {
        Some(match code {
            1 => Self::Changed,
            2 => Self::InUse(Use::Mounted(text)),
            3 => Self::InUse(Use::Swap),
            4 => Self::InUse(Use::Under(text)),
            5 => Self::InUse(Use::Open(text)),
            6 => Self::InUse(Use::Held),
            7 => Self::Protected(text),
            8 => Self::Twins,
            9 => Self::Asleep,
            10 => Self::NotAsleep,
            11 => Self::Unchecked,
            12 => Self::NotResizable,
            13 => Self::OldTable,
            14 => Self::OnlyWhole,
            15 => Self::NoPart,
            16 => Self::NoRoom,
            17 => Self::ReadOnly,
            18 => Self::Busy,
            19 => Self::NoJournal,
            20 => Self::Journal(text),
            21 => Self::TooMuch,
            22 => Self::Stopped,
            23 => Self::Disk { at, said: text },
            24 => Self::Differs { at },
            25 => Self::Disturbed { at },
            26 => Self::OtherImage,
            27 => Self::Missized,
            28 => Self::Missing(text),
            29 => Self::Tool(text),
            30 => Self::NotReversible,
            31 => Self::TooLong,
            32 => Self::Unclosed,
            33 => Self::NotMendable,
            34 => Self::OddTable,
            35 => Self::Unlisted(text),
            36 => Self::OnlyPart,
            37 => Self::OtherChange,
            38 => Self::Unsure,
            39 => Self::NoFiles,
            40 => Self::Spread,
            _ => return None,
        })
    }
}
