// SPDX-License-Identifier: BUSL-1.1
//! The marks by which each kind of thing is known, and disks that make no sense.

use super::{Held, MIB};
use crate::Holds;
use crate::bytes::Bytes;
use crate::holds;
use crate::table::{self, Entry, Table};

/// Four MiB with these bytes in these places.
fn with(marks: &[(usize, &[u8])]) -> Held {
    let mut bytes = vec![0; 4 * MIB as usize];
    for (at, mark) in marks {
        bytes[*at..][..mark.len()].copy_from_slice(mark);
    }
    Held::of(bytes)
}

fn found(marks: &[(usize, &[u8])]) -> Holds {
    holds::read(&with(marks)).expect("read").0
}

fn named(kind: &str, name: &str, used: Option<u64>) -> Holds {
    Holds::Filesystem {
        kind: kind.to_owned(),
        name: name.to_owned(),
        used,
        asleep: (!matches!(kind, "ntfs" | "btrfs" | "xfs")).then_some(false),
    }
}

const RAID: [u8; 4] = [0xFC, 0x4E, 0x2B, 0xA9];

/// The record of a RAID of version 1, that says that it is at `place`.
fn raid(place: u64) -> Vec<u8> {
    let mut record = vec![0; 256];
    record[..4].copy_from_slice(&RAID);
    record[4] = 1;
    record[144..152].copy_from_slice(&(place / 512).to_le_bytes());
    record
}

#[test]
fn each_kind_of_thing_is_known_by_its_mark() {
    assert_eq!(found(&[]), Holds::Empty);
    assert_eq!(found(&[(100, b"x")]), Holds::Unknown);
    assert_eq!(found(&[(4 * MIB as usize - 1, b"x")]), Holds::Unknown);
    assert_eq!(
        found(&[(0, b"LUKS\xBA\xBE")]),
        Holds::Encrypted("luks".to_owned())
    );
    assert_eq!(
        found(&[(3, b"-FVE-FS-")]),
        Holds::Encrypted("bitlocker".to_owned())
    );
    let to_go = b"\x3B\xD6\x67\x49\x29\x2E\xD8\x4A\x83\x99\xF6\xA3\x39\xE3\xD0\x01";
    let to_go: [(usize, &[u8]); 3] = [(82, b"FAT32   "), (510, &[0x55, 0xAA]), (424, to_go)];
    assert_eq!(found(&to_go), Holds::Encrypted("bitlocker".to_owned()));
    let vmfs = MIB as usize;
    assert_eq!(
        found(&[(vmfs, &[0x0D, 0xD0, 0x01, 0xC0])]),
        named("vmfs", "", None)
    );
    // Nothing is before the first MiB, and something after it.
    assert_eq!(found(&[(2 * vmfs - 1, b"x")]), Holds::Unknown);
    for sector in 0..4 {
        let marks: [(usize, &[u8]); 2] = [
            (sector * 512, b"LABELONE"),
            (sector * 512 + 24, b"LVM2 001"),
        ];
        assert_eq!(found(&marks), Holds::Member("lvm".to_owned()));
        assert_eq!(found(&marks[..1]), Holds::Unknown);
    }
    assert_eq!(found(&[(3, b"EXFAT   ")]), named("exfat", "", None));
    assert_eq!(
        found(&[(0, b"XFSB"), (108, b"data")]),
        named("xfs", "data", None)
    );
    let used = &5000_u64.to_le_bytes();
    let btrfs: [(usize, &[u8]); 4] = [
        (65600, b"_BHRfS_M"),
        (65835, b"pool"),
        (65656, used),
        (65672, &[1]),
    ];
    assert_eq!(found(&btrfs), named("btrfs", "pool", Some(5000)));
    // On two disks, the count is of both.
    let two = [btrfs[0], btrfs[1], btrfs[2], (65672, &[2])];
    assert_eq!(found(&two), named("btrfs", "pool", None));
    assert_eq!(
        found(&[(32769, b"CD001"), (32808, b"INSTALLER   ")]),
        named("iso9660", "INSTALLER", None)
    );
    let asleep = |asleep| Holds::Swap { asleep };
    assert_eq!(found(&[(4086, b"SWAPSPACE2")]), asleep(false));
    for mark in [b"S1SUSPEND", b"S2SUSPEND", b"ULSUSPEND"] {
        assert_eq!(found(&[(4086, mark)]), asleep(true));
    }
}

