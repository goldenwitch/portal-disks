// SPDX-License-Identifier: BUSL-1.1
//! See and change the disks of another computer. `design/how-it-works.md` says how the library is to work, and `docs` how an
//! application puts to work what it has.
//!
//! The computer that has the disks runs a [`Server`], and the one that the person is at a [`Client`].

// There are disks to read on Linux alone.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod bytes;
mod client;
mod disk;
#[allow(dead_code)]
mod engine;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod holds;
mod journal;
#[cfg(target_os = "linux")]
mod linux;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod server;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod table;
#[cfg(test)]
mod tests;

pub use client::{Client, ClientBindings, ClientKinds, Listing, NotListed};
pub use disk::{Disk, Etag, Has, Holds, Part, Space, Table, Use};
pub use journal::{FolderJournal, Journal, Name};
pub use server::{Server, ServerBindings};

contracts_behaviors::include_contract!(disks);

#[doc = include_str!("../docs/see-the-disks.md")]
#[cfg(all(doctest, target_os = "linux"))]
struct SeeTheDisks;
