// SPDX-License-Identifier: BUSL-1.1
//! What a listing says of whether a change can be made, and the words for why not.

use crate::disk::Etag;
use crate::{Change, Disk, Format, Has, Holds, NotAnswered, Part, Space, Table, Use, Why};

const MIB: u64 = 1 << 20;

fn disk(has: Has) -> Disk {
    Disk {
        name: "sda".to_owned(),
        model: "M".to_owned(),
        serial: "S".to_owned(),
        attached: String::new(),
        length: 100 * MIB,
        sector: 512,
        removable: false,
        read_only: false,
        has,
        also: None,
        uses: Vec::new(),
        protected: None,
        etag: Etag([0; 32]),
    }
}

fn part(number: u64, start: u64, length: u64, kind: &str) -> Space {
    let holds = Holds::Filesystem {
        kind: kind.to_owned(),
        name: String::new(),
        used: None,
        asleep: (kind != "ntfs").then_some(false),
    };
    let (start, length) = (start * MIB, length * MIB);
    Space::Part(Part {
        number,
        name: String::new(),
        start,
        length,
        holds,
        uses: Vec::new(),
        protected: None,
    })
}

fn free(start: u64, length: u64) -> Space {
    Space::Free {
        start: start * MIB,
        length: length * MIB,
    }
}

fn divided(table: Table) -> Disk {
    disk(Has::Parts(
        table,
        vec![
            free(1, 9),
            part(1, 10, 20, "ntfs"),
            free(30, 10),
            part(2, 40, 20, "xfs"),
            free(60, 39),
        ],
    ))
}

fn make(start: u64, length: u64) -> Change {
    Change::Make {
        start: start * MIB,
        length: length * MIB,
        format: None,
        name: String::new(),
    }
}

fn resize(number: u64, length: u64) -> Change {
    Change::Resize {
        number,
        length: length * MIB,
    }
}

fn image(number: Option<u64>, length: u64) -> Change {
    Change::Image {
        number,
        length: Some(length),
        mark: Vec::new(),
    }
}

fn format(number: Option<u64>, name: &str) -> Change {
    Change::Format {
        number,
        format: number.map(|_| Format::Ext4),
        name: name.to_owned(),
    }
}

#[test]
fn a_part_fits_where_nothing_is() {
    let divided = divided(Table::Gpt);
    for (start, length) in [(1, 9), (1, 1), (9, 1), (30, 10), (60, 39)] {
        assert_eq!(
            divided.allows(&make(start, length)),
            Ok(()),
            "{start}+{length}"
        );
    }
    for (start, length) in [
        (0, 5),
        (1, 10),
        (9, 2),
        (29, 2),
        (30, 11),
        (60, 40),
        (1, 0),
        (200, 1),
    ] {
        assert_eq!(
            divided.allows(&make(start, length)),
            Err(Why::NoRoom),
            "{start}+{length}"
        );
    }
    let odd = Change::Make {
        start: MIB + 512,
        length: MIB,
        format: None,
        name: String::new(),
    };
    assert_eq!(divided.allows(&odd), Err(Why::NoRoom));
    let endless = Change::Make {
        start: MIB,
        length: u64::MAX,
        format: None,
        name: String::new(),
    };
    assert_eq!(divided.allows(&endless), Err(Why::NoRoom));
    // On a disk with nothing, all but the first and the last MiB.
    let empty = disk(Has::Whole(Holds::Empty));
    assert_eq!(empty.allows(&make(1, 98)), Ok(()));
    assert_eq!(empty.allows(&make(1, 99)), Err(Why::NoRoom));
    assert_eq!(empty.allows(&make(0, 1)), Err(Why::NoRoom));
    for has in [Has::Whole(Holds::Unknown), Has::Missized(4096)] {
        assert_eq!(disk(has).allows(&make(1, 1)), Err(Why::OnlyWhole));
    }
}

#[test]
fn a_part_grows_into_what_is_right_after_it() {
    let divided = divided(Table::Gpt);
    for length in [1, 19, 20, 21, 30] {
        assert_eq!(divided.allows(&resize(1, length)), Ok(()), "{length}");
    }
    for length in [0, 31] {
        assert_eq!(
            divided.allows(&resize(1, length)),
            Err(Why::NoRoom),
            "{length}"
        );
    }
    assert_eq!(divided.allows(&resize(2, 19)), Err(Why::NotResizable));
    assert_eq!(divided.allows(&resize(3, 19)), Err(Why::NoPart));
}

