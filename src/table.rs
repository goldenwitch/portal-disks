// SPDX-License-Identifier: BUSL-1.1
//! How a disk is divided: its table of parts, read as Linux reads it.

use std::io;

use crate::bytes::{Bytes, u32_at, u64_at};

/// Parts begin and end at a multiple of this, so what is smaller is no free space.
const MIB: u64 = 1 << 20;

/// The sizes that sectors have.
pub(crate) const SECTORS: [u64; 2] = [512, 4096];

/// The most bytes of a table's entries, which is 1,024 parts. It is mostly 128.
const ENTRIES: u64 = 128 << 10;

/// The most parts in an extended part, whose chain could go in a circle.
const LOGICAL: u64 = 128;

/// What the start of a disk says of how it is divided.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Table {
    Gpt(Vec<Entry>),
    Mbr(Vec<Entry>),
    /// A GPT for sectors of this other size, with these parts.
    Missized(u64, Vec<Entry>),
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
        for other in SECTORS {
            if other != sector
                && let Some(entries) = gpt(disk, other)?
            {
                return Ok(Table::Missized(other, entries));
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
pub(crate) fn half(disk: &dyn Bytes, sector: u64, at: u64) -> io::Result<Option<Vec<Entry>>> {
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
    let mut number = 5;
    for (entry, own) in first_four.iter().zip(1..) {
        if empty(entry) {
            continue;
        }
        if !extended(entry) {
            parts.push(part(own, entry, 0));
            continue;
        }
        // Each sector in the chain has a part, from there, and where the next is, from the extended part's start. They
        // can be in any of its four entries. Linux takes the last two only if they are in the extended part.
        let outer = u64::from(u32_at(entry, 8));
        let end = outer + u64::from(u32_at(entry, 12));
        let mut at = outer;
        for _ in 0..LOGICAL {
            let mut link = [0; 512];
            if (at + 1) * sector > disk.length() {
                break;
            }
            disk.read_at(&mut link, at * sector)?;
            if link[510..] != [0x55, 0xAA] {
                break;
            }
            let link = entries(&link);
            for (one, slot) in link.iter().zip(0..) {
                let start = at + u64::from(u32_at(one, 8));
                let outside = start + u64::from(u32_at(one, 12)) > end;
                if !empty(one) && !extended(one) && !(slot > 1 && outside) {
                    parts.push(part(number, one, at));
                    number += 1;
                }
            }
            let Some(next) = link.iter().find(|entry| extended(entry)) else {
                break;
            };
            at = outer + u64::from(u32_at(next, 8));
        }
    }
    Ok(Table::Mbr(within(disk, parts)))
}

/// As Linux has it, which lists a part of kind 0 if it has a length, as on a disk image to install from.
fn empty(entry: &[u8; 16]) -> bool {
    u32_at(entry, 12) == 0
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

/// A disk of which one place reads as something else, which no table has.
struct Without<'a> {
    disk: &'a dyn Bytes,
    from: u64,
    end: u64,
}

impl Bytes for Without<'_> {
    fn length(&self) -> u64 {
        self.disk.length()
    }

    fn read_at(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        self.disk.read_at(into, at)?;
        let end = at + into.len() as u64;
        let (first, last) = (self.from.clamp(at, end), self.end.clamp(at, end));
        into[(first - at) as usize..(last - at) as usize].fill(0xA5);
        Ok(())
    }
}

/// Whether a part has none of the table, which is then the same whatever is written to the part.
pub(crate) fn is_apart(
    disk: &dyn Bytes,
    sector: u64,
    (start, length): (u64, u64),
) -> io::Result<bool> {
    let without = Without {
        disk,
        from: start,
        end: start.saturating_add(length),
    };
    let table = read(disk, sector)?;
    if table != read(&without, sector)? {
        return Ok(false);
    }
    // Either half of a GPT is read where the other isn't whole, and both count. Another table's disk can have one left from before.
    let halves = |disk: &dyn Bytes| {
        [1, disk.length() / sector - 1].map(|at| half(disk, sector, at).unwrap_or_default())
    };
    Ok(!matches!(table, Table::Gpt(_)) || halves(disk) == halves(&without))
}
