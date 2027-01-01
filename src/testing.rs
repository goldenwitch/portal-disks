// SPDX-License-Identifier: BUSL-1.1
//! A computer that is made up, for the tests of an application.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::bytes::Bytes;
use crate::engine::Device;
use crate::linux::Linux;
use crate::server::{Computer, Known, Server};

/// Linux's own code over a folder. It differs in this alone: there is no system to take up the parts of a disk that was changed.
pub(crate) struct MadeUp(Linux);

impl MadeUp {
    pub(crate) fn at(folder: impl Into<PathBuf>) -> Self {
        Self(Linux::at(folder))
    }
}

impl Computer for MadeUp {
    fn disks(&self) -> Result<Vec<Known>, String> {
        self.0.disks()
    }
    fn is_held(&self, name: &str) -> bool {
        self.0.is_held(name)
    }
    fn open(&self, name: &str) -> io::Result<Box<dyn Bytes>> {
        self.0.open(name)
    }
    fn to_change(&self, name: &str) -> io::Result<Arc<dyn Device>> {
        self.0.to_change(name)
    }
    fn claim(&self, name: &str, part: Option<u64>) -> io::Result<Box<dyn Send>> {
        self.0.claim(name, part)
    }
    fn has(&self, name: &str, folder: &Path) -> bool {
        self.0.has(name, folder)
    }
    fn take_up(&self, _: &str) -> bool {
        true
    }
}

/// A server whose computer is made up: its `/sys`, `/proc` and `/dev` are in `folder`, and its disks are files. `sys/block` has a
/// folder for each disk, by its name, with these files: `size`, in sectors of 512 bytes; and `device/model` and `device/serial`. The
/// disk's bytes are `dev/<name>`.
#[must_use]
pub fn server(folder: impl Into<PathBuf>) -> Server {
    Server::of(MadeUp::at(folder))
}