#[test]
fn a_part_of_one_mebibyte_has_room_for_a_raid() {
    for (length, holds) in [
        (MIB, Holds::Member("raid".to_owned())),
        (MIB - 512, Holds::Unknown),
    ] {
        let mut bytes = vec![0; length as usize];
        bytes[(length / 65536 - 1) as usize * 65536..][..4].copy_from_slice(&RAID);
        assert_eq!(holds::read(&Held::of(bytes)).expect("read").0, holds);
    }
}

#[test]
fn a_fat_filesystem_is_told_from_another_by_its_number() {
    for (kind, at, number) in [
        (b"FAT32   ", 82, 67),
        (b"FAT16   ", 54, 39),
        (b"FAT12   ", 54, 39),
    ] {
        let held = with(&[(at, kind), (510, &[0x55, 0xAA]), (number, b"1234")]);
        assert_eq!(holds::read(&held).expect("read").1, b"1234");
    }
}

/// A FAT filesystem with these entries in its root folder.
fn fat(wide: bool, entries: &[(&[u8; 11], u8)]) -> Holds {
    // Sectors of 512 bytes, four of them to a cluster, one before the two tables, and those of three each.
    let mut marks: Vec<(usize, Vec<u8>)> = vec![
        (510, vec![0x55, 0xAA]),
        (11, vec![0, 2]),
        (13, vec![4]),
        (14, vec![1]),
        (16, vec![2]),
    ];
    let root = if wide {
        // The root folder is in cluster 5, the first of which is 2.
        marks.extend([
            (82, b"FAT32   ".to_vec()),
            (71, b"OLD NAME   ".to_vec()),
            (36, vec![3]),
            (44, vec![5]),
        ]);
        (7 + 3 * 4) * 512
    } else {
        marks.extend([
            (54, b"FAT16   ".to_vec()),
            (43, b"OLD NAME   ".to_vec()),
            (22, vec![3]),
            (17, vec![64]),
        ]);
        7 * 512
    };
    for (n, (name, kind)) in entries.iter().enumerate() {
        marks.push((root + 32 * n, [&name[..], &[*kind]].concat()));
    }
    let marks: Vec<_> = marks.iter().map(|(at, mark)| (*at, &mark[..])).collect();
    found(&marks)
}

#[test]
fn a_fat_filesystem_is_called_as_its_root_folder_says() {
    for wide in [false, true] {
        let file = (b"A       TXT", 0x20);
        let piece = (b"Aa\0.\0t\0x\0t\0", 0x0F);
        let deleted = (b"\xE5LD        ", 0x08);
        let entries = [
            piece,
            file,
            deleted,
            (b"STICK      ", 0x28),
            (b"SECOND     ", 0x08),
        ];
        assert_eq!(fat(wide, &entries), named("fat", "STICK", None));
        assert_eq!(fat(wide, &entries[..3]), named("fat", "", None));
        // What comes after an empty entry isn't there.
        assert_eq!(
            fat(wide, &[(&[0; 11], 0), entries[3]]),
            named("fat", "", None)
        );
    }
    // It ends in the mark of a first sector too, and a root folder that isn't there has no name.
    let marks: [(usize, &[u8]); 2] = [(82, b"FAT32   "), (510, &[0x55, 0xAA])];
    assert_eq!(found(&marks[..1]), Holds::Unknown);
    for cluster in [0, 1, 0xFF] {
        let marks = [
            marks[0],
            marks[1],
            (11, &[0, 2]),
            (13, &[128]),
            (44, &[cluster]),
        ];
        assert_eq!(found(&marks), named("fat", "", None));
    }
}

