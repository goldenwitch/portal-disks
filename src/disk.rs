// SPDX-License-Identifier: BUSL-1.1
//! What a listing says of a disk.

use crate::journal::Name;

/// A disk of the server's, as it was when the server read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    /// What the server's system calls it, such as `sda`. It can be another after a restart.
    pub name: String,
    pub model: String,
    /// Empty where the disk doesn't say it.
    pub serial: String,
    /// What it is attached by, such as `usb` or `nvme`; empty if that isn't known.
    pub attached: String,
    /// In bytes.
    pub length: u64,
    /// The size of its sectors, in bytes.
    pub sector: u64,
    pub removable: bool,
    pub read_only: bool,
    pub has: Has,
    /// Where it has parts, what the mark says that the whole disk also has: it is encrypted, or part of a RAID or of LVM. The
    /// mark can be an old one, and then the parts are what counts. If it isn't, they are of what the RAID has.
    pub also: Option<Holds>,
    /// What has the disk itself in use. A part's is with the part.
    pub uses: Vec<Use>,
    /// Why the server's application lets no one change the disk, if it doesn't.
    pub protected: Option<String>,
    pub etag: Etag,
}

/// What a disk has on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Has {
    /// Parts, in this kind of table, and the free space between them, in the order that they have on the disk.
    Parts(Table, Vec<Space>),
    /// A table for sectors of this other size, in bytes, so that the server's system finds no parts.
    Missized(u64),
    /// No table.
    Whole(Holds),
}

/// The kind of a table of parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Table {
    Gpt,
    Mbr,
}

/// A stretch of a disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Space {
    Part(Part),
    /// In no part, from a place on the disk on, in bytes.
    Free {
        start: u64,
        length: u64,
    },
}

/// A partition of a disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub number: u64,
    /// The name that the table has for it, which is often empty.
    pub name: String,
    /// Where it starts on the disk, in bytes.
    pub start: u64,
    /// In bytes.
    pub length: u64,
    pub holds: Holds,
    pub uses: Vec<Use>,
    /// Why the server's application lets no one change the part, if it doesn't.
    pub protected: Option<String>,
}

/// What is on a part, or on a disk with no table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holds {
    Filesystem {
        /// Such as `ntfs` or `ext4`.
        kind: String,
        /// The filesystem's own name; empty if it has none, or the server doesn't read it.
        name: String,
        /// In bytes, where the server can tell.
        used: Option<u64>,
        /// Whether a system is asleep on it, that is, left its memory there to go on from; none if the server can't tell. It can't of Btrfs
        /// and XFS, and of an ext filesystem that wasn't closed properly.
        asleep: Option<bool>,
    },
    /// Linux's swap. A system that is asleep left its memory there, to go on from.
    Swap { asleep: bool },
    /// Something encrypted, of this kind: `luks` or `bitlocker`.
    Encrypted(String),
    /// A part of a `raid` or of an `lvm`, whose other parts can be on other disks.
    Member(String),
    /// A change to it was cut off, which has this name. It has to be finished or reversed, or it can only be erased.
    CutOff(Name),
    /// Nothing is at its start or its end.
    Empty,
    /// Something that the server doesn't know.
    Unknown,
    /// It couldn't be read, and why, for a person to read.
    Unread(String),
}

impl Holds {
    /// Whether a system is known to be asleep on it.
    #[must_use]
    pub fn is_asleep(&self) -> bool {
        matches!(
            self,
            Self::Swap { asleep: true }
                | Self::Filesystem {
                    asleep: Some(true),
                    ..
                }
        )
    }
}

/// What has a disk or a part in use on the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Use {
    /// Mounted, at this path.
    Mounted(String),
    Swap,
    /// Another device is built on it, of this name.
    Under(String),
    /// A program of this name has it open.
    Open(String),
    /// Something that the server can't name.
    Held,
}

/// The server's mark for a disk as it was listed. One that is divided in another way, or has another filesystem on it, has
/// another. It stays the same while a disk is merely used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Etag(pub(crate) [u8; 32]);
