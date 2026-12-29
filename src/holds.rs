// SPDX-License-Identifier: BUSL-1.1
//! What is on a disk that isn't divided, or on a part, told by the marks that each kind of thing has near its start or its end.

use std::io;

use crate::bytes::{Bytes, u16_at, u32_at, u64_at};
use crate::disk::Holds;

const MIB: u64 = 1 << 20;

/// What was found, with the identifiers that it has for itself, for the disk's etag.
pub(crate) type Found = (Holds, Vec<u8>);

/// What is in `bytes`.
pub(crate) fn read(bytes: &dyn Bytes) -> io::Result<Found> {
    let length = bytes.length();
    let mut start = vec![0; length.min(MIB) as usize];
    bytes.read_at(&mut start, 0)?;
    let empty_start = start.iter().all(|&byte| byte == 0);
    // Each mark is in the first 128 KiB, so what is shorter reads as zeros.
    start.resize(start.len().max(128 << 10), 0);
    // A RAID or an encryption can hold a filesystem whose marks show too, so those are looked for first.
    if let Some(found) = wrapped(&start) {
        return Ok(found);
    }
    let raid = at_the_end(bytes);
    if let Ok(Some(found)) = raid {
        return Ok(found);
    }
    if let Some(found) = filesystem(&start) {
        return Ok(found);
    }
    raid?;
    let most = length.min(MIB);
    let mut end = vec![0; most as usize];
    bytes.read_at(&mut end, length - most)?;
    if empty_start && end.iter().all(|&byte| byte == 0) {
        Ok((Holds::Empty, Vec::new()))
    } else {
        Ok((Holds::Unknown, Vec::new()))
    }
}

/// The first bytes of a RAID's own record.
const RAID: u32 = 0xA92B_4EFC;

/// The RAID whose record is at `place`. Version 1 of a record says its own place: one that says another is of a part that ends
/// near the end of the disk.
fn raid(record: &[u8], place: u64) -> Option<Found> {
    let here = u32_at(record, 4) != 1 || u64_at(record, 144) == place / 512;
    (u32_at(record, 0) == RAID && here).then(|| (member("raid"), record[16..32].to_vec()))
}

/// What has the whole of a disk, though it can seem to have parts: they are those of what the RAID has.
pub(crate) fn whole(disk: &dyn Bytes) -> io::Result<Option<Found>> {
    let mut start = vec![0; 8192];
    if disk.length() < MIB {
        return Ok(None);
    }
    disk.read_at(&mut start, 0)?;
    if let Some(found) = wrapped(&start) {
        return Ok(Some(found));
    }
    let (place, record) = record_at(disk, ends(disk.length())[0])?;
    // The older version doesn't say its place, so there it can as well be the last part's.
    Ok(raid(&record, place).filter(|_| u32_at(&record, 4) == 1))
}

fn member(kind: &str) -> Holds {
    Holds::Member(kind.to_owned())
}

fn encrypted(kind: &str) -> Holds {
    Holds::Encrypted(kind.to_owned())
}

fn wrapped(start: &[u8]) -> Option<Found> {
    if start.starts_with(b"LUKS\xBA\xBE") {
        return Some((encrypted("luks"), start[168..208].to_vec()));
    }
    if start[3..].starts_with(b"-FVE-FS-") {
        return Some((encrypted("bitlocker"), start[160..192].to_vec()));
    }
    let lvm = start[..2048].as_chunks::<512>().0.iter();
    let mut lvm = lvm
        .filter(|sector| sector.starts_with(b"LABELONE") && sector[24..].starts_with(b"LVM2 001"));
    if let Some(sector) = lvm.next() {
        return Some((member("lvm"), sector[32..64].to_vec()));
    }
    [0, 4096]
        .into_iter()
        .find_map(|at| raid(&start[at..], at as u64))
}

/// Where a RAID of version 1 and one of the older version have a record at the end of `length` bytes.
fn ends(length: u64) -> [u64; 2] {
    [
        (length / 512 - 16) / 8 * 8 * 512,
        (length / 65536 - 1) * 65536,
    ]
}

fn record_at(bytes: &dyn Bytes, place: u64) -> io::Result<(u64, [u8; 256])> {
    let mut record = [0; 256];
    bytes.read_at(&mut record, place)?;
    Ok((place, record))
}