#[test]
fn an_ext_filesystem_is_told_by_what_it_can_do() {
    let ext = |compatible: u8, incompatible: u8, read_only: u8| {
        let ext: [(usize, &[u8]); 8] = [
            (1024 + 56, &[0x53, 0xEF]),
            (1024 + 92, &[compatible]),
            (1024 + 96, &[incompatible]),
            (1024 + 100, &[read_only]),
            // 100 blocks of 4 KiB, of which 40 are free, and then what counts only with 64 bits.
            (1024 + 4, &[100]),
            (1024 + 12, &[40]),
            (1024 + 24, &[2]),
            // It was closed properly.
            (1024 + 58, &[1]),
        ];
        let high: [(usize, &[u8]); 1] = [(1024 + 336, &[1])];
        found(&[&ext[..], &high].concat())
    };
    let small = Some(60 * 4096);
    assert_eq!(ext(0, 0x02, 0x03), named("ext2", "", small));
    assert_eq!(ext(0x04, 0x12, 0x07), named("ext3", "", small));
    assert_eq!(ext(0x04, 0x42, 0), named("ext4", "", small));
    // It is mounted, or wasn't closed properly, and the count can be an old one.
    let unclosed = |used| Holds::Filesystem {
        kind: "ext4".to_owned(),
        name: String::new(),
        used,
        asleep: None,
    };
    assert_eq!(ext(0x04, 0x46, 0), unclosed(None));
    assert_eq!(ext(0x04, 0x02, 0x08), named("ext4", "", small));
    assert_eq!(
        ext(0x04, 0xC2, 0),
        named("ext4", "", Some(((1 << 32) + 60) * 4096))
    );
}

#[test]
fn numbers_that_make_no_sense_are_not_counted() {
    let closed: (usize, &[u8]) = (1082, &[1]);
    let fewer: [(usize, &[u8]); 3] = [(1080, &[0x53, 0xEF]), (1024 + 12, &[40]), closed];
    assert_eq!(found(&fewer), named("ext2", "", None));
    let blocks: [(usize, &[u8]); 4] = [
        closed,
        (1080, &[0x53, 0xEF]),
        (1024 + 4, &[0xFF; 4]),
        (1024 + 24, &[60]),
    ];
    assert_eq!(found(&blocks), named("ext2", "", None));
    // One that doesn't say that it was closed can be in use by a system that sleeps.
    let Holds::Filesystem { asleep, .. } = found(&fewer[..2]) else {
        panic!("it is a filesystem")
    };
    assert_eq!(asleep, None);
}

#[test]
fn a_raid_is_known_by_a_record_in_any_of_its_places() {
    let member = Holds::Member("raid".to_owned());
    let end = 4 * MIB;
    let filesystem: (usize, &[u8]) = (1080, &[0x53, 0xEF]);
    for place in [0, 4096, end - 8192] {
        let held = with(&[filesystem, (place as usize, &raid(place))]);
        assert_eq!(holds::read(&held).expect("read").0, member, "{place}");
        assert_eq!(
            holds::whole(&held).expect("read").expect("a RAID").0,
            member,
            "{place}"
        );
        // One that is of a part, and by chance in this place of the disk.
        let other = with(&[filesystem, (place as usize, &raid(place + 512))]);
        assert_eq!(holds::whole(&other).expect("read"), None);
    }
    let older = with(&[filesystem, ((end - 65536) as usize, &RAID)]);
    assert_eq!(holds::read(&older).expect("read").0, member);
    assert_eq!(holds::whole(&older).expect("read"), None);
    // The place where version 1 has it, by the older version.
    let neither = with(&[filesystem, ((end - 8192) as usize, &RAID)]);
    assert_eq!(holds::whole(&neither).expect("read"), None);
}