#[test]
fn an_older_table_is_only_replaced() {
    let divided = divided(Table::Mbr);
    for change in [make(1, 1), resize(1, 10), Change::Delete { number: 1 }] {
        assert_eq!(divided.allows(&change), Err(Why::OldTable));
    }
    for change in [
        format(Some(1), ""),
        format(None, ""),
        image(Some(1), 20 * MIB),
        image(None, 100 * MIB),
    ] {
        assert_eq!(divided.allows(&change), Ok(()));
    }
}

#[test]
fn a_disk_image_can_be_as_large_as_its_place() {
    let divided = divided(Table::Gpt);
    assert_eq!(divided.allows(&image(Some(1), 20 * MIB)), Ok(()));
    assert_eq!(
        divided.allows(&image(Some(1), 20 * MIB + 1)),
        Err(Why::NoRoom)
    );
    assert_eq!(divided.allows(&image(None, 100 * MIB)), Ok(()));
    assert_eq!(
        divided.allows(&image(None, 100 * MIB + 1)),
        Err(Why::NoRoom)
    );
    let unknown = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    assert_eq!(divided.allows(&unknown), Ok(()));
    for (length, allows) in [(256, Ok(())), (257, Err(Why::TooLong))] {
        assert_eq!(
            divided.allows(&format(Some(1), &"x".repeat(length))),
            allows
        );
        let marked = Change::Image {
            number: None,
            length: None,
            mark: vec![0; length],
        };
        assert_eq!(divided.allows(&marked), allows);
    }
}

#[test]
fn what_is_in_the_way_is_said_first() {
    let change = |to: &dyn Fn(&mut Disk)| {
        let mut disk = divided(Table::Gpt);
        to(&mut disk);
        disk
    };
    let of = |disk: &mut Disk, number: u64, to: &dyn Fn(&mut Part)| {
        let Has::Parts(_, spaces) = &mut disk.has else {
            panic!()
        };
        spaces.iter_mut().for_each(|space| match space {
            Space::Part(part) if part.number == number => to(part),
            _ => {}
        });
    };
    let every = [
        make(1, 1),
        resize(1, 10),
        Change::Delete { number: 1 },
        format(None, ""),
        image(Some(1), 1),
    ];
    let read_only = change(&|disk| disk.read_only = true);
    let protected = change(&|disk| disk.protected = Some("no".to_owned()));
    for change in &every {
        assert_eq!(read_only.allows(change), Err(Why::ReadOnly));
        assert_eq!(
            protected.allows(change),
            Err(Why::Protected("no".to_owned()))
        );
    }
    // What is said of a part is of that part, and of the whole.
    // What is protected is said to be, though it is in use as well.
    let part = change(&|disk| {
        of(disk, 2, &|part| {
            part.protected = Some("no".to_owned());
            part.uses = vec![Use::Mounted("/".to_owned())];
        });
        disk.uses = vec![Use::Open("a program".to_owned())];
    });
    // So it is where the disk as a whole is in use.
    let under = change(&|disk| {
        of(disk, 2, &|part| part.protected = Some("no".to_owned()));
        disk.uses = vec![Use::Under("md0".to_owned())];
    });
    assert_eq!(
        under.allows(&format(Some(2), "")),
        Err(Why::Protected("no".to_owned()))
    );
    assert_eq!(part.allows(&format(Some(1), "")), Ok(()));
    assert_eq!(
        part.allows(&format(Some(2), "")),
        Err(Why::Protected("no".to_owned()))
    );
    assert_eq!(
        part.allows(&format(None, "")),
        Err(Why::Protected("no".to_owned()))
    );
    let used = change(&|disk| of(disk, 2, &|part| part.uses = vec![Use::Swap]));
    assert_eq!(used.allows(&Change::Delete { number: 1 }), Ok(()));
    assert_eq!(
        used.allows(&Change::Delete { number: 2 }),
        Err(Why::InUse(Use::Swap))
    );
    assert_eq!(used.allows(&format(None, "")), Err(Why::InUse(Use::Swap)));
    // What is right beside it can be changed.
    assert_eq!(used.allows(&make(30, 10)), Ok(()));
    assert_eq!(used.allows(&make(60, 1)), Ok(()));
    // A program that has the disk open can be one that watches it.
    let watched = change(&|disk| disk.uses = vec![Use::Open("smartd".to_owned())]);
    assert_eq!(watched.allows(&Change::Delete { number: 1 }), Ok(()));
    assert!(watched.allows(&format(None, "")).is_err());
    let member = change(&|disk| disk.also = Some(Holds::Member("raid".to_owned())));
    assert_eq!(
        member.allows(&Change::Delete { number: 1 }),
        Err(Why::OnlyWhole)
    );
    assert_eq!(member.allows(&format(None, "")), Ok(()));
    let asleep = change(&|disk| of(disk, 2, &|part| part.holds = Holds::Swap { asleep: true }));
    for change in [make(1, 1), Change::Delete { number: 1 }, resize(2, 5)] {
        assert_eq!(asleep.allows(&change), Err(Why::Asleep));
    }
    for change in [
        Change::Discard { number: 2 },
        Change::Delete { number: 2 },
        format(Some(2), ""),
        format(None, ""),
    ] {
        assert_eq!(asleep.allows(&change), Ok(()));
    }
    let divided = divided(Table::Gpt);
    assert_eq!(divided.allows(&Change::Discard { number: 1 }), Ok(()));
    assert_eq!(
        divided.allows(&Change::Discard { number: 2 }),
        Err(Why::NotAsleep)
    );
    assert_eq!(
        divided.allows(&Change::Mend { number: 1 }),
        Err(Why::NotMendable)
    );
}

