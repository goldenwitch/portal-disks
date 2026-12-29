// SPDX-License-Identifier: BUSL-1.1
//! Whole changes, on disks that are files of a computer that is made up, with a journal in a folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::{fs, io};

use tokio::sync::mpsc;

use super::MIB;
use super::made::{Computer, fill, parts, text, tool, write};
use crate::changer::{Changer, Fed, Work};
use crate::engine::Way;
use crate::linux::Linux;
use crate::{
    Change, CutOff, Disk, FolderJournal, Format, Has, Holds, Journal, Name, Outcome, Table, Use,
    Why,
};

const DONE: Outcome = Outcome::Done {
    windows_checks: false,
    restart: false,
};

/// A journal that can be cut off: it takes so many more records, and then nothing.
struct Cut {
    journal: FolderJournal,
    left: Mutex<Option<usize>>,
    /// Set once it was reached for after that.
    waited: AtomicBool,
}

impl Journal for Cut {
    fn changes(&self) -> io::Result<Vec<Name>> {
        self.journal.changes()
    }
    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
        self.journal.records(change)
    }
    fn add(&self, change: Name, record: &[u8]) -> io::Result<()> {
        let mut left = self.left.lock().expect("unpoisoned");
        if *left == Some(0) {
            self.waited.store(true, Ordering::SeqCst);
            return Err(io::Error::other("out of reach"));
        }
        *left = left.map(|left| left - 1);
        self.journal.add(change, record)
    }
    fn erase(&self, change: Name) -> io::Result<()> {
        self.journal.erase(change)
    }
}

/// A computer with a disk, and what changes it.
struct Bench {
    computer: Computer,
    disk: PathBuf,
    /// In a folder that is on a disk, as the journal wants.
    kept: tempfile::TempDir,
    changer: Arc<Changer>,
    journal: Arc<Cut>,
}

impl Bench {
    fn new(mib: u64) -> Self {
        Self::with(mib, |_, _| None)
    }

    fn with(
        mib: u64,
        protects: impl Fn(&Disk, Option<&crate::Part>) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        let computer = Computer::new();
        let disk = computer.disk("sda", mib, "ata1/x");
        computer.put("sys/block/sda/serial", "S1");
        let kept = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
        let linux = Arc::new(Linux::at(computer.path()));
        let changer = Arc::new(Changer::new(
            linux,
            Arc::new(protects),
            256 * MIB,
            kept.path().to_owned(),
        ));
        let journal = Arc::new(Cut {
            journal: FolderJournal::at(kept.path().join("journal")).expect("a journal"),
            left: Mutex::new(None),
            waited: AtomicBool::new(false),
        });
        changer.attach(Some(journal.clone()));
        Self {
            computer,
            disk,
            kept,
            changer,
            journal,
        }
    }

    /// The server's program starts again.
    fn restart(&mut self) {
        let linux = Arc::new(Linux::at(self.computer.path()));
        self.changer = Arc::new(Changer::new(
            linux,
            Arc::new(|_, _| None),
            256 * MIB,
            self.kept.path().to_owned(),
        ));
        let journal = FolderJournal::at(self.kept.path().join("journal")).expect("a journal");
        self.journal = Arc::new(Cut {
            journal,
            left: Mutex::new(None),
            waited: AtomicBool::new(false),
        });
        self.changer.attach(Some(self.journal.clone()));
    }

    async fn disk(&self) -> Disk {
        self.computer.only().await
    }

    async fn start(&self, change: Change) -> (Name, Arc<Work>, mpsc::Sender<Fed>) {
        let name = Name::new();
        let work = self.changer.begin(name, self.disk().await.target(), change);
        let feed = work.feed.clone();
        (name, work, feed)
    }

