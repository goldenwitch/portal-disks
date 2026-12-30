// SPDX-License-Identifier: BUSL-1.1
//! Changes a GPT, as the two halves of it that are to be written.

use std::io;

use crate::bytes::{Bytes, u32_at, u64_at};
use crate::engine::Piece;

/// What a part of each kind is to other systems, as its bytes are in a table.
const LINUX: [u8; 16] = *b"\xAF\x3D\xC6\x0F\x83\x84\x72\x47\x8E\x79\x3D\x69\xD8\x47\x7D\xE4";
const BASIC: [u8; 16] = *b"\xA2\xA0\xD0\xEB\xE5\xB9\x33\x44\x87\xC0\x68\xB6\xB7\x26\x99\xC7";

/// The entries of a new table, and the bytes of each.
const COUNT: usize = 128;
const EACH: usize = 128;

/// A table to change.
#[derive(Clone, PartialEq)]
pub(crate) struct Gpt {
    sector: u64,
    /// The first sector of the disk, whose first part is a program that old firmware starts.
    first: Vec<u8>,
    header: Vec<u8>,
    entries: Vec<u8>,
    each: usize,
    /// Whether something about it would be lost, as it is written here: entries in another place, or a second table in the first sector.
    odd: bool,
}

pub(crate) fn random() -> [u8; 16] {
    let mut id = [0; 16];
    getrandom::fill(&mut id).expect("the system gives random bytes");
    // Its version and variant, for one that is random.
    id[7] = id[7] & 0x0F | 0x40;
    id[8] = id[8] & 0x3F | 0x80;
    id
}

fn put(into: &mut [u8], at: usize, number: u64) {
    into[at..at + 8].copy_from_slice(&number.to_le_bytes());
}

impl Gpt {
    /// An empty table.
    pub(crate) fn empty(sector: u64) -> Self {
        let mut header = vec![0; 92];
        header[..8].copy_from_slice(b"EFI PART");
        header[8..12].copy_from_slice(&[0, 0, 1, 0]);
        header[12] = 92;
        header[56..72].copy_from_slice(&random());
        header[80] = COUNT as u8;
        header[84] = EACH as u8;
        put(
            &mut header,
            40,
            2 + ((COUNT * EACH) as u64).div_ceil(sector),
        );
        Self {
            sector,
            first: vec![0; sector as usize],
            header,
            entries: vec![0; COUNT * EACH],
            each: EACH,
            odd: false,
        }
    }

    /// The table that a disk has, from the half of it that is whole.
    pub(crate) fn of(disk: &dyn Bytes, sector: u64) -> io::Result<Option<Self>> {
        let last = disk.length() / sector - 1;
        let mut first = vec![0; sector as usize];
        disk.read_at(&mut first, 0)?;
        for at in [1, last] {
            // `half` checks it.
            if crate::table::half(disk, sector, at)?.is_none() {
                continue;
            }
            let mut header = vec![0; 512];
            disk.read_at(&mut header, at * sector)?;
            header.truncate(u32_at(&header, 12) as usize);
            let each = u32_at(&header, 84) as usize;
            let mut entries = vec![0; u32_at(&header, 80) as usize * each];
            disk.read_at(&mut entries, u64_at(&header, 72) * sector)?;
            let slots = first[446..510].as_chunks::<16>().0;
            let hybrid = slots
                .iter()
                .filter(|slot| slot.iter().any(|&byte| byte != 0))
                .count()
                > 1;
            let elsewhere = at == 1 && u64_at(&header, 72) != 2;
            return Ok(Some(Self {
                sector,
                first,
                header,
                entries,
                each,
                odd: hybrid || elsewhere,
            }));
        }
        Ok(None)
    }

    fn entry(&mut self, number: u64) -> Option<&mut [u8]> {
        let at = usize::try_from(number)
            .ok()?
            .checked_sub(1)?
            .checked_mul(self.each)?;
        self.entries.get_mut(at..at + self.each)
    }

