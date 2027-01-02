// SPDX-License-Identifier: BUSL-1.1
//! See and change the disks of another computer. `design/how-it-works.md` says how the library works, and `docs` how an
//! application puts it to work.
//!
//! The computer that has the disks runs a [`Server`], which sees and changes them on Linux alone. The one that the person is at runs a [`Client`].

mod asking;
mod change;
mod client;
mod disk;
mod journal;
mod later;

// What reads and changes disks. It is the same on every system but for what asks the system itself: only Linux has that.
mod bytes;
mod changer;
mod edit;
#[cfg(any(not(target_os = "linux"), test))]
mod elsewhere;
mod engine;
#[cfg(target_os = "linux")]
mod fuse;
mod holds;
#[cfg(target_os = "linux")]
mod linux;
mod look;
mod server;
mod serving;
mod table;
mod tools;
// Without FUSE, no one asks a view for anything.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod view;

#[cfg(test)]
mod tests;

pub use asking::{Changing, Feeding, Files, Is, Known, NotAnswered, Said};
pub use change::{Change, CutOff, Format, Outcome, Target, Why};
pub use client::{Client, ClientBindings, ClientKinds, Listing, NotListed};
pub use disk::{Disk, Etag, Has, Holds, Part, Space, Table, Use};
pub use journal::{FolderJournal, Journal, Name};
pub use server::{Server, ServerBindings, UnderWay};
pub use serving::{ClientJournal, ServerKinds};

contracts_behaviors::include_contract!(disks);

#[doc = include_str!("../docs/see-the-disks.md")]
#[cfg(doctest)]
struct SeeTheDisks;

#[doc = include_str!("../docs/open-the-files.md")]
#[cfg(doctest)]
struct OpenTheFiles;

#[doc = include_str!("../docs/change-the-disks.md")]
#[cfg(doctest)]
struct ChangeTheDisks;
