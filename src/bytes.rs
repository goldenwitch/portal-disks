// SPDX-License-Identifier: BUSL-1.1
//! The bytes of a disk or of a part, to read from any place.

use std::io;

pub(crate) trait Bytes: Send + Sync {
    fn length(&self) -> u64;
    /// Fills `into` with what is at `at`, all of which has to be there.
    fn read_at(&self, into: &mut [u8], at: u64) -> io::Result<()>;
}

/// The bytes of a part.
pub(crate) struct Within<'a> {
    pub(crate) disk: &'a dyn Bytes,
    pub(crate) start: u64,
    pub(crate) length: u64,
}

impl Bytes for Within<'_> {
    fn length(&self) -> u64 {
        self.length
    }

    fn read_at(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        self.disk.read_at(into, self.start + at)
    }
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    std::array::from_fn(|n| bytes[at + n])
}

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(array(bytes, at))
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(array(bytes, at))
}

pub(crate) fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(array(bytes, at))
}