    /// Adds a part, and gives its number; none if the table is full.
    pub(crate) fn make(
        &mut self,
        start: u64,
        length: u64,
        for_windows: bool,
        name: &str,
    ) -> Option<u64> {
        let sector = self.sector;
        let free = self
            .entries
            .chunks(self.each)
            .position(|entry| entry[..16] == [0; 16])?;
        let number = free as u64 + 1;
        let entry = self.entry(number)?;
        entry.fill(0);
        entry[..16].copy_from_slice(if for_windows { &BASIC } else { &LINUX });
        entry[16..32].copy_from_slice(&random());
        put(entry, 32, start / sector);
        put(entry, 40, (start + length) / sector - 1);
        for (unit, place) in name.encode_utf16().zip(entry[56..128].as_chunks_mut().0) {
            *place = unit.to_le_bytes();
        }
        Some(number)
    }

    pub(crate) fn delete(&mut self, number: u64) -> Option<()> {
        self.entry(number)?.fill(0);
        Some(())
    }

    pub(crate) fn resize(&mut self, number: u64, length: u64) -> Option<()> {
        let sector = self.sector;
        let entry = self.entry(number)?;
        let start = u64_at(entry, 32);
        put(entry, 40, start + length / sector - 1);
        Some(())
    }

    /// The sectors that the entries take.
    fn sectors(&self) -> u64 {
        (self.entries.len() as u64).div_ceil(self.sector)
    }

    /// The two halves, at the start and the end of the disk. A table that was made for a smaller disk is so fitted to this one.
    /// None if something else is in their place, or would be lost.
    pub(crate) fn halves(&self, disk: &dyn Bytes) -> io::Result<Option<[Piece; 2]>> {
        let (sector, last) = (self.sector, disk.length() / self.sector - 1);
        let (first_free, second) = (2 + self.sectors(), last - self.sectors());
        let is_part = |entry: &&[u8]| entry[..16] != [0; 16];
        let mut parts = self.entries.chunks(self.each).filter(is_part);
        if self.odd
            || parts.any(|entry| u64_at(entry, 32) < first_free || u64_at(entry, 40) >= second)
        {
            return Ok(None);
        }
        let mut entries = self.entries.clone();
        entries.resize((self.sectors() * sector) as usize, 0);
        let header = |own: u64, other: u64, entries_at: u64| {
            let mut header = self.header.clone();
            put(&mut header, 24, own);
            put(&mut header, 32, other);
            put(&mut header, 48, last - 1 - self.sectors());
            put(&mut header, 72, entries_at);
            header[88..92].copy_from_slice(&crc32fast::hash(&self.entries).to_le_bytes());
            header[16..20].fill(0);
            let sum = crc32fast::hash(&header);
            header[16..20].copy_from_slice(&sum.to_le_bytes());
            header.resize(sector as usize, 0);
            header
        };
        // The first sector says to what knows only the older kind of table that the whole disk is taken.
        let mut first = self.first.clone();
        first[446..510].fill(0);
        let most = u32::try_from(last).unwrap_or(u32::MAX);
        first[446..462]
            .copy_from_slice(&[0, 0, 2, 0, 0xEE, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0, 0, 0, 0, 0]);
        first[458..462].copy_from_slice(&most.to_le_bytes());
        first[510..512].copy_from_slice(&[0x55, 0xAA]);
        let piece = |at: u64, new: Vec<u8>| -> io::Result<Piece> {
            let mut old = vec![0; new.len()];
            disk.read_at(&mut old, at * sector)?;
            Ok(Piece {
                at: at * sector,
                old,
                new,
            })
        };
        Ok(Some([
            piece(0, [first, header(1, last, 2), entries.clone()].concat())?,
            piece(second, [entries, header(last, 1, second)].concat())?,
        ]))
    }
}