/// A RAID whose record is at the end, where its first bytes are those of what the RAID has.
fn at_the_end(bytes: &dyn Bytes) -> io::Result<Option<Found>> {
    if bytes.length() < MIB {
        return Ok(None);
    }
    for place in ends(bytes.length()) {
        let (place, record) = record_at(bytes, place)?;
        if let Some(found) = raid(&record, place) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// A name that is as long as its field, or ends at a zero or in spaces.
fn name(field: &[u8]) -> String {
    let end = field.iter().position(|&byte| byte == 0);
    let name = String::from_utf8_lossy(&field[..end.unwrap_or(field.len())]);
    name.trim_end().to_owned()
}

fn filesystem(start: &[u8]) -> Option<Found> {
    let of = |kind: &str, name: String, used: Option<u64>| Holds::Filesystem {
        kind: kind.to_owned(),
        name,
        used,
    };
    let signed = start[510..512] == [0x55, 0xAA];
    if start[3..].starts_with(b"NTFS    ") {
        return Some((of("ntfs", String::new(), None), start[72..80].to_vec()));
    }
    if start[3..].starts_with(b"EXFAT   ") {
        return Some((of("exfat", String::new(), None), start[100..104].to_vec()));
    }
    for (kind, at, label) in [
        ("FAT32   ", 82, 71),
        ("FAT16   ", 54, 43),
        ("FAT12   ", 54, 43),
    ] {
        if signed && start[at..].starts_with(kind.as_bytes()) {
            let label = Some(name(&start[label..label + 11])).filter(|label| label != "NO NAME");
            let ident = start[at - 15..at - 11].to_vec();
            return Some((of("fat", label.unwrap_or_default(), None), ident));
        }
    }
    if u16_at(start, 1024 + 56) == 0xEF53 {
        return Some(ext(&start[1024..2048]));
    }
    if start.starts_with(b"XFSB") {
        return Some((
            of("xfs", name(&start[108..120]), None),
            start[32..48].to_vec(),
        ));
    }
    let btrfs = &start[65536..];
    if btrfs[64..].starts_with(b"_BHRfS_M") {
        let used = u64_at(btrfs, 120);
        return Some((
            of("btrfs", name(&btrfs[299..555]), Some(used)),
            btrfs[32..48].to_vec(),
        ));
    }
    let swap = &start[4086..4096];
    let asleep = [&b"S1SUSPEND"[..], b"S2SUSPEND", b"ULSUSPEND"]
        .iter()
        .any(|mark| swap.starts_with(mark));
    if swap == b"SWAPSPACE2" || asleep {
        return Some((Holds::Swap { asleep }, start[1036..1052].to_vec()));
    }
    if start[32769..].starts_with(b"CD001") {
        return Some((
            of("iso9660", name(&start[32808..32840]), None),
            start[33581..33598].to_vec(),
        ));
    }
    None
}

/// An ext2, ext3 or ext4 filesystem, by its superblock.
fn ext(superblock: &[u8]) -> Found {
    let (compatible, incompatible, read_only) = (
        u32_at(superblock, 92),
        u32_at(superblock, 96),
        u32_at(superblock, 100),
    );
    // What ext3 has no way to read is ext4's.
    let kind = if incompatible & !0x16 != 0 || read_only & !0x7 != 0 {
        "ext4"
    } else if compatible & 0x4 != 0 {
        "ext3"
    } else {
        "ext2"
    };
    let wide = |low: usize, high: usize| {
        let high = if incompatible & 0x80 == 0 {
            0
        } else {
            u64::from(u32_at(superblock, high))
        };
        high << 32 | u64::from(u32_at(superblock, low))
    };
    let used = wide(4, 336).checked_sub(wide(12, 344));
    // A block is of 64 KiB at most.
    let block = Some(u32_at(superblock, 24)).filter(|&shift| shift <= 6);
    let holds = Holds::Filesystem {
        kind: kind.to_owned(),
        name: name(&superblock[120..136]),
        used: block
            .zip(used)
            .and_then(|(shift, used)| used.checked_mul(1024 << shift)),
    };
    (holds, superblock[104..120].to_vec())
}
