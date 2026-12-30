// SPDX-License-Identifier: BUSL-1.1
//! What doesn't need two computers.

// There is a server on Linux alone.
mod asked;
#[cfg(target_os = "linux")]
mod changes;
#[cfg(target_os = "linux")]
mod cuts;
mod journals;
#[cfg(target_os = "linux")]
mod listings;
#[cfg(target_os = "linux")]
mod made;
#[cfg(target_os = "linux")]
mod marks;
#[cfg(target_os = "linux")]
mod over_a_portal;
#[cfg(target_os = "linux")]
mod records;
#[cfg(target_os = "linux")]
mod sessions;
#[cfg(target_os = "linux")]
mod views;

#[cfg(target_os = "linux")]
use listings::*;
