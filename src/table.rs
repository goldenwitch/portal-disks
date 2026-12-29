// SPDX-License-Identifier: BUSL-1.1
//! How a disk is divided: its table of parts, read as Linux reads it.

use std::io;

use crate::bytes::{Bytes, u32_at, u64_at};

/// Parts begin and end at a multiple of this, so what is smaller is no free space.
const MIB: u64 = 1 << 20;

/// The most bytes of a table's entries, which is 1,024 parts. It is mostly 128.
const ENTRIES: u64 = 128 << 10;

/// The most parts in an extended part, whose chain could go in a circle.
const LOGICAL: u64 = 128;

/// What the start of a disk says of how it is divided.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Table {
    Gpt(Vec<Entry>),
    Mbr(Vec<Entry>),
    /// A GPT for sectors of this other size.
    Missized(u64),
    None,
}

/// A part, as the table has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) number: u64,
    pub(crate) name: String,
    pub(crate) start: u64,
    pub(crate) length: u64,
    /// The identifiers that the table has for it, for the disk's etag.
    pub(crate) marks: Vec<u8>,
}

/// Reads the table of a disk with sectors of `sector` bytes.
pub(crate) fn read(disk: &dyn Bytes, sector: u64) -> io::Result<Table> {
    let mut first = [0; 512];
    if disk.length() < 2 * MIB {
        return Ok(Table::None);
    }
    disk.read_at(&mut first, 0)?;
    if first[510..] != [0x55, 0xAA] {
        return Ok(Table::None);
    }
    let kinds: [u8; 4] = std::array::from_fn(|n| first[446 + 16 * n + 4]);
    // An MBR that only says that there is a GPT.
    if kinds.contains(&0xEE) {
        if let Some(entries) = gpt(disk, sector)? {
            return Ok(Table::Gpt(entries));
        }
        for other in [512, 4096] {
            if other != sector && gpt(disk, other)?.is_some() {
                return Ok(Table::Missized(other));
            }
        }
        return Ok(Table::None);
    }
    mbr(disk, &first, sector)
}

/// The parts in either half of a GPT that is whole, the first one if both are.
fn gpt(disk: &dyn Bytes, sector: u64) -> io::Result<Option<Vec<Entry>>> {
    let last = disk.length() / sector - 1;
    match half(disk, sector, 1) {
        Ok(Some(entries)) => return Ok(Some(entries)),
        // The other half can still be read.
        Err(error) => return half(disk, sector, last)?.map(Some).ok_or(error),
        Ok(None) => {}
    }
    half(disk, sector, last)
}

/// The parts in the half of a GPT whose header is in the sector `at`, if it is whole.
fn half(disk: &dyn Bytes, sector: u64, at: u64) -> io::Result<Option<Vec<Entry>>> {
    let mut header = vec![0; 512];
    disk.read_at(&mut header, at * sector)?;
    let length = u32_at(&header, 12) as usize;
    if !header.starts_with(b"EFI PART")
        || !(92..=512).contains(&length)
        || u64_at(&header, 24) != at
    {
        return Ok(None);
    }
    let sum = u32_at(&header, 16);
    let mut summed = header[..length].to_vec();
    summed[16..20].fill(0);
    if crc32fast::hash(&summed) != sum {
        return Ok(None);
    }
    let (count, each) = (
        u64::from(u32_at(&header, 80)),
        u64::from(u32_at(&header, 84)),
    );
    let whole = count * each;
    let Some(start) = u64_at(&header, 72).checked_mul(sector) else {
        return Ok(None);
    };
    let fits = start
        .checked_add(whole)
        .is_some_and(|end| end <= disk.length());
    if each < 128 || whole > ENTRIES || !fits {
        return Ok(None);
    }
    let mut entries = vec![0; whole as usize];
    disk.read_at(&mut entries, start)?;
    if crc32fast::hash(&entries) != u32_at(&header, 88) {
        return Ok(None);
    }
    let parts = entries.chunks_exact(each as usize).zip(1..);
    let parts = parts.filter(|(entry, _)| entry[..16] != [0; 16]);
    let parts = parts.filter_map(|(entry, number)| {
        let (first, last) = (u64_at(entry, 32), u64_at(entry, 40));
        let units = entry[56..128]
            .as_chunks()
            .0
            .iter()
            .map(|&two| u16::from_le_bytes(two));
        let name = units.take_while(|&unit| unit != 0).collect::<Vec<_>>();
        Some(Entry {
            number,
            name: String::from_utf16_lossy(&name),
            start: first.checked_mul(sector)?,
            length: last
                .checked_sub(first)?
                .checked_add(1)?
                .checked_mul(sector)?,
            marks: entry[..32].to_vec(),
        })
    });
    Ok(Some(within(disk, parts.collect())))
}