    async fn make(&self, change: Change) -> Outcome {
        let (name, work, _feed) = self.start(change).await;
        let outcome = ended(&work).await;
        if !matches!(outcome, Outcome::CutOff(_)) {
            self.changer.forget(name).expect("told");
            assert!(!self.journal.changes().expect("read").contains(&name));
        }
        outcome
    }

    async fn go_on(&self, name: Name, way: Way) -> Outcome {
        ended(&self.changer.go_on(name, way).expect("goes on")).await
    }

    /// Has the journal take only `records` more, begins `change`, and has the program end once it waits for the journal.
    async fn cut_after(&mut self, records: usize, change: Change) -> Name {
        *self.journal.left.lock().expect("unpoisoned") = Some(records);
        let (name, _work, _feed) = self.start(change).await;
        while !self.journal.waited.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        self.restart();
        name
    }

    fn image(&self) -> Vec<u8> {
        fs::read(&self.disk).expect("read")
    }

    /// Whether each filesystem of a part is whole, with the file `a` in it.
    fn has_file(&self, kind: Format, (start, length): (u64, u64)) -> bool {
        let part = self.kept.path().join("part");
        fs::write(
            &part,
            &self.image()[start as usize..(start + length) as usize],
        )
        .expect("written");
        let (get, check): (&[&str], &[&str]) = match kind {
            Format::Ntfs => (
                &["ntfscat", "-f", text(&part), "a"],
                &["ntfsresize", "-f", "-i", text(&part)],
            ),
            _ => (
                &["debugfs", "-R", "cat a", text(&part)],
                &["e2fsck", "-fn", text(&part)],
            ),
        };
        let whole = tool(check[0], &check[1..]).status.success();
        whole && tool(get[0], &get[1..]).stdout == file()
    }
}

async fn ended(work: &Work) -> Outcome {
    let mut outcome = work.outcome.subscribe();
    outcome
        .wait_for(Option::is_some)
        .await
        .expect("ends")
        .clone()
        .expect("some")
}

/// Six MiB of a file.
fn file() -> Vec<u8> {
    (0..6 * MIB).map(|n| (n % 253) as u8).collect()
}

fn put_file(kind: Format, disk: &Path, at: u64, mib: u64) {
    let from = tempfile::NamedTempFile::new().expect("a file");
    fs::write(from.path(), file()).expect("written");
    let made = tempfile::NamedTempFile::new().expect("a file");
    made.as_file().set_len(mib * MIB).expect("made");
    let (made, from) = (text(made.path()), text(from.path()));
    let done = match kind {
        Format::Ntfs => {
            assert!(tool("mkntfs", &["-F", "-Q", "-q", made]).status.success());
            tool("ntfscp", &["-f", "-q", made, from, "a"])
        }
        _ => {
            assert!(tool("mke2fs", &["-q", "-t", "ext4", made]).status.success());
            tool("debugfs", &["-w", "-R", &format!("write {from} a"), made])
        }
    };
    assert!(done.status.success());
    write(disk, at, &fs::read(made).expect("read"));
}

fn make(start: u64, length: u64, format: Option<Format>) -> Change {
    Change::Make {
        start: start * MIB,
        length: length * MIB,
        format,
        name: "New".to_owned(),
    }
}

fn kind(holds: &Holds) -> &str {
    match holds {
        Holds::Filesystem { kind, .. } => kind,
        _ => "",
    }
}

/// The table as the tool that people use reads it, which says if anything is wrong with it.
fn verified(disk: &Path) {
    let said = tool("sgdisk", &["-v", text(disk)]);
    let said = String::from_utf8_lossy(&said.stdout).into_owned();
    assert!(said.contains("No problems found"), "{said}");
}