#[test]
fn what_a_change_erases_is_known_before_it_is_asked_for() {
    let divided = divided(Table::Gpt);
    let erased = |change: &Change| {
        let (parts, whole) = divided.erased_by(change);
        (
            parts.iter().map(|part| part.number).collect::<Vec<_>>(),
            whole,
        )
    };
    for change in [
        make(1, 1),
        resize(1, 10),
        Change::Discard { number: 1 },
        Change::Mend { number: 1 },
    ] {
        assert_eq!(erased(&change), (vec![], false));
    }
    for change in [
        Change::Delete { number: 2 },
        format(Some(2), ""),
        image(Some(2), 1),
    ] {
        assert_eq!(erased(&change), (vec![2], false));
    }
    for change in [format(None, ""), image(None, 1)] {
        assert_eq!(erased(&change), (vec![1, 2], true));
    }
}

#[test]
fn a_disk_is_known_again_by_its_model_serial_and_size() {
    let one = divided(Table::Gpt);
    let target = one.target();
    let other = |to: &dyn Fn(&mut Disk)| {
        let mut disk = divided(Table::Mbr);
        disk.etag = Etag([1; 32]);
        to(&mut disk);
        assert_eq!(disk.target().is_same(&target), disk.is(&target));
        disk.is(&target)
    };
    assert_eq!(
        (target.model(), target.serial(), target.length()),
        ("M", "S", 100 * MIB)
    );
    assert!(other(&|_| {}));
    assert!(!other(&|disk| disk.model.push('x')));
    assert!(!other(&|disk| disk.serial.push('x')));
    assert!(!other(&|disk| disk.length += 1));
}

#[test]
fn each_why_goes_over_as_it_is_and_is_in_words_of_its_own() {
    let said = || "said so".to_owned();
    let uses = [
        Use::Mounted(said()),
        Use::Swap,
        Use::Under(said()),
        Use::Open(said()),
        Use::Held,
    ];
    let mut whys: Vec<_> = uses.into_iter().map(Why::InUse).collect();
    whys.extend([
        Why::Changed,
        Why::Protected(said()),
        Why::Twins,
        Why::Asleep,
        Why::NotAsleep,
        Why::Unchecked,
    ]);
    whys.extend([
        Why::NotResizable,
        Why::OldTable,
        Why::OnlyWhole,
        Why::NoPart,
        Why::NoRoom,
        Why::ReadOnly,
        Why::Busy,
    ]);
    whys.extend([
        Why::NoJournal,
        Why::Journal(said()),
        Why::TooMuch,
        Why::Stopped,
        Why::OtherImage,
        Why::Missized,
    ]);
    whys.extend([
        Why::Disk {
            at: 7,
            said: said(),
        },
        Why::Differs { at: 7 },
        Why::Disturbed { at: 7 },
    ]);
    whys.extend([
        Why::Missing(said()),
        Why::Tool("a tool said so".to_owned()),
        Why::NotReversible,
        Why::TooLong,
    ]);
    whys.extend([
        Why::Unclosed,
        Why::NotMendable,
        Why::OddTable,
        Why::Unlisted(said()),
        Why::OnlyPart,
        Why::OtherChange,
        Why::Unsure,
    ]);
    let mut words: Vec<_> = whys.iter().map(ToString::to_string).collect();
    #[cfg(target_os = "linux")]
    for why in &whys {
        let (code, text, at) = why.code();
        assert_eq!(Why::of(code, text, at).as_ref(), Some(why));
    }
    assert_eq!(
        NotAnswered::Refused(Why::NoRoom).to_string(),
        Why::NoRoom.to_string()
    );
    words.extend(
        [NotAnswered::NoChange, NotAnswered::Lost, NotAnswered::Fault].map(|why| why.to_string()),
    );
    assert_eq!(Use::Swap.to_string(), "it is used as swap");
    assert!(words.iter().all(|words| words.contains(' ')), "{words:?}");
    let count = words.len();
    words.sort();
    words.dedup();
    assert_eq!(words.len(), count);
    assert_eq!(Why::of(0, String::new(), 0), None);
}