/// The parts of an MBR, and of the extended part in it, if there is one.
fn mbr(disk: &dyn Bytes, first: &[u8; 512], sector: u64) -> io::Result<Table> {
    let entries = |of: &[u8]| -> [[u8; 16]; 4] {
        std::array::from_fn(|n| std::array::from_fn(|byte| of[446 + 16 * n + byte]))
    };
    let first_four = entries(first);
    // The first sector of some filesystems ends in the same way, and has no entries there.
    if first_four.iter().any(|entry| entry[0] & 0x7F != 0) || first_four.iter().all(empty) {
        return Ok(Table::None);
    }
    let part = |number, entry: &[u8; 16], from: u64| Entry {
        number,
        name: String::new(),
        start: (from + u64::from(u32_at(entry, 8))) * sector,
        length: u64::from(u32_at(entry, 12)) * sector,
        marks: [&first[440..444], &entry[4..5]].concat(),
    };
    let mut parts = Vec::new();
    for (entry, number) in first_four.iter().zip(1..) {
        if empty(entry) {
            continue;
        }
        if !extended(entry) {
            parts.push(part(number, entry, 0));
            continue;
        }
        // Each sector in the chain has one part, from there, and where the next is, from the extended part's start.
        let outer = u64::from(u32_at(entry, 8));
        let mut at = outer;
        for number in 5..5 + LOGICAL {
            let mut link = [0; 512];
            if (at + 1) * sector > disk.length() {
                break;
            }
            disk.read_at(&mut link, at * sector)?;
            if link[510..] != [0x55, 0xAA] {
                break;
            }
            let [one, next, ..] = entries(&link);
            if !empty(&one) {
                parts.push(part(number, &one, at));
            }
            if !extended(&next) {
                break;
            }
            at = outer + u64::from(u32_at(&next, 8));
        }
    }
    Ok(Table::Mbr(within(disk, parts)))
}

fn empty(entry: &[u8; 16]) -> bool {
    entry[4] == 0 || u32_at(entry, 12) == 0
}

fn extended(entry: &[u8; 16]) -> bool {
    matches!(entry[4], 0x05 | 0x0F | 0x85) && !empty(entry)
}

/// The parts that begin on the disk, in the order that they have on it.
fn within(disk: &dyn Bytes, mut parts: Vec<Entry>) -> Vec<Entry> {
    parts.retain(|part| part.start < disk.length());
    parts.sort_by_key(|part| (part.start, part.number));
    parts
}

/// The stretches of a disk of `length` that are in none of `parts`, as a start and a length. A table is in the first MiB
/// and in the last.
pub(crate) fn free(parts: &[Entry], length: u64) -> Vec<(u64, u64)> {
    let mut free = Vec::new();
    let mut from = MIB;
    let end = (length / MIB).saturating_sub(1) * MIB;
    let starts = parts
        .iter()
        .map(|part| (part.start, part.start.saturating_add(part.length)));
    for (start, stop) in starts.chain([(end, end)]) {
        let until = start.min(end) / MIB * MIB;
        if until > from {
            free.push((from, until - from));
        }
        from = from.max(stop.checked_next_multiple_of(MIB).unwrap_or(u64::MAX));
    }
    free
}