#[tokio::test]
async fn parts_are_made_and_deleted_and_the_table_is_whole() {
    let bench = Bench::new(100);
    assert_eq!(bench.disk().await.has, Has::Whole(Holds::Empty));
    assert_eq!(bench.make(make(1, 10, Some(Format::Fat))).await, DONE);
    verified(&bench.disk);
    assert_eq!(bench.make(make(20, 30, Some(Format::Ext4))).await, DONE);
    assert_eq!(bench.make(make(11, 9, Some(Format::Ntfs))).await, DONE);
    assert_eq!(bench.make(make(60, 1, None)).await, DONE);
    verified(&bench.disk);
    let disk = bench.disk().await;
    let (table, each, free) = parts(&disk);
    let each: Vec<_> = each
        .iter()
        .map(|part| {
            (
                part.number,
                part.start / MIB,
                part.length / MIB,
                kind(&part.holds),
            )
        })
        .collect();
    assert_eq!(table, Table::Gpt);
    assert_eq!(
        each,
        [
            (1, 1, 10, "fat"),
            (3, 11, 9, "ntfs"),
            (2, 20, 30, "ext4"),
            (4, 60, 1, "")
        ]
    );
    assert_eq!(free, [(50, 10), (61, 38)]);
    assert_eq!(disk.part(4).expect("there").holds, Holds::Empty);
    assert_eq!(disk.part(2).expect("there").name, "New");

    let before = bench.image();
    assert_eq!(bench.make(Change::Delete { number: 3 }).await, DONE);
    verified(&bench.disk);
    let disk = bench.disk().await;
    assert_eq!(
        parts(&disk)
            .1
            .iter()
            .map(|part| part.number)
            .collect::<Vec<_>>(),
        [1, 2, 4]
    );
    // Only the table was written.
    let end = 99 * MIB as usize;
    assert!(before[MIB as usize..end] == bench.image()[MIB as usize..end]);
    // The next one takes its number.
    assert_eq!(bench.make(make(12, 2, None)).await, DONE);
    assert_eq!(bench.disk().await.part(3).expect("there").start, 12 * MIB);
}

#[tokio::test]
async fn a_part_is_made_smaller_and_larger_with_what_is_on_it() {
    for format in [Format::Ntfs, Format::Ext4] {
        let bench = Bench::new(100);
        assert_eq!(bench.make(make(2, 60, None)).await, DONE);
        put_file(format, &bench.disk, 2 * MIB, 60);
        let target = bench.disk().await.target();
        let (least, most) = bench.changer.range(&target, 1).expect("a range");
        assert!(
            (6 * MIB..40 * MIB).contains(&least) && least % MIB == 0,
            "{least}"
        );
        assert_eq!(most, 97 * MIB);
        assert_eq!(
            bench
                .make(Change::Resize {
                    number: 1,
                    length: 4 * MIB
                })
                .await,
            Outcome::NotDone(Why::NoRoom)
        );

        let done = bench
            .make(Change::Resize {
                number: 1,
                length: 40 * MIB,
            })
            .await;
        assert_eq!(
            done,
            Outcome::Done {
                windows_checks: format == Format::Ntfs,
                restart: false
            }
        );
        verified(&bench.disk);
        assert_eq!(parts(&bench.disk().await).2, [(1, 1), (42, 57)]);
        assert!(bench.has_file(format, (2 * MIB, 40 * MIB)));
        let larger = Change::Resize {
            number: 1,
            length: 90 * MIB,
        };
        if format == Format::Ntfs {
            // Windows has to have started.
            assert_eq!(bench.make(larger).await, Outcome::NotDone(Why::Unchecked));
        } else {
            assert_eq!(bench.make(larger).await, DONE);
            verified(&bench.disk);
            assert!(bench.has_file(format, (2 * MIB, 90 * MIB)));
            let size = tool("dumpe2fs", &["-h", text(&bench.kept.path().join("part"))]);
            assert!(
                String::from_utf8_lossy(&size.stdout).contains("Block count:              23040")
            );
        }
    }
}

