// SPDX-License-Identifier: BUSL-1.1
//! See and change the disks of another computer. `design/how-it-works.md` says how the library works, and `docs` how an
//! application puts it to work.
//!
//! The computer that has the disks runs a [`Server`], which is there on Linux alone. The one that the person is at runs a [`Client`].

mod asking;
mod change;
mod client;
mod disk;
mod journal;
mod later;

// What reads and changes disks.
#[cfg(target_os = "linux")]
mod bytes;
#[cfg(target_os = "linux")]
mod changer;
#[cfg(target_os = "linux")]
mod edit;
#[cfg(target_os = "linux")]
mod engine;
#[cfg(target_os = "linux")]
mod holds;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod server;
#[cfg(target_os = "linux")]
mod serving;
#[cfg(target_os = "linux")]
mod table;
#[cfg(target_os = "linux")]
mod tools;
#[cfg(target_os = "linux")]
mod view;

#[cfg(test)]
mod tests;

pub use asking::{Changing, Feeding, Is, Known, NotAnswered, Said};
pub use change::{Change, CutOff, Format, Outcome, Target, Why};
pub use client::{Client, ClientBindings, ClientKinds, Listing, NotListed};
pub use disk::{Disk, Etag, Has, Holds, Part, Space, Table, Use};
pub use journal::{FolderJournal, Journal, Name};
#[cfg(target_os = "linux")]
pub use server::{Server, ServerBindings, UnderWay};
#[cfg(target_os = "linux")]
pub use serving::{ClientJournal, ServerKinds};

contracts_behaviors::include_contract!(disks);

#[doc = include_str!("../docs/see-the-disks.md")]
#[cfg(all(doctest, target_os = "linux"))]
struct SeeTheDisks;

#[doc = include_str!("../docs/change-the-disks.md")]
#[cfg(all(doctest, target_os = "linux"))]
struct ChangeTheDisks;
