// SPDX-License-Identifier: BUSL-1.1
//! A computer without Linux, whose disks the library neither sees nor changes. An application's server is built and runs there all the
//! same, and says so to whoever asks.

use std::io;
use std::path::Path;
use std::sync::Arc;

use crate::bytes::Bytes;
use crate::change::Why;
use crate::engine::Device;
use crate::server::{Computer, Known};

pub(crate) struct Elsewhere;

const WHY: &str = "Portal Disks sees and changes the disks of a computer with Linux only";

fn none<T>() -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::Unsupported, WHY))
}

impl Computer for Elsewhere {
    fn disks(&self) -> Result<Vec<Known>, String> {
        Err(WHY.to_owned())
    }
    // Nothing is asked of a disk that isn't listed.
    fn is_held(&self, _: &str) -> bool {
        false
    }
    fn open(&self, _: &str) -> io::Result<Box<dyn Bytes>> {
        none()
    }
    fn to_change(&self, _: &str) -> io::Result<Arc<dyn Device>> {
        none()
    }
    fn claim(&self, _: &str, _: Option<u64>) -> io::Result<Box<dyn Send>> {
        none()
    }
    fn has(&self, _: &str, _: &Path) -> bool {
        false
    }
    fn take_up(&self, _: &str) -> bool {
        false
    }
    fn mount(&self, _: &Path, _: &str, _: &str, _: &Path) -> Result<Box<dyn Send>, Why> {
        Err(Why::Unlisted(WHY.to_owned()))
    }
}