#[tokio::test]
async fn a_resize_that_is_cut_off_leaves_all_as_it_was_or_is_finished_or_reversed() {
    let length = 40 * MIB;
    for format in [Format::Ntfs, Format::Ext4] {
        for (records, way) in [(1, None), (2, Some(Way::Finish)), (2, Some(Way::Reverse))] {
            let mut bench = Bench::new(80);
            assert_eq!(bench.make(make(2, 60, None)).await, DONE);
            put_file(format, &bench.disk, 2 * MIB, 60);
            let before = bench.disk().await;
            let name = bench
                .cut_after(records, Change::Resize { number: 1, length })
                .await;
            let left = bench.changer.left_over().expect("read");
            assert_eq!((left.len(), left[0].0), (1, name));
            let Some(way) = way else {
                // The tool had done all of it, and nothing of that counts.
                assert_eq!(left[0].3, Outcome::NotDone(Why::Stopped));
                assert_eq!(bench.disk().await, before);
                assert!(bench.has_file(format, (2 * MIB, 60 * MIB)));
                continue;
            };
            let Outcome::CutOff(CutOff {
                reversible: true, ..
            }) = left[0].3
            else {
                panic!("{left:?}")
            };
            // Nothing else is done to that disk meanwhile.
            assert_eq!(
                bench.make(make(70, 2, None)).await,
                Outcome::NotDone(Why::Busy)
            );
            let over = bench.go_on(name, way).await;
            let now = bench.disk().await;
            if way == Way::Finish {
                assert!(matches!(over, Outcome::Done { .. }), "{over:?}");
                assert!(bench.has_file(format, (2 * MIB, length)));
                assert_eq!(now.part(1).expect("there").length, length);
            } else {
                assert_eq!(over, Outcome::NotDone(Why::Stopped));
                assert!(bench.has_file(format, (2 * MIB, 60 * MIB)));
                assert_eq!(now, before);
            }
            verified(&bench.disk);
            // It is asked again by its name, and then forgotten.
            assert_eq!(
                bench.changer.outcome(name).expect("read").expect("there").2,
                over
            );
            bench.changer.forget(name).expect("forgotten");
            assert_eq!(bench.changer.outcome(name).expect("read"), None);
        }
    }
}

#[tokio::test]
async fn formatting_leaves_nothing_of_what_was_there() {
    let bench = Bench::new(80);
    assert_eq!(bench.make(make(2, 40, None)).await, DONE);
    for (format, is) in [
        (Format::Ntfs, "ntfs"),
        (Format::Ext4, "ext4"),
        (Format::Fat, "fat"),
    ] {
        let before = bench.image();
        let change = Change::Format {
            number: Some(1),
            format: Some(format),
            name: "DATA".to_owned(),
        };
        assert_eq!(bench.make(change).await, DONE);
        assert_eq!(kind(&bench.disk().await.part(1).expect("there").holds), is);
        let after = bench.image();
        assert!(before[..2 * MIB as usize] == after[..2 * MIB as usize]);
        assert!(before[42 * MIB as usize..] == after[42 * MIB as usize..]);
        let part = bench.kept.path().join("part");
        fs::write(&part, &after[2 * MIB as usize..42 * MIB as usize]).expect("written");
        let check: &[&str] = match format {
            Format::Ntfs => &["ntfsresize", "-i"],
            Format::Ext4 => &["e2fsck", "-fn"],
            Format::Fat => &["fsck.fat", "-n"],
        };
        let said = tool(check[0], &[check[1], text(&part)]);
        assert!(
            said.status.success(),
            "{}",
            String::from_utf8_lossy(&said.stdout)
        );
        // Only one kind of thing is known there.
        let kinds = tool("wipefs", &[text(&part)]);
        let kinds = String::from_utf8_lossy(&kinds.stdout)
            .lines()
            .skip(1)
            .filter(|line| !line.contains(is) && !line.contains("dos"))
            .count();
        assert!(kinds == 0 || format == Format::Fat);
    }
    let whole = Change::Format {
        number: None,
        format: None,
        name: String::new(),
    };
    assert_eq!(bench.make(whole).await, DONE);
    verified(&bench.disk);
    let disk = bench.disk().await;
    assert_eq!((parts(&disk).1.len(), parts(&disk).2), (0, vec![(1, 78)]));
}