#[test]
fn a_change_goes_over_as_it_is_and_nothing_else_is_one() {
    let name = || "Größe".to_owned();
    let mut each = vec![
        make(1, 2),
        resize(3, 4),
        format(None, "x"),
        image(Some(5), 0),
        image(None, 6),
        // There is no part 0, and it isn't the whole disk.
        format(Some(0), "x"),
        image(Some(0), 0),
        image(Some(u64::MAX), u64::MAX),
    ];
    for format in [
        None,
        Some(Format::Ntfs),
        Some(Format::Ext4),
        Some(Format::Fat),
    ] {
        each.push(Change::Make {
            start: 1,
            length: 2,
            format,
            name: name(),
        });
        each.push(Change::Format {
            number: Some(7),
            format,
            name: name(),
        });
    }
    each.extend([
        Change::Delete { number: 8 },
        Change::Discard { number: 9 },
        Change::Mend { number: 10 },
    ]);
    each.push(Change::Image {
        number: None,
        length: None,
        mark: vec![1, 2],
    });
    for change in each {
        let bytes = change.to_bytes();
        assert_eq!(Change::from_bytes(&bytes).as_ref(), Some(&change));
        assert_eq!(Change::from_bytes(&bytes[..bytes.len() - 1]), None);
        assert_eq!(Change::from_bytes(&[&bytes[..], &[0]].concat()), None);
    }
    assert_eq!(
        Change::from_bytes(&format(None, &"x".repeat(257)).to_bytes()),
        None
    );
    let target = divided(Table::Gpt).target();
    let bytes = target.to_bytes();
    assert_eq!(crate::Target::from_bytes(&bytes), Some(target));
    assert_eq!(crate::Target::from_bytes(&bytes[1..]), None);
    assert_eq!(
        crate::Target::from_bytes(&[&bytes[..], &[0]].concat()),
        None
    );
}

#[test]
fn the_stretches_of_a_disk_image_go_over_in_few_messages() {
    use crate::asking::unpacked;
    use crate::serving::packed;
    let all: Vec<_> = (1..=4000_u64).map(|n| (n << 24, [n as u8; 32])).collect();
    let (mut left, mut came, mut messages) = (all.iter().copied().collect(), Vec::new(), 0);
    loop {
        let message = packed(&mut left);
        if message.is_empty() {
            break;
        }
        assert!(message.len() <= 65536 && unpacked(&mut came, &message));
        messages += 1;
    }
    assert_eq!((messages, &came), (3, &all));
    // One that ends where the last one did, or before it, and one that isn't whole.
    let one = |end: u64| [&end.to_le_bytes()[..], &[7; 32]].concat();
    for nonsense in [one(4000 << 24), one(5), one(5000 << 24)[..39].to_vec()] {
        assert!(!unpacked(&mut came.clone(), &nonsense));
    }
    assert!(!unpacked(&mut Vec::new(), &one(0)) && unpacked(&mut Vec::new(), &one(1)));
}

#[test]
fn a_sleep_is_discarded_where_there_is_one_or_a_windows_can_have_one() {
    let discard = Change::Discard { number: 1 };
    for (kind, asleep, allowed) in [
        ("ntfs", Some(true), Ok(())),
        ("ntfs", None, Ok(())),
        ("ntfs", Some(false), Err(Why::NotAsleep)),
        ("ext4", None, Err(Why::NotAsleep)),
    ] {
        let mut disk = divided(Table::Gpt);
        let Has::Parts(_, spaces) = &mut disk.has else {
            panic!("it has parts")
        };
        for space in spaces {
            if let Space::Part(part) = space
                && part.number == 1
            {
                part.holds = Holds::Filesystem {
                    kind: kind.to_owned(),
                    name: String::new(),
                    used: None,
                    asleep,
                };
            }
        }
        assert_eq!(disk.allows(&discard), allowed, "{kind} {asleep:?}");
        // While a system is asleep there, nothing else of the disk is changed.
        let other = disk.allows(&Change::Delete { number: 2 });
        assert_eq!(other == Err(Why::Asleep), asleep == Some(true));
    }
}