#[test]
fn a_part_can_be_smaller_than_what_is_looked_at() {
    for length in [0, 512, 4096, 65536, MIB as usize - 512, MIB as usize] {
        let empty = Held::of(vec![0; length]);
        assert_eq!(holds::read(&empty).expect("read").0, Holds::Empty);

        assert_eq!(table::read(&empty, 512).expect("read"), Table::None);
    }
}

#[test]
fn an_end_that_can_not_be_read_hides_nothing_that_the_start_says() {
    let mut held = with(&[(3, b"NTFS    ")]);
    held.readable = 2 * MIB;
    assert_eq!(holds::read(&held).expect("read").0, named("ntfs", "", None));
}

fn entry(start: u64, length: u64) -> Entry {
    Entry {
        number: 1,
        name: String::new(),
        start,
        length,
        marks: Vec::new(),
    }
}

#[test]
fn free_space_is_whole_mebibytes_that_no_part_has() {
    let free = |parts: &[(u64, u64)], length: u64| {
        let parts: Vec<_> = parts
            .iter()
            .map(|&(start, length)| entry(start, length))
            .collect();
        table::free(&parts, length)
    };
    let mib = MIB;
    assert_eq!(free(&[], 10 * mib), [(mib, 8 * mib)]);
    assert_eq!(free(&[], 10 * mib + 512), [(mib, 8 * mib)]);
    assert_eq!(free(&[(mib, 8 * mib)], 10 * mib), []);
    assert_eq!(
        free(&[(2 * mib + 1, mib)], 10 * mib),
        [(mib, mib), (4 * mib, 5 * mib)]
    );
    // One inside another, and one that goes on past the end.
    assert_eq!(
        free(&[(mib, 4 * mib), (2 * mib, mib)], 10 * mib),
        [(5 * mib, 4 * mib)]
    );
    assert_eq!(free(&[(3 * mib, u64::MAX)], 10 * mib), [(mib, 2 * mib)]);
    assert_eq!(free(&[], mib), []);
    assert_eq!(free(&[], 0), []);
}

/// A GPT for sectors of `sector` bytes with one part, whose header and entries `change` can change before they are summed.
fn gpt(sector: usize, change: impl Fn(&mut Vec<u8>, &mut Vec<u8>)) -> Held {
    let mut entries = vec![0; 128 * 128];
    entries[..16].fill(1);
    entries[32..40].copy_from_slice(&256_u64.to_le_bytes());
    entries[40..48].copy_from_slice(&511_u64.to_le_bytes());
    let mut header = b"EFI PART\0\0\x01\0\x5C\0\0\0".to_vec();
    header.resize(512, 0);
    for (at, number) in [(24, 1_u64), (72, 2)] {
        header[at..][..8].copy_from_slice(&number.to_le_bytes());
    }
    header[80] = 128;
    header[84] = 128;
    change(&mut header, &mut entries);
    let sum = crc32fast::hash(&entries);
    header[88..92].copy_from_slice(&sum.to_le_bytes());
    let length = usize::from(header[12]) | usize::from(header[13]) << 8;
    let sum = crc32fast::hash(&header[..length.min(512)]);
    header[16..20].copy_from_slice(&sum.to_le_bytes());
    with(&[
        (450, &[0xEE]),
        (510, &[0x55, 0xAA]),
        (sector, &header),
        (2 * sector, &entries),
    ])
}

#[test]
fn a_gpt_is_read_in_the_disk_s_own_sectors() {
    for (sector, other) in [(512, 4096), (4096, 512)] {
        let held = gpt(sector as usize, |_, _| {});
        let Table::Gpt(parts) = table::read(&held, sector).expect("read") else {
            panic!("{sector}")
        };
        assert_eq!(
            (parts[0].start, parts[0].length),
            (256 * sector, 256 * sector)
        );
        assert_eq!(
            table::read(&held, other).expect("read"),
            Table::Missized(sector, parts)
        );
        // Without the sector that says that there is one, there is none.
        let mut bytes = held.bytes;
        bytes[450] = 0;
        assert_eq!(
            table::read(&Held::of(bytes), sector).expect("read"),
            Table::None
        );
    }
}