/// A disk image of a system: a table with one part.
fn system(mib: u64) -> Vec<u8> {
    let image = tempfile::NamedTempFile::new().expect("a file");
    image.as_file().set_len(mib * MIB).expect("made");
    super::made::run(
        "sfdisk",
        &["-q", text(image.path())],
        "label: gpt\nstart=2048, size=20480\n",
    );
    fill(
        image.path(),
        MIB,
        10,
        "mke2fs",
        &["-q", "-t", "ext4", "-L", "system"],
    );
    let mut bytes = fs::read(image.path()).expect("read");
    let filled = 12 * MIB as usize..((mib - 1) * MIB) as usize;
    bytes[filled]
        .iter_mut()
        .zip(0_u64..)
        .for_each(|(byte, n)| *byte = (n % 247) as u8);
    bytes
}

async fn feed(feed: &mpsc::Sender<Fed>, bytes: &[u8]) {
    for bytes in bytes.chunks(300_000) {
        if feed.send(Fed::Bytes(bytes.to_vec())).await.is_err() {
            return;
        }
    }
}

#[tokio::test]
async fn a_disk_image_is_written_and_the_rest_of_the_disk_can_be_used() {
    let image = system(45);
    let bench = Bench::new(80);
    let change = Change::Image {
        number: None,
        length: Some(image.len() as u64),
        mark: b"v1".to_vec(),
    };
    let (name, work, sender) = bench.start(change).await;
    feed(&sender, &image).await;
    sender.send(Fed::All).await.expect("taken");
    assert_eq!(ended(&work).await, DONE);
    assert_eq!(work.progress(), (45 * MIB, 45 * MIB));
    bench.changer.forget(name).expect("told");
    assert!(bench.image()[..image.len()] == image);
    let disk = bench.disk().await;
    assert_eq!(parts(&disk).2, [(11, 68)]);
    // The table is fitted to the disk as the next part is made.
    assert_eq!(bench.make(make(50, 29, Some(Format::Ext4))).await, DONE);
    verified(&bench.disk);
    let grown = Change::Resize {
        number: 1,
        length: 20 * MIB,
    };
    assert_eq!(bench.make(grown).await, DONE);
    verified(&bench.disk);
}

#[tokio::test]
async fn a_disk_image_that_was_cut_off_goes_on_from_there() {
    let image = system(45);
    let mut bench = Bench::new(80);
    let change = Change::Image {
        number: None,
        length: Some(image.len() as u64),
        mark: Vec::new(),
    };
    let (name, work, sender) = bench.start(change).await;
    feed(&sender, &image[..36 * MIB as usize]).await;
    while work.progress().0 < 32 * MIB {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    sender.send(Fed::Gone).await.expect("taken");
    let cut = Outcome::CutOff(CutOff {
        why: Why::Stopped,
        reversible: false,
        written: 32 * MIB,
        most: 32 * MIB,
    });
    assert_eq!(ended(&work).await, cut);
    // It isn't taken for anything else, and nothing past what was said was written.
    assert_eq!(bench.disk().await.has, Has::Whole(Holds::Unknown));
    assert!(
        bench.image()[33 * MIB as usize..79 * MIB as usize]
            .iter()
            .all(|&byte| byte == 0)
    );
    bench.restart();
    let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
    let sender = work.feed.clone();
    let mut wants = work.wants.subscribe();
    let from = wants
        .wait_for(Option::is_some)
        .await
        .expect("wanted")
        .expect("some");
    assert_eq!(from, 32 * MIB);
    feed(&sender, &image[from as usize..]).await;
    sender.send(Fed::All).await.expect("taken");
    assert_eq!(ended(&work).await, DONE);
    assert!(bench.image()[..image.len()] == image);
}

#[tokio::test]
async fn a_disk_image_that_is_not_as_it_was_said_is_not_done_or_cut_off() {
    let image = system(20);
    let write = async |length: Option<u64>, sent: &[u8], all: bool| {
        let bench = Bench::new(30);
        let before = bench.image();
        let (_, work, sender) = bench
            .start(Change::Image {
                number: None,
                length,
                mark: Vec::new(),
            })
            .await;
        feed(&sender, sent).await;
        if all {
            let _ = sender.send(Fed::All).await;
        }
        let _ = sender.send(Fed::Gone).await;
        (ended(&work).await, bench.image() == before)
    };
    // The first stretch hadn't come whole, so nothing was erased.
    let short = write(Some(MIB), &image[..4096], true).await;
    assert_eq!(short, (Outcome::NotDone(Why::OtherImage), true));
    assert_eq!(
        write(Some(31 * MIB), &[], true).await,
        (Outcome::NotDone(Why::NoRoom), true)
    );
    assert_eq!(
        write(None, &image[..4096], false).await,
        (Outcome::NotDone(Why::Stopped), true)
    );
    let (outcome, _) = write(Some(18 * MIB), &image, true).await;
    assert!(
        matches!(
            outcome,
            Outcome::CutOff(CutOff {
                why: Why::OtherImage,
                ..
            })
        ),
        "{outcome:?}"
    );
    let long = [&image[..], &image[..]].concat();
    let (outcome, _) = write(None, &long, true).await;
    assert!(
        matches!(
            outcome,
            Outcome::CutOff(CutOff {
                why: Why::NoRoom,
                ..
            })
        ),
        "{outcome:?}"
    );
    let mut other = image.clone();
    other.copy_within(512..1024, 4096);
    other[512..1024].fill(0);
    assert_eq!(
        write(None, &other, true).await,
        (Outcome::NotDone(Why::Missized), true)
    );
    assert_eq!(write(None, &image, true).await.0, DONE);
}

#[tokio::test]
async fn what_is_in_the_way_is_said_and_nothing_is_changed() {
    let bench = Bench::with(60, |_, part| {
        part.filter(|part| part.number == 2)
            .map(|_| "the rescue runs from it".to_owned())
    });
    for change in [
        make(2, 10, Some(Format::Ext4)),
        make(12, 10, None),
        make(22, 10, None),
    ] {
        assert_eq!(bench.make(change).await, DONE);
    }
    let numbers = |path: &str, text: &str| bench.computer.put(path, text);
    bench.computer.part("sda", "sda1", 2 * MIB, "8:1");
    numbers(
        "proc/self/mountinfo",
        "1 1 8:1 / /mnt rw - ext4 /dev/sda1 rw\n",
    );
    fs::copy(&bench.disk, bench.computer.path().join("dev/sda1")).expect("copied");
    let before = bench.image();
    let not = async |change: Change, why: Why| {
        assert_eq!(bench.make(change).await, Outcome::NotDone(why))
    };
    let whole = || Change::Format {
        number: None,
        format: None,
        name: String::new(),
    };
    not(
        Change::Delete { number: 1 },
        Why::InUse(Use::Mounted("/mnt".to_owned())),
    )
    .await;
    not(whole(), Why::InUse(Use::Mounted("/mnt".to_owned()))).await;
    not(Change::Delete { number: 9 }, Why::NoPart).await;
    not(
        Change::Resize {
            number: 3,
            length: 5 * MIB,
        },
        Why::NotResizable,
    )
    .await;
    not(Change::Discard { number: 3 }, Why::NotAsleep).await;
    not(make(30, 5, None), Why::NoRoom).await;
    let protected = || Why::Protected("the rescue runs from it".to_owned());
    not(Change::Delete { number: 2 }, protected()).await;
    numbers("proc/self/mountinfo", "");
    not(whole(), protected()).await;
    // The disk is another one than the person saw.
    let old = bench.disk().await.target();
    assert_eq!(bench.make(Change::Delete { number: 3 }).await, DONE);
    let work = bench
        .changer
        .begin(Name::new(), old, Change::Delete { number: 1 });
    assert_eq!(ended(&work).await, Outcome::NotDone(Why::Changed));
    assert!(
        before[MIB as usize..59 * MIB as usize] == bench.image()[MIB as usize..59 * MIB as usize]
    );
    bench.changer.attach(None);
    not_without_a_journal(&bench).await;
}

async fn not_without_a_journal(bench: &Bench) {
    let (_, work, _feed) = bench.start(Change::Delete { number: 1 }).await;
    assert_eq!(ended(&work).await, Outcome::NotDone(Why::NoJournal));
}

#[tokio::test]
async fn a_linux_that_is_asleep_keeps_its_disk_until_its_sleep_is_discarded() {
    let bench = Bench::new(60);
    assert_eq!(bench.make(make(2, 10, None)).await, DONE);
    assert_eq!(bench.make(make(12, 10, None)).await, DONE);
    fill(&bench.disk, 2 * MIB, 10, "mkswap", &[]);
    let awake = bench.image();
    write(&bench.disk, 2 * MIB + 4086, b"S1SUSPEND\0");
    assert_eq!(
        bench.make(Change::Delete { number: 2 }).await,
        Outcome::NotDone(Why::Asleep)
    );
    assert_eq!(bench.make(Change::Discard { number: 1 }).await, DONE);
    assert!(bench.image() == awake);
    assert_eq!(bench.make(Change::Delete { number: 2 }).await, DONE);
}

#[tokio::test]
async fn a_windows_that_is_asleep_keeps_its_disk_until_its_sleep_is_discarded() {
    let bench = Bench::new(80);
    assert_eq!(bench.make(make(2, 60, None)).await, DONE);
    put_file(Format::Ntfs, &bench.disk, 2 * MIB, 60);
    let (part, sleep) = (
        bench.kept.path().join("part"),
        bench.kept.path().join("sleep"),
    );
    fs::write(&part, &bench.image()[2 * MIB as usize..62 * MIB as usize]).expect("written");
    fs::write(&sleep, [&b"hibr"[..], &[7; 100_000]].concat()).expect("written");
    assert!(
        tool(
            "ntfscp",
            &["-f", "-q", text(&part), text(&sleep), "hiberfil.sys"]
        )
        .status
        .success()
    );
    write(&bench.disk, 2 * MIB, &fs::read(&part).expect("read"));

    let resize = || Change::Resize {
        number: 1,
        length: 40 * MIB,
    };
    assert_eq!(bench.make(resize()).await, Outcome::NotDone(Why::Asleep));
    assert_eq!(
        bench.make(make(70, 5, None)).await,
        Outcome::NotDone(Why::Asleep)
    );
    assert_eq!(bench.make(Change::Discard { number: 1 }).await, DONE);
    assert!(bench.has_file(Format::Ntfs, (2 * MIB, 60 * MIB)));
    assert_eq!(
        bench.make(Change::Discard { number: 1 }).await,
        Outcome::NotDone(Why::NotAsleep)
    );
    assert!(matches!(bench.make(resize()).await, Outcome::Done { .. }));
    assert!(bench.has_file(Format::Ntfs, (2 * MIB, 40 * MIB)));
}

/// The kernel's own devices, for which this has to be root: `cargo test -- --ignored`, as root.
#[tokio::test]
#[ignore = "it needs root, and a loop device"]
async fn a_disk_of_the_systems_own_is_changed_and_mounted() {
    let kept = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
    let backing = kept.path().join("disk");
    fs::File::create(&backing)
        .expect("made")
        .set_len(200 * MIB)
        .expect("made");
    let made = tool(
        "losetup",
        &["--find", "--show", "--partscan", text(&backing)],
    );
    let device = String::from_utf8(made.stdout)
        .expect("text")
        .trim()
        .to_owned();
    assert!(
        !device.is_empty(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let name = device.trim_start_matches("/dev/").to_owned();
    let changer = Changer::new(
        Arc::new(Linux::with_loops()),
        Arc::new(|_, _| None),
        256 * MIB,
        kept.path().to_owned(),
    );
    let changer = Arc::new(changer);
    changer.attach(Some(Arc::new(
        FolderJournal::at(kept.path().join("journal")).expect("a journal"),
    )));
    let disk = async || {
        let disks = super::listed(&crate::Server::of(Linux::with_loops()))
            .await
            .expect("listed");
        disks
            .into_iter()
            .find(|disk| disk.name == name)
            .expect("there")
    };
    let make = async |change: Change| {
        let name = Name::new();
        let outcome = ended(&changer.begin(name, disk().await.target(), change)).await;
        changer.forget(name).expect("forgotten");
        outcome
    };
    let mount = kept.path().join("mount");
    fs::create_dir(&mount).expect("made");
    let mounted = |number: u64, then: &dyn Fn(&Path)| {
        let part = format!("{device}p{number}");
        let done = tool("mount", &[&part, text(&mount)]);
        assert!(
            done.status.success(),
            "{}",
            String::from_utf8_lossy(&done.stderr)
        );
        then(&mount);
    };
    let unmount = || assert!(tool("umount", &[text(&mount)]).status.success());
    let part = |start: u64, length: u64| Change::Make {
        start: start * MIB,
        length: length * MIB,
        format: Some(Format::Ext4),
        name: String::new(),
    };
    let went = async {
        assert_eq!(make(part(1, 100)).await, DONE);
        mounted(1, &|at| fs::write(at.join("a"), file()).expect("written"));
        // While it is mounted it isn't changed, and the rest of the disk can be. The kernel sees the new part at once.
        let not = make(Change::Resize {
            number: 1,
            length: 60 * MIB,
        })
        .await;
        assert_eq!(
            not,
            Outcome::NotDone(Why::InUse(Use::Mounted(text(&mount).to_owned())))
        );
        assert_eq!(make(part(150, 20)).await, DONE);
        unmount();
        assert_eq!(
            make(Change::Resize {
                number: 1,
                length: 60 * MIB
            })
            .await,
            DONE
        );
        mounted(1, &|at| {
            assert!(fs::read(at.join("a")).expect("read") == file())
        });
        unmount();
        mounted(2, &|_| {});
        unmount();
        assert_eq!(
            make(Change::Resize {
                number: 1,
                length: 140 * MIB
            })
            .await,
            DONE
        );
        mounted(1, &|at| {
            assert!(fs::read(at.join("a")).expect("read") == file())
        });
        unmount();
        let format = Change::Format {
            number: Some(1),
            format: Some(Format::Ext4),
            name: "empty".to_owned(),
        };
        assert_eq!(make(format).await, DONE);
        mounted(1, &|at| assert!(!at.join("a").exists()));
        unmount();
        // A disk image with a table of its own, whose part the kernel has at once.
        let image = system(45);
        let name = Name::new();
        let change = Change::Image {
            number: None,
            length: Some(image.len() as u64),
            mark: Vec::new(),
        };
        let work = changer.begin(name, disk().await.target(), change);
        feed(&work.feed, &image).await;
        work.feed.send(Fed::All).await.expect("taken");
        assert_eq!(ended(&work).await, DONE);
        changer.forget(name).expect("forgotten");
        mounted(1, &|at| assert!(at.join("lost+found").exists()));
        unmount();
        assert!(!Path::new(&format!("{device}p2")).exists());
    };
    went.await;
    assert!(tool("losetup", &["--detach", &device]).status.success());
}