#[test]
fn a_gpt_that_makes_no_sense_is_none() {
    let none = |change: &dyn Fn(&mut Vec<u8>, &mut Vec<u8>)| {
        let held = gpt(512, change);
        assert_eq!(table::read(&held, 512).expect("read"), Table::None);
    };
    none(&|header, _| header[0] = 0);
    none(&|header, _| header[12] = 91);
    none(&|header, _| (header[12], header[13]) = (1, 2));
    none(&|header, _| header[24] = 2);
    // Too small, though all else about them is as it says.
    none(&|header, entries| {
        header[84] = 127;
        entries.truncate(127 * 128);
    });
    // Entries that are too small, too many, or not on the disk.
    none(&|header, _| header[84] = 127);
    none(&|header, _| header[82] = 1);
    none(&|header, _| header[72..80].fill(0xFF));
    none(&|header, _| header[74] = 1);
}

#[test]
fn a_part_that_is_not_on_the_disk_is_left_out() {
    let parts = |from: u64, to: u64| {
        let held = gpt(512, |_, entries| {
            entries[32..40].copy_from_slice(&from.to_le_bytes());
            entries[40..48].copy_from_slice(&to.to_le_bytes());
        });
        let Table::Gpt(parts) = table::read(&held, 512).expect("read") else {
            panic!("{from} {to}")
        };
        parts.len()
    };
    assert_eq!(parts(8191, 8191), 1);
    assert_eq!(parts(8192, 8193), 0);
    assert_eq!(parts(9, 8), 0);
    assert_eq!(parts(0, u64::MAX), 0);
    assert_eq!(parts(u64::MAX, u64::MAX), 0);
}

#[test]
fn a_first_half_that_can_not_be_read_is_not_the_end() {
    struct Bad(Held);
    impl Bytes for Bad {
        fn length(&self) -> u64 {
            self.0.length()
        }
        fn read_at(&self, into: &mut [u8], at: u64) -> std::io::Result<()> {
            if at == 512 {
                return Err(std::io::Error::other("a bad sector"));
            }
            self.0.read_at(into, at)
        }
    }
    // The second half is a header in the last sector, whose entries here are the first half's.
    let last = 4 * MIB / 512 - 1;
    let second = gpt(512, |header, _| {
        header[24..32].copy_from_slice(&last.to_le_bytes())
    });
    let mut bytes = second.bytes.clone();
    bytes[(last * 512) as usize..].copy_from_slice(&second.bytes[512..1024]);
    let Table::Gpt(parts) = table::read(&Bad(Held::of(bytes)), 512).expect("read") else {
        panic!("none")
    };
    assert_eq!(parts.len(), 1);
    let error = table::read(&Bad(gpt(512, |_, _| {})), 512).expect_err("neither half");
    assert_eq!(error.to_string(), "a bad sector");
}

#[test]
fn no_bytes_make_it_panic() {
    // Bytes that are as good as random, and the same each time.
    let mut state = 1_u64;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as u8
    };
    for round in 0..300 {
        let mut held = gpt(512, |_, _| {});
        for at in 0..256 {
            // The first entry of the MBR, or of the GPT, and a superblock.
            held.bytes[[446, 1024, 1024][round % 3] + at] = next();
        }
        held.bytes[510..512].copy_from_slice(&[0x55, 0xAA]);
        for sector in [512, 4096] {
            if let Table::Gpt(parts) | Table::Mbr(parts) = table::read(&held, sector).expect("read")
            {
                table::free(&parts, held.length());
            }
        }
        holds::read(&held).expect("read");
    }
}

#[test]
fn a_table_has_a_thousand_and_twenty_four_parts_at_most() {
    for (count, is_read) in [(1024_u32, true), (1025, false)] {
        let held = gpt(512, |header, entries| {
            header[80..84].copy_from_slice(&count.to_le_bytes());
            entries.resize(count as usize * 128, 0);
        });
        assert_eq!(
            matches!(table::read(&held, 512).expect("read"), Table::Gpt(_)),
            is_read
        );
    }
}

#[test]
fn a_gpt_can_be_told_of_in_any_entry_of_the_first_sector() {
    for slot in 0..4 {
        let mut held = gpt(512, |_, _| {});
        held.bytes[450] = 0;
        held.bytes[446 + 16 * slot + 4] = 0xEE;
        assert!(
            matches!(table::read(&held, 512).expect("read"), Table::Gpt(_)),
            "{slot}"
        );
    }
}

#[test]
fn a_new_table_leaves_room_for_itself_at_both_ends() {
    use crate::edit::Gpt;
    let empty = Held::of(vec![0; 4 * MIB as usize]);
    let last = 4 * MIB / 512 - 1;
    let halves = |start: u64, end: u64| {
        let mut table = Gpt::empty(512);
        table
            .make(start * 512, (end - start) * 512, false, "")
            .expect("made");
        table.halves(&empty).expect("read")
    };
    // The first sector, a header and 32 sectors of entries, and the last two of these again at the end.
    assert!(halves(33, 100).is_none());
    assert!(halves(34, 100).is_some());
    assert!(halves(100, last - 32).is_some());
    assert!(halves(100, last - 31).is_none());
    let [first, second] = halves(34, 100).expect("fits");
    let number =
        |of: &[u8], at: usize| u64::from_le_bytes(of[at..at + 8].try_into().expect("eight"));
    assert_eq!(
        (first.at, first.new.len(), second.at, second.new.len()),
        (0, 34 * 512, (last - 32) * 512, 33 * 512)
    );
    // Each header says where it is, where the other is, and from where to where parts can be.
    let (one, other) = (&first.new[512..], &second.new[32 * 512..]);
    assert_eq!(
        [24, 32, 40, 48, 72].map(|at| number(one, at)),
        [1, last, 34, last - 33, 2]
    );
    assert_eq!(
        [24, 32, 40, 48, 72].map(|at| number(other, at)),
        [last, 1, 34, last - 33, last - 32]
    );
}

#[test]
fn what_is_in_use_is_counted_from_any_block() {
    let mut in_use = crate::view::InUse::none(16 * 4096);
    in_use.take(5);
    in_use.take(6);
    in_use.free(6);
    let count = |from: u64, to: u64| in_use.bytes(from * 4096, to * 4096);
    assert_eq!(
        (count(0, 16), count(5, 6), count(6, 16), count(0, 5)),
        (4096, 4096, 0, 0)
    );
}

#[test]
fn a_new_id_says_that_it_is_random() {
    for _ in 0..200 {
        let id = crate::edit::random();
        // The version is in the high half of a number that is written with its low byte first.
        assert_eq!((id[7] >> 4, id[8] >> 6), (4, 2), "{id:?}");
    }
}

#[test]
fn a_part_that_has_any_of_the_table_is_not_apart_from_it() {
    use crate::edit::Gpt;
    use crate::table::is_apart;
    let mut disk = Held::of(vec![0; 4 * MIB as usize]);
    let mut table = Gpt::empty(512);
    table.make(MIB, MIB, false, "").expect("made");
    for half in table.halves(&disk).expect("read").expect("fits") {
        disk.bytes[half.at as usize..][..half.new.len()].copy_from_slice(&half.new);
    }
    let is_apart = |start: u64, length: u64| is_apart(&disk, 512, (start, length)).expect("read");
    let second = 4 * MIB - 33 * 512;
    assert!(is_apart(MIB, MIB) && is_apart(34 * 512, second - 34 * 512));
    assert!(!is_apart(0, 512) && !is_apart(33 * 512, MIB) && !is_apart(MIB, 3 * MIB));
    assert!(!is_apart(MIB, second + 512 - MIB) && !is_apart(4 * MIB - 512, 512));
}
