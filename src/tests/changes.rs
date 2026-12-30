// SPDX-License-Identifier: BUSL-1.1
//! Whole changes, on disks that are files of a computer that is made up, with a journal in a folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::{fs, io};

use tokio::sync::mpsc;

use super::MIB;
use super::made::{Computer, fill, parts, text, tool, write};
use crate::changer::{ByName, Changer, Fed, Work};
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
    fn folder(&self) -> Option<PathBuf> {
        self.journal.folder()
    }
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

/// A journal that counts how often it was asked what it has of a change.
struct Looked {
    journal: FolderJournal,
    looks: AtomicUsize,
}

impl Journal for Looked {
    fn changes(&self) -> io::Result<Vec<Name>> {
        self.journal.changes()
    }
    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
        self.looks.fetch_add(1, Ordering::SeqCst);
        self.journal.records(change)
    }
    fn add(&self, change: Name, record: &[u8]) -> io::Result<()> {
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
    /// What the tests themselves write, which can be in memory.
    scratch: tempfile::TempDir,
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
            scratch: tempfile::tempdir().expect("a folder"),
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

    fn range(&self, target: &crate::Target, number: u64) -> Result<(u64, u64), Why> {
        let resize = Change::Resize { number, length: 0 };
        self.changer
            .range(&Arc::new(Work::new(target.clone(), resize)))
    }

    async fn start(&self, change: Change) -> (Name, Arc<Work>, mpsc::Sender<Fed>) {
        let name = Name::new();
        let target = self.disk().await.target();
        let work = self
            .changer
            .begin(name, target, change)
            .expect("a new name");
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
        let (name, work, _feed) = self.start(change).await;
        while !self.journal.waited.load(Ordering::SeqCst) {
            assert!(work.outcome.borrow().is_none(), "it ended first");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        self.restart();
        name
    }

    /// The same, in the middle of its last step: all is written but the table and the start of the filesystem.
    async fn cut_in_the_last_step(&mut self, change: Change) -> Name {
        let name = self.cut_after(2, change).await;
        let records = self.journal.records(name).expect("read");
        let Some(crate::engine::State::Ready { step, .. }) = crate::engine::State::of(&records)
        else {
            panic!("it is ready")
        };
        for piece in step.start.iter().chain(step.halves.iter().flatten()) {
            write(&self.disk, piece.at, &piece.old);
        }
        name
    }

    fn image(&self) -> Vec<u8> {
        fs::read(&self.disk).expect("read")
    }

    /// Whether each filesystem of a part is whole, with the file `a` in it.
    fn has_file(&self, kind: Format, (start, length): (u64, u64)) -> bool {
        let part = self.scratch.path().join("part");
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

/// An ext4 filesystem in which the file `a` lies past the first 40 MiB: what was before it is deleted.
fn put_file_at_the_end(disk: &Path, at: u64, mib: u64) {
    let folder = tempfile::tempdir().expect("a folder");
    let [made, from, other] = ["made", "from", "other"].map(|name| folder.path().join(name));
    fs::write(&from, file()).expect("written");
    fs::write(&other, vec![1; 42 * MIB as usize]).expect("written");
    fs::File::create(&made)
        .and_then(|made| made.set_len(mib * MIB))
        .expect("made");
    assert!(
        tool("mke2fs", &["-q", "-t", "ext4", text(&made)])
            .status
            .success()
    );
    for ask in [
        format!("write {} b", text(&other)),
        format!("write {} a", text(&from)),
        "rm b".to_owned(),
    ] {
        assert!(
            tool("debugfs", &["-w", "-R", &ask, text(&made)])
                .status
                .success()
        );
    }
    write(disk, at, &fs::read(&made).expect("read"));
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
        let (least, most) = bench.range(&target, 1).expect("a range");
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

        if format == Format::Ext4 {
            put_file_at_the_end(&bench.disk, 2 * MIB, 60);
        }
        let (name, work, _feed) = bench
            .start(Change::Resize {
                number: 1,
                length: 40 * MIB,
            })
            .await;
        let done = ended(&work).await;
        bench.changer.forget(name).expect("told");
        let (moved, of) = work.progress();
        // What lies past the new end is moved, and how far that is, is told.
        assert!(
            format != Format::Ext4 || moved >= 6 * MIB && of >= 6 * MIB,
            "{moved} of {of}"
        );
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
            let size = tool(
                "dumpe2fs",
                &["-h", text(&bench.scratch.path().join("part"))],
            );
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
            let resize = Change::Resize { number: 1, length };
            let name = if way.is_some() {
                bench.cut_in_the_last_step(resize).await
            } else {
                bench.cut_after(records, resize).await
            };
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
        let part = bench.scratch.path().join("part");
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
    feed_from(feed, 0, bytes).await;
}

/// Gives a disk image from a place in it on. `bytes` is what comes from there.
async fn feed_from(feed: &mpsc::Sender<Fed>, from: u64, bytes: &[u8]) {
    for (n, bytes) in bytes.chunks(300_000).enumerate() {
        let at = from + n as u64 * 300_000;
        if feed.send(Fed::Bytes(at, bytes.to_vec())).await.is_err() {
            return;
        }
    }
}

#[tokio::test]
async fn a_disk_image_is_written_and_the_rest_of_the_disk_can_be_used() {
    let image = system(45);
    let bench = Bench::new(80);
    // It doesn't reach the end of the disk, where something marks what was there.
    write(&bench.disk, 80 * MIB - 65536, &[7; 65536]);
    let change = Change::Image {
        number: None,
        length: Some(image.len() as u64),
        mark: b"v1".to_vec(),
    };
    let (name, work, sender) = bench.start(change).await;
    feed(&sender, &image).await;
    sender
        .send(Fed::All(image.len() as u64))
        .await
        .expect("taken");
    assert_eq!(ended(&work).await, DONE);
    assert_eq!(work.progress(), (45 * MIB, 45 * MIB));
    bench.changer.forget(name).expect("told");
    assert!(bench.image()[..image.len()] == image);
    assert!(
        bench.image()[79 * MIB as usize..]
            .iter()
            .all(|&byte| byte == 0)
    );
    assert!(bench.image()[image.len()..].iter().all(|&byte| byte == 0));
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
    assert_eq!(bench.disk().await.has, Has::Whole(Holds::CutOff(name)));
    assert!(
        bench.image()[33 * MIB as usize..79 * MIB as usize]
            .iter()
            .all(|&byte| byte == 0)
    );
    bench.restart();
    let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
    let sender = work.feed.clone();
    let mut wants = work.wants.subscribe();
    // What is there is said, for the client to compare with what it has.
    let there = wants
        .wait_for(Option::is_some)
        .await
        .expect("wanted")
        .clone()
        .expect("some");
    let digest = |bytes: &[u8]| <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(bytes));
    let stretches = image[..32 * MIB as usize].chunks(16 * MIB as usize);
    let stretches: Vec<_> = stretches
        .zip(1..)
        .map(|(bytes, n)| (n * 16 * MIB, digest(bytes)))
        .collect();
    assert_eq!(there[..], stretches);
    feed_from(&sender, 32 * MIB, &image[32 * MIB as usize..]).await;
    sender
        .send(Fed::All(image.len() as u64))
        .await
        .expect("taken");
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
            let _ = sender.send(Fed::All(sent.len() as u64)).await;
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
        .begin(Name::new(), old, Change::Delete { number: 1 })
        .expect("a new name");
    assert_eq!(ended(&work).await, Outcome::NotDone(Why::Changed));
    assert!(
        before[MIB as usize..59 * MIB as usize] == bench.image()[MIB as usize..59 * MIB as usize]
    );
    bench.changer.attach(None);
    not_without_a_journal(&bench).await;
}

async fn not_without_a_journal(bench: &Bench) {
    let (name, work, _feed) = bench.start(Change::Delete { number: 1 }).await;
    // It can have been begun before, so this isn't kept as what came of it.
    assert_eq!(ended(&work).await, Outcome::NotKnown(Why::NoJournal));
    assert!(bench.changer.work(name).is_none());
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
        bench.scratch.path().join("part"),
        bench.scratch.path().join("sleep"),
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
    let asleep = bench.image();
    // A listing tells the person before they choose a change.
    let disk = bench.disk().await;
    assert!(disk.part(1).expect("there").holds.is_asleep());
    assert_eq!(disk.allows(&make(70, 5, None)), Err(Why::Asleep));
    let discard = Change::Discard { number: 1 };
    assert_eq!(disk.allows(&discard), Ok(()));
    assert!(bench.image() == asleep);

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
    let disk = bench.disk().await;
    assert!(!disk.part(1).expect("there").holds.is_asleep());
    assert_eq!(disk.allows(&discard), Err(Why::NotAsleep));
    assert_eq!(
        bench.make(Change::Discard { number: 1 }).await,
        Outcome::NotDone(Why::NotAsleep)
    );
    assert!(matches!(bench.make(resize()).await, Outcome::Done { .. }));
    assert!(bench.has_file(Format::Ntfs, (2 * MIB, 40 * MIB)));

    // One that is mounted, as a desktop does by itself, sleeps all the same.
    let mounted = Bench::new(80);
    write(&mounted.disk, 0, &asleep);
    mounted.computer.part("sda", "sda1", 2 * MIB, "8:1");
    mounted.computer.put(
        "proc/self/mountinfo",
        "1 1 8:1 / /mnt ro - fuseblk /dev/sda1 ro\n",
    );
    assert_eq!(
        mounted.make(make(70, 5, None)).await,
        Outcome::NotDone(Why::Asleep)
    );
    // The server's application sees what a listing shows, and can protect it.
    let guarded = Bench::with(80, |_, part| {
        let is_asleep = part.is_some_and(|part| part.holds.is_asleep());
        is_asleep.then(|| "it sleeps".to_owned())
    });
    write(&guarded.disk, 0, &asleep);
    for change in [
        Change::Discard { number: 1 },
        Change::Delete { number: 1 },
        Change::Format {
            number: None,
            format: None,
            name: String::new(),
        },
    ] {
        let protected = Outcome::NotDone(Why::Protected("it sleeps".to_owned()));
        assert_eq!(guarded.make(change).await, protected);
    }
    assert!(guarded.image() == asleep);

    // Another part beside it is kept from every change, and what it sleeps on can be erased.
    let beside = || {
        write(&bench.disk, 0, &asleep);
        put_file(Format::Ntfs, &bench.disk, 65 * MIB, 10);
        assert!(
            tool("sgdisk", &["-n", "2:133120:153599", text(&bench.disk)])
                .status
                .success()
        );
    };
    let format = |number| Change::Format {
        number: Some(number),
        format: Some(Format::Fat),
        name: String::new(),
    };
    beside();
    for change in [format(2), Change::Delete { number: 2 }] {
        assert_eq!(bench.make(change).await, Outcome::NotDone(Why::Asleep));
    }
    let awake = bench.make(Change::Discard { number: 2 }).await;
    assert_eq!(awake, Outcome::NotDone(Why::NotAsleep));
    for change in [format(1), Change::Delete { number: 1 }] {
        beside();
        assert_eq!(bench.make(change).await, DONE);
        assert_eq!(bench.make(format(2)).await, DONE);
    }
}

/// A disk of the kernel's own, for which this has to be root: `modprobe scsi_debug dev_size_mb=200`, and `cargo test -- --ignored`.
#[tokio::test]
#[ignore = "it needs root, and a disk that the kernel makes in memory"]
async fn a_disk_of_the_systems_own_is_changed_and_mounted() {
    let kept = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
    let disks = super::listed(&crate::Server::new()).await.expect("listed");
    // No one keeps anything on one of these.
    let of_memory = |disk: &&Disk| disk.model.trim() == "scsi_debug" && disk.length == 200 * MIB;
    let name = disks
        .iter()
        .find(of_memory)
        .expect("modprobe scsi_debug dev_size_mb=200")
        .name
        .clone();
    let device = format!("/dev/{name}");
    let changer = Changer::new(
        Arc::new(Linux::at("/")),
        Arc::new(|_, _| None),
        256 * MIB,
        kept.path().to_owned(),
    );
    let changer = Arc::new(changer);
    changer.attach(Some(Arc::new(
        FolderJournal::at(kept.path().join("journal")).expect("a journal"),
    )));
    let disk = async || {
        let disks = super::listed(&crate::Server::new()).await.expect("listed");
        disks
            .into_iter()
            .find(|disk| disk.name == name)
            .expect("there")
    };
    let make = async |change: Change| {
        let name = Name::new();
        let work = changer.begin(name, disk().await.target(), change);
        let outcome = ended(&work.expect("a new name")).await;
        changer.forget(name).expect("forgotten");
        outcome
    };
    let mount = kept.path().join("mount");
    fs::create_dir(&mount).expect("made");
    let mounted = |number: u64, then: &dyn Fn(&Path)| {
        let part = format!("{device}{number}");
        // Where udev runs, it reads the disk again once it was changed, and the part's device is gone for a moment.
        let mut done = tool("mount", &[&part, text(&mount)]);
        for _ in 0..50 {
            if done.status.success() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            done = tool("mount", &[&part, text(&mount)]);
        }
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
        // A range that no one waits for any more has the part for a moment, and a change waits for that.
        let resize = Change::Resize {
            number: 1,
            length: 0,
        };
        let range = Arc::new(Work::new(disk().await.target(), resize));
        range.stop();
        let mut held = fs::File::options();
        std::os::unix::fs::OpenOptionsExt::custom_flags(held.read(true), 0o200);
        let held = held.open(format!("{device}1")).expect("claimed");
        let own = changer.clone();
        let (told, began) = std::sync::mpsc::channel();
        let letting_go = std::thread::spawn(move || {
            let _ranging = own.ranging(&range);
            told.send(()).expect("heard");
            std::thread::sleep(std::time::Duration::from_millis(500));
            drop(held);
        });
        began.recv().expect("begun");
        // The kernel remembers a disk apart from its parts, for as long as one of them is mounted.
        assert_eq!(make(Change::Delete { number: 1 }).await, DONE);
        letting_go.join().expect("let go");
        assert_eq!(make(Change::Delete { number: 2 }).await, DONE);
        assert_eq!(make(part(1, 20)).await, DONE);
        let other = kept.path().join("other");
        fs::create_dir(&other).expect("made");
        assert!(
            tool("mount", &[&format!("{device}1"), text(&other)])
                .status
                .success()
        );
        assert_eq!(make(part(30, 150)).await, DONE);
        mounted(2, &|at| {
            (0..12).for_each(|n| fs::write(at.join(n.to_string()), file()).expect("written"))
        });
        unmount();
        assert_eq!(
            make(Change::Resize {
                number: 2,
                length: 110 * MIB
            })
            .await,
            DONE
        );
        mounted(2, &|at| {
            (0..12).for_each(|n| assert!(fs::read(at.join(n.to_string())).expect("read") == file()))
        });
        unmount();
        assert!(tool("umount", &[text(&other)]).status.success());
        // A disk image with a table of its own, whose part the kernel has at once.
        let image = system(45);
        let name = Name::new();
        let change = Change::Image {
            number: None,
            length: Some(image.len() as u64),
            mark: Vec::new(),
        };
        let work = changer
            .begin(name, disk().await.target(), change)
            .expect("a new name");
        feed(&work.feed, &image).await;
        work.feed
            .send(Fed::All(image.len() as u64))
            .await
            .expect("taken");
        assert_eq!(ended(&work).await, DONE);
        changer.forget(name).expect("forgotten");
        mounted(1, &|at| assert!(at.join("lost+found").exists()));
        unmount();
        assert!(!Path::new(&format!("{device}2")).exists());
    };
    went.await;
}

#[tokio::test]
async fn a_disk_image_that_is_finished_and_cut_off_again_can_still_be_finished() {
    let image = system(45);
    let bench = Bench::new(80);
    let change = Change::Image {
        number: None,
        length: Some(image.len() as u64),
        mark: Vec::new(),
    };
    let (name, work, sender) = bench.start(change).await;
    feed(&sender, &image[..36 * MIB as usize]).await;
    sender.send(Fed::Gone).await.expect("taken");
    assert!(matches!(ended(&work).await, Outcome::CutOff(_)));
    let is_cut = |outcome: Outcome, why: Why| {
        let cut = CutOff {
            why,
            reversible: false,
            written: 32 * MIB,
            most: 32 * MIB,
        };
        assert_eq!(outcome, Outcome::CutOff(cut));
    };
    let written = bench.image();
    // Nothing more comes, or it isn't the same one, or doesn't go on where that ended.
    let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
    work.feed.send(Fed::Gone).await.expect("taken");
    is_cut(ended(&work).await, Why::Stopped);
    for fed in [
        Fed::Other,
        Fed::Bytes(0, vec![1; 512]),
        Fed::Bytes(33 * MIB, vec![1; 512]),
        Fed::All(33 * MIB),
    ] {
        let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
        work.feed.send(fed).await.expect("taken");
        is_cut(ended(&work).await, Why::OtherImage);
    }
    assert!(bench.image() == written);
    // Why is still known, and it can't be reversed.
    is_cut(
        bench.changer.outcome(name).expect("read").expect("there").2,
        Why::OtherImage,
    );
    is_cut(bench.go_on(name, Way::Reverse).await, Why::NotReversible);
    assert_eq!(bench.disk().await.has, Has::Whole(Holds::CutOff(name)));
    let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
    feed_from(&work.feed, 32 * MIB, &image[32 * MIB as usize..]).await;
    work.feed
        .send(Fed::All(image.len() as u64))
        .await
        .expect("taken");
    assert_eq!(ended(&work).await, DONE);
    assert!(bench.image()[..image.len()] == image);
}

#[tokio::test]
async fn a_filesystem_that_was_not_closed_is_mended_first() {
    let bench = Bench::new(80);
    assert_eq!(bench.make(make(2, 60, None)).await, DONE);
    put_file(Format::Ext4, &bench.disk, 2 * MIB, 60);
    // Its state says that it is still in use.
    let part = bench.scratch.path().join("part");
    fs::write(&part, &bench.image()[2 * MIB as usize..62 * MIB as usize]).expect("written");
    assert!(
        tool("debugfs", &["-w", "-R", "ssv state 0", text(&part)])
            .status
            .success()
    );
    write(&bench.disk, 2 * MIB, &fs::read(&part).expect("read"));
    let resize = || Change::Resize {
        number: 1,
        length: 40 * MIB,
    };
    assert_eq!(bench.make(resize()).await, Outcome::NotDone(Why::Unclosed));
    let target = bench.disk().await.target();
    assert_eq!(bench.range(&target, 1), Err(Why::Unclosed));
    assert_eq!(bench.make(Change::Mend { number: 1 }).await, DONE);
    assert_eq!(bench.make(resize()).await, DONE);
    assert!(bench.has_file(Format::Ext4, (2 * MIB, 40 * MIB)));
}

#[tokio::test]
async fn a_format_that_was_over_is_not_done_again_on_what_was_written_since() {
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    let format = Change::Format {
        number: Some(1),
        format: Some(Format::Ext4),
        name: String::new(),
    };
    // All but the last record, which says that it is done.
    let name = bench.cut_after(3, format).await;
    write(&bench.disk, 2 * MIB + 4096, b"a file since");
    let over = bench.go_on(name, Way::Finish).await;
    assert!(
        matches!(
            over,
            Outcome::CutOff(CutOff {
                why: Why::Disturbed { .. },
                ..
            })
        ),
        "{over:?}"
    );
    let written = &bench.image()[2 * MIB as usize + 4096..][..12];
    assert_eq!(written, b"a file since");
}

#[tokio::test]
async fn another_disk_that_looks_the_same_is_not_taken_for_one_that_was_not_erased() {
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    let format = Change::Format {
        number: Some(1),
        format: Some(Format::Ext4),
        name: String::new(),
    };
    let before = bench.image();
    let name = bench.cut_after(1, format).await;
    let noted = bench.image();
    // The one that is there now has no note, and isn't as it was.
    fill(&bench.disk, 2 * MIB, 30, "mkntfs", &["-F", "-Q", "-q"]);
    let over = bench.go_on(name, Way::Finish).await;
    assert!(
        matches!(
            over,
            Outcome::CutOff(CutOff {
                why: Why::Disturbed { .. },
                ..
            })
        ),
        "{over:?}"
    );
    // One that is all as it was had nothing erased.
    write(&bench.disk, 0, &before);
    assert_eq!(
        bench.go_on(name, Way::Finish).await,
        Outcome::NotDone(Why::Stopped)
    );
    assert!(noted != before);
}

#[tokio::test]
async fn a_part_that_is_mounted_by_now_is_not_taken_back() {
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    put_file(Format::Ext4, &bench.disk, 2 * MIB, 30);
    let before = bench.image();
    let resize = Change::Resize {
        number: 1,
        length: 20 * MIB,
    };
    let name = bench.cut_in_the_last_step(resize).await;
    bench.computer.part("sda", "sda1", 2 * MIB, "8:1");
    fs::copy(&bench.disk, bench.computer.path().join("dev/sda1")).expect("copied");
    bench.computer.put(
        "proc/self/mountinfo",
        "1 1 8:1 / /mnt rw - ext4 /dev/sda1 rw\n",
    );
    let over = bench.go_on(name, Way::Reverse).await;
    let in_use = Why::InUse(Use::Mounted("/mnt".to_owned()));
    assert_eq!(
        over,
        Outcome::CutOff(CutOff {
            why: in_use,
            reversible: true,
            written: 0,
            most: 0
        })
    );
    bench.computer.put("proc/self/mountinfo", "");
    assert_eq!(
        bench.go_on(name, Way::Reverse).await,
        Outcome::NotDone(Why::Stopped)
    );
    assert!(bench.image()[..3 * MIB as usize] == before[..3 * MIB as usize]);
    assert!(bench.has_file(Format::Ext4, (2 * MIB, 30 * MIB)));
}

#[tokio::test]
async fn a_change_waits_for_the_journal_that_it_was_begun_in() {
    let bench = Bench::new(40);
    *bench.journal.left.lock().expect("unpoisoned") = Some(1);
    let (_, work, _feed) = bench.start(make(2, 30, None)).await;
    while !bench.journal.waited.load(Ordering::SeqCst) {
        assert!(work.outcome.borrow().is_none(), "it ended first");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let other = Arc::new(Looked {
        journal: FolderJournal::at(bench.kept.path().join("other")).expect("a journal"),
        looks: AtomicUsize::new(0),
    });
    // An application's own journal need not be in a folder.
    assert_eq!(other.folder(), None);
    bench.changer.attach(Some(other.clone()));
    // It looks there for what it has told so far, finds nothing, and tells it nothing.
    while other.looks.load(Ordering::SeqCst) < 2 {
        assert!(work.outcome.borrow().is_none());
        assert_eq!(other.changes().expect("read"), []);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(bench.image()[..MIB as usize].iter().all(|&byte| byte == 0));
    *bench.journal.left.lock().expect("unpoisoned") = None;
    bench.changer.attach(Some(bench.journal.clone()));
    assert_eq!(ended(&work).await, DONE);
}

#[tokio::test]
async fn nothing_is_gone_on_with_before_a_restart_and_one_that_waits_for_its_journal_ends() {
    let mut bench = Bench::new(40);
    let name = bench.cut_after(2, make(2, 30, None)).await;
    bench.changer.close();
    assert_eq!(
        bench.changer.go_on(name, Way::Finish).map(drop),
        Err(Why::Stopped)
    );
    bench.changer.open();
    assert_eq!(bench.go_on(name, Way::Finish).await, DONE);
    bench.changer.forget(name).expect("told");
    *bench.journal.left.lock().expect("unpoisoned") = Some(1);
    let (_, work, _feed) = bench.start(make(35, 2, None)).await;
    while !bench.journal.waited.load(Ordering::SeqCst) {
        assert!(work.outcome.borrow().is_none(), "it ended first");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    bench.changer.attach(None);
    bench.changer.close();
    assert!(!matches!(ended(&work).await, Outcome::Done { .. }));
}

#[tokio::test]
async fn a_table_that_would_lose_something_is_left_alone() {
    let odd = async |bench: &Bench, change: Change| {
        let before = bench.image();
        assert_eq!(bench.make(change).await, Outcome::NotDone(Why::OddTable));
        assert!(bench.image() == before);
    };
    // Its entries are further on, with something before them.
    let bench = Bench::new(40);
    assert!(
        tool(
            "sgdisk",
            &["-j", "1024", "-n", "1:20480:40959", text(&bench.disk)]
        )
        .status
        .success()
    );
    odd(&bench, Change::Delete { number: 1 }).await;
    // The first sector has a part for older systems too.
    let bench = Bench::new(40);
    assert!(
        tool(
            "sgdisk",
            &["-n", "1:20480:40959", "-h", "1", text(&bench.disk)]
        )
        .status
        .success()
    );
    odd(&bench, Change::Delete { number: 1 }).await;
    // The disk is shorter than it was, and its last part goes to the end.
    let bench = Bench::new(40);
    assert!(
        tool(
            "sgdisk",
            &["-n", "1:2048:4095", "-n", "2:20480:0", text(&bench.disk)]
        )
        .status
        .success()
    );
    let shorter = 39 * MIB;
    fs::File::options()
        .write(true)
        .open(&bench.disk)
        .expect("opened")
        .set_len(shorter)
        .expect("cut");
    bench
        .computer
        .put("sys/block/sda/size", (shorter / 512).to_string());
    odd(&bench, Change::Delete { number: 1 }).await;
}

#[tokio::test]
async fn a_feed_that_ends_too_early_is_another_disk_image() {
    let image = system(45);
    let bench = Bench::new(80);
    let (_, work, sender) = bench
        .start(Change::Image {
            number: None,
            length: None,
            mark: Vec::new(),
        })
        .await;
    feed(&sender, &image[..20 * MIB as usize]).await;
    sender.send(Fed::All(18 * MIB)).await.expect("taken");
    let over = ended(&work).await;
    assert!(
        matches!(
            over,
            Outcome::CutOff(CutOff {
                why: Why::OtherImage,
                ..
            })
        ),
        "{over:?}"
    );
}

#[tokio::test]
async fn what_has_the_whole_disk_or_a_part_around_it_keeps_it_from_being_changed() {
    let bench = Bench::new(60);
    assert_eq!(bench.make(make(2, 10, Some(Format::Ext4))).await, DONE);
    // The system still has a part that the table hasn't.
    bench.computer.part("sda", "sda7", 20 * MIB, "8:7");
    bench.computer.put(
        "proc/self/mountinfo",
        "1 1 8:7 / /old rw - ext4 /dev/sda7 rw\n",
    );
    let old = || Outcome::NotDone(Why::InUse(Use::Mounted("/old".to_owned())));
    assert_eq!(bench.make(make(20, 10, None)).await, old());
    assert_eq!(
        bench
            .make(Change::Resize {
                number: 1,
                length: 30 * MIB
            })
            .await,
        old()
    );
    bench.computer.put("proc/self/mountinfo", "");
    bench.computer.put("sys/block/sda/holders/md126", "");
    assert_eq!(
        bench.make(Change::Delete { number: 1 }).await,
        Outcome::NotDone(Why::InUse(Use::Under("md126".to_owned())))
    );

    // One part inside another, as a disk image to install from can have.
    let bench = Bench::new(60);
    let slot = |start: u32, length: u32| {
        let mut slot = [0; 16];
        slot[4] = 0x83;
        slot[8..12].copy_from_slice(&start.to_le_bytes());
        slot[12..].copy_from_slice(&length.to_le_bytes());
        slot
    };
    let table = [slot(2048, 81920), slot(20480, 20480), [0; 16], [0; 16]];
    write(
        &bench.disk,
        446,
        &[table.as_flattened(), &[0x55, 0xAA]].concat(),
    );
    bench.computer.part("sda", "sda1", MIB, "8:1");
    bench.computer.put(
        "proc/self/mountinfo",
        "1 1 8:1 / /old rw - iso9660 /dev/sda1 ro\n",
    );
    let format = Change::Format {
        number: Some(2),
        format: Some(Format::Ext4),
        name: String::new(),
    };
    assert_eq!(bench.make(format).await, old());
}

#[tokio::test]
async fn a_format_that_the_tool_would_not_do_erases_nothing() {
    let bench = Bench::new(60);
    assert_eq!(bench.make(make(2, 1, None)).await, DONE);
    assert_eq!(bench.make(make(4, 40, Some(Format::Ext4))).await, DONE);
    let before = bench.image();
    let format = |number: u64, format: Format, name: &str| Change::Format {
        number: Some(number),
        format: Some(format),
        name: name.to_owned(),
    };
    let small = bench.make(format(1, Format::Ntfs, "")).await;
    assert!(matches!(small, Outcome::NotDone(Why::Tool(_))), "{small:?}");
    assert!(bench.image() == before);
    // Names that FAT has no letters for are made to fit.
    for (name, is) in [("v1.0", "V1_0"), ("a/b", "A_B"), ("Größe", "GR_SSE")] {
        assert_eq!(bench.make(format(2, Format::Fat, name)).await, DONE);
        let fat = Holds::Filesystem {
            kind: "fat".to_owned(),
            name: is.to_owned(),
            used: None,
            asleep: Some(false),
        };
        assert_eq!(bench.disk().await.part(2).expect("there").holds, fat);
    }
}

#[tokio::test]
async fn a_stop_ends_the_wait_for_a_journal_that_is_gone() {
    let bench = Bench::new(40);
    *bench.journal.left.lock().expect("unpoisoned") = Some(1);
    let (name, work, _feed) = bench.start(make(2, 30, None)).await;
    while !bench.journal.waited.load(Ordering::SeqCst) {
        assert!(work.outcome.borrow().is_none(), "it ended first");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    work.stop();
    assert!(matches!(ended(&work).await, Outcome::NotKnown(_)));
    // Nothing was written, and the journal says so once it is back.
    *bench.journal.left.lock().expect("unpoisoned") = None;
    assert_eq!(
        bench.changer.outcome(name).expect("read").expect("there").2,
        Outcome::NotDone(Why::Stopped)
    );
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
}

#[tokio::test]
async fn one_change_at_a_time_goes_on_with_a_disk() {
    let mut bench = Bench::new(80);
    let name = bench.cut_after(2, make(2, 10, None)).await;
    // The journal that has it is away, and another change begins in another.
    let first = bench.journal.clone();
    let other = Arc::new(Cut {
        journal: FolderJournal::at(bench.kept.path().join("other")).expect("a journal"),
        left: Mutex::new(Some(1)),
        waited: AtomicBool::new(false),
    });
    bench.changer.attach(Some(other.clone()));
    let (_, work, _feed) = bench.start(make(30, 10, None)).await;
    while !other.waited.load(Ordering::SeqCst) {
        assert!(work.outcome.borrow().is_none(), "it ended first");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    bench.changer.attach(Some(first));
    let over = bench.go_on(name, Way::Finish).await;
    assert!(
        matches!(over, Outcome::CutOff(CutOff { why: Why::Busy, .. })),
        "{over:?}"
    );
    *other.left.lock().expect("unpoisoned") = None;
    bench.changer.attach(Some(other));
    assert!(matches!(
        ended(&work).await,
        Outcome::Done { .. } | Outcome::CutOff(_)
    ));
}

#[tokio::test]
async fn one_that_was_reversed_meanwhile_is_not_finished() {
    let mut bench = Bench::new(80);
    let name = bench.cut_in_the_last_step(make(2, 10, None)).await;
    assert_eq!(
        bench.go_on(name, Way::Reverse).await,
        Outcome::NotDone(Why::Stopped)
    );
    let before = bench.image();
    assert_eq!(
        bench.go_on(name, Way::Finish).await,
        Outcome::NotDone(Why::Stopped)
    );
    assert!(bench.image() == before);
    bench.changer.forget(name).expect("told");
    assert_eq!(
        bench.changer.go_on(name, Way::Finish).map(drop),
        Err(Why::NoPart)
    );
}

#[tokio::test]
async fn a_table_with_one_half_that_is_whole_is_changed_by_that() {
    let bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 10, None)).await, DONE);
    assert_eq!(bench.make(make(20, 10, None)).await, DONE);
    let ids = |image: &[u8]| -> Vec<[u8; 16]> {
        [72, 1024 + 16, 1024 + 144]
            .map(|at| {
                image[if at == 72 { 512 + 56 } else { at }..][..16]
                    .try_into()
                    .expect("sixteen")
            })
            .into()
    };
    let mut each = ids(&bench.image());
    // The first sector that a part can have, the table takes those before.
    assert_eq!(bench.image()[512 + 40..512 + 48], 34_u64.to_le_bytes());
    write(&bench.disk, 512, &[0; 512]);
    assert_eq!(bench.make(Change::Delete { number: 1 }).await, DONE);
    verified(&bench.disk);
    assert_eq!(parts(&bench.disk().await).1.len(), 1);
    assert_eq!(ids(&bench.image())[2], each[2]);
    // Each has an identifier of its own, of the kind that is random.
    assert!(
        each.iter().all(|id| id[7] >> 4 == 4 && id[8] >> 6 == 2),
        "{each:?}"
    );
    let other = Bench::new(40);
    assert_eq!(other.make(make(2, 10, None)).await, DONE);
    each.push(ids(&other.image())[0]);
    each.sort();
    each.dedup();
    assert_eq!(each.len(), 4);
}

#[tokio::test]
async fn one_that_only_its_last_record_was_missing_of_is_done() {
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    let format = Change::Format {
        number: Some(1),
        format: Some(Format::Ext4),
        name: String::new(),
    };
    let name = bench.cut_after(3, format).await;
    let formatted = bench.image();
    // What was in the place of the note is the tool's, and not what was left of the note.
    assert!(
        formatted[2 * MIB as usize..][..1024]
            .iter()
            .all(|&byte| byte == 0)
    );
    assert_eq!(bench.go_on(name, Way::Finish).await, DONE);
    assert!(bench.image() == formatted);
}

#[tokio::test]
async fn what_is_used_by_now_is_not_gone_on_with() {
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 10, None)).await, DONE);
    let before = bench.image();
    let whole = Change::Format {
        number: None,
        format: None,
        name: String::new(),
    };
    let name = bench.cut_after(2, whole).await;
    // Nothing of the last step came to the disk, and its part is mounted.
    write(&bench.disk, 0, &before);
    bench.computer.part("sda", "sda1", 2 * MIB, "8:1");
    fs::copy(&bench.disk, bench.computer.path().join("dev/sda1")).expect("copied");
    bench.computer.put("sys/block/sda/dev", "8:0\n");
    let why = |outcome: Outcome| match outcome {
        Outcome::CutOff(cut) => cut.why,
        other => panic!("{other:?}"),
    };
    bench.computer.put(
        "proc/self/mountinfo",
        "1 1 8:1 / /mnt rw - ext4 /dev/sda1 rw\n",
    );
    assert_eq!(
        why(bench.go_on(name, Way::Finish).await),
        Why::InUse(Use::Mounted("/mnt".to_owned()))
    );
    // Nor is one that a program has open, where all of it is changed.
    bench.computer.put("proc/self/mountinfo", "");
    bench.computer.put("proc/77/comm", "dd\n");
    fs::create_dir_all(bench.computer.path().join("proc/77/fd")).expect("made");
    let open = bench.computer.path().join("proc/77/fd/3");
    std::os::unix::fs::symlink("/dev/sda", &open).expect("linked");
    assert_eq!(
        why(bench.go_on(name, Way::Finish).await),
        Why::InUse(Use::Open("dd".to_owned()))
    );
    fs::remove_file(&open).expect("closed");
    assert_eq!(bench.go_on(name, Way::Finish).await, DONE);
    // With one part, it can go on.
    let name = bench.cut_after(2, make(2, 10, None)).await;
    std::os::unix::fs::symlink("/dev/sda", &open).expect("linked");
    assert_eq!(bench.go_on(name, Way::Finish).await, DONE);
}

#[tokio::test]
async fn a_disk_image_that_lost_its_journal_can_be_stopped() {
    let image = system(45);
    let bench = Bench::new(80);
    // That it erases, its first MiB, and what the first stretch may write and wrote. Then there is no more journal.
    *bench.journal.left.lock().expect("unpoisoned") = Some(4);
    let (_, work, sender) = bench
        .start(Change::Image {
            number: None,
            length: None,
            mark: Vec::new(),
        })
        .await;
    // More than fits in what is on its way, so it is given for as long as the server waits.
    tokio::select! {
        () = async {
            feed(&sender, &image).await;
            std::future::pending().await
        } => {}
        () = async {
            while !bench.journal.waited.load(Ordering::SeqCst) {
                assert!(work.outcome.borrow().is_none(), "it ended first");
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        } => {}
    }
    bench.changer.attach(None);
    work.stop();
    let Outcome::CutOff(cut) = ended(&work).await else {
        panic!("it was erased")
    };
    // As far as this program knows.
    assert_eq!(
        (cut.reversible, cut.written, cut.most),
        (false, 16 * MIB, 32 * MIB)
    );
}

#[tokio::test]
async fn a_part_that_has_another_number_by_now_is_known_by_where_it_is() {
    let format = Change::Format {
        number: Some(1),
        format: Some(Format::Ext4),
        name: String::new(),
    };
    // One that was erased, and one that was prepared first. Each was cut off just before it was told that it is done.
    for (records, change) in [(3, format), (2, Change::Mend { number: 1 })] {
        let mut bench = Bench::new(40);
        assert_eq!(bench.make(make(2, 30, Some(Format::Ext4))).await, DONE);
        let name = if records == 2 {
            bench.cut_in_the_last_step(change).await
        } else {
            bench.cut_after(records, change).await
        };
        let again = ["-d", "1", "-n", "2:4096:65535", text(&bench.disk)];
        assert!(tool("sgdisk", &again).status.success());
        bench.computer.part("sda", "sda2", 2 * MIB, "8:2");
        bench.computer.put("sys/block/sda/sda2/partition", "2\n");
        bench.computer.put(
            "proc/self/mountinfo",
            "1 1 8:2 / /mnt rw - ext4 /dev/sda2 rw\n",
        );
        let before = bench.image();
        let Outcome::CutOff(cut) = bench.go_on(name, Way::Finish).await else {
            panic!("it was written to while it is in use")
        };
        assert_eq!(cut.why, Why::InUse(Use::Mounted("/mnt".to_owned())));
        assert!(bench.image() == before);
    }
}

/// A computer that keeps what was claimed of it, and on which another program can have everything.
struct Claims {
    linux: Linux,
    claimed: Mutex<Vec<Option<u64>>>,
    is_taken: AtomicBool,
    /// Something goes wrong that no one thought of.
    panics: AtomicBool,
    /// The system doesn't say which disks there are.
    says_nothing: AtomicBool,
    /// Each read of the disk by a tool takes a while, or fails.
    is_slow: AtomicBool,
    fails: AtomicBool,
    /// Someone has the disk when it is looked at and not when it is claimed, or the other way round.
    is_only_seen: AtomicBool,
    is_only_met: AtomicBool,
    /// The system looks at a disk for a moment each time that it was open to be changed.
    looks: AtomicBool,
    looked: Mutex<Option<std::time::Instant>>,
}

/// How long the system looks at a disk.
const LOOK: std::time::Duration = std::time::Duration::from_millis(400);

/// A disk of which each read by a tool takes a while, or fails.
struct Dying(Box<dyn crate::bytes::Bytes>, bool);

impl crate::bytes::Bytes for Dying {
    fn length(&self) -> u64 {
        self.0.length()
    }
    fn read_at(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        // A listing reads a few bytes or whole MiB, and a tool by FUSE what is between.
        if (4096..MIB as usize).contains(&into.len()) && at >= 2 * MIB {
            if self.1 {
                return Err(io::Error::other("a bad sector"));
            }
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
        self.0.read_at(into, at)
    }
}

impl crate::server::Computer for Claims {
    fn disks(&self) -> Result<Vec<crate::server::Known>, String> {
        if self.says_nothing.load(Ordering::SeqCst) {
            return Err("no /sys".to_owned());
        }
        let mut disks = self.linux.disks()?;
        let looked = *self.looked.lock().expect("unpoisoned");
        if looked.is_some_and(|at| at.elapsed() < LOOK) {
            for disk in &mut disks {
                disk.uses.push(Use::Open("udev".to_owned()));
            }
        }
        Ok(disks)
    }
    fn is_held(&self, name: &str) -> bool {
        // As the system says of what someone has for himself.
        let is_seen = |flag: &AtomicBool| flag.load(Ordering::SeqCst);
        is_seen(&self.is_taken) || is_seen(&self.is_only_seen) || self.linux.is_held(name)
    }
    fn open(&self, name: &str) -> io::Result<Box<dyn crate::bytes::Bytes>> {
        let disk = self.linux.open(name)?;
        let fails = self.fails.load(Ordering::SeqCst);
        Ok(if fails || self.is_slow.load(Ordering::SeqCst) {
            Box::new(Dying(disk, fails))
        } else {
            disk
        })
    }
    fn to_change(&self, name: &str) -> io::Result<Arc<dyn crate::engine::Device>> {
        if self.looks.load(Ordering::SeqCst) {
            *self.looked.lock().expect("unpoisoned") = Some(std::time::Instant::now());
        }
        self.linux.to_change(name)
    }
    fn has(&self, name: &str, folder: &Path) -> bool {
        self.linux.has(name, folder)
    }
    fn claim(&self, _: &str, part: Option<u64>) -> io::Result<Box<dyn Send>> {
        assert!(
            !self.panics.load(Ordering::SeqCst),
            "no one thought of this"
        );
        if self.is_taken.load(Ordering::SeqCst) || self.is_only_met.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        self.claimed.lock().expect("unpoisoned").push(part);
        Ok(Box::new(()))
    }
    fn take_up(&self, name: &str) -> bool {
        self.linux.take_up(name)
    }
}

#[tokio::test]
async fn what_a_change_touches_is_claimed_and_no_more() {
    let mut bench = Bench::new(80);
    let claims = Arc::new(Claims {
        linux: Linux::at(bench.computer.path()),
        claimed: Mutex::default(),
        is_taken: AtomicBool::new(false),
        panics: AtomicBool::new(false),
        says_nothing: AtomicBool::new(false),
        is_slow: AtomicBool::new(false),
        fails: AtomicBool::new(false),
        is_only_seen: AtomicBool::new(false),
        is_only_met: AtomicBool::new(false),
        looks: AtomicBool::new(false),
        looked: Mutex::new(None),
    });
    let kept = bench.kept.path().to_owned();
    let watched = |bench: &mut Bench| {
        bench.changer = Arc::new(Changer::new(
            claims.clone(),
            Arc::new(|_, _| None),
            256 * MIB,
            kept.clone(),
        ));
        bench.changer.attach(Some(bench.journal.clone()));
    };
    let claimed = || std::mem::take(&mut *claims.claimed.lock().expect("unpoisoned"));
    watched(&mut bench);
    let format = |number| Change::Format {
        number,
        format: number.map(|_| Format::Ext4),
        name: String::new(),
    };
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    claimed();
    assert_eq!(bench.make(format(Some(1))).await, DONE);
    assert_eq!(claimed(), [Some(2 * MIB)]);
    claims.is_taken.store(true, Ordering::SeqCst);
    assert_eq!(
        bench.make(format(Some(1))).await,
        Outcome::NotDone(Why::InUse(Use::Held))
    );
    claims.is_taken.store(false, Ordering::SeqCst);
    // A change ends even then, and the disk is free for another.
    claims.panics.store(true, Ordering::SeqCst);
    assert!(matches!(
        bench.make(format(Some(1))).await,
        Outcome::NotKnown(_)
    ));
    claims.panics.store(false, Ordering::SeqCst);

    // So is it where one that was cut off is gone on with. A disk image over the whole disk begins where the disk does.
    let whole = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let (name, work, sender) = bench.start(whole).await;
    feed(&sender, &system(45)[..36 * MIB as usize]).await;
    work.stop();
    assert!(matches!(ended(&work).await, Outcome::CutOff(_)));
    claimed();
    let work = bench
        .changer
        .go_on(name, Way::Finish)
        .expect("gone on with");
    work.feed.send(Fed::Gone).await.expect("taken");
    let _ = ended(&work).await;
    assert_eq!(claimed(), [None]);
}

#[tokio::test]
async fn a_new_part_is_empty_to_its_very_end() {
    let bench = Bench::new(40);
    write(&bench.disk, 9 * MIB, &vec![7; 24 * MIB as usize]);
    assert_eq!(bench.make(make(10, 20, None)).await, DONE);
    let image = bench.image();
    let is = |from: u64, byte: u8| {
        image[(from * MIB) as usize..][..MIB as usize]
            .iter()
            .all(|&is| is == byte)
    };
    assert!(is(9, 7) && is(10, 0) && is(29, 0) && is(30, 7));
}

#[tokio::test]
async fn a_disk_image_with_something_missing_in_it_is_not_written() {
    let image = system(45);
    let bench = Bench::new(80);
    let before = bench.image();
    let whole = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let (_, work, sender) = bench.start(whole).await;
    feed(&sender, &image[..300_000]).await;
    feed_from(&sender, 300_001, &image[300_001..]).await;
    assert_eq!(ended(&work).await, Outcome::NotDone(Why::OtherImage));
    assert!(bench.image() == before);
}

#[tokio::test]
async fn a_disk_image_can_fill_the_disk() {
    let mut image = system(45);
    image.resize(48 * MIB as usize, 3);
    let bench = Bench::new(48);
    let whole = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let (_, work, sender) = bench.start(whole).await;
    feed(&sender, &image).await;
    sender
        .send(Fed::All(image.len() as u64))
        .await
        .expect("taken");
    assert_eq!(ended(&work).await, DONE);
    assert!(bench.image() == image);
}

#[tokio::test]
async fn what_is_mended_right_after_the_first_mebibyte_is_mended() {
    let bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    let with = [
        "-q",
        "-t",
        "ext4",
        "-b",
        "4096",
        "-O",
        "^metadata_csum,^uninit_bg",
    ];
    fill(&bench.disk, 2 * MIB, 30, "mke2fs", &with);
    // A file there that has a kind but no name, and wasn't deleted.
    write(&bench.disk, 3 * MIB, &0x81A4_u16.to_le_bytes());
    let before = bench.image();
    assert_eq!(bench.make(Change::Mend { number: 1 }).await, DONE);
    let after = bench.image();
    let there = 3 * MIB as usize..3 * MIB as usize + 4096;
    assert!(before[there.clone()] != after[there]);
}

/// A journal in which the first look at what there is takes a while, and sees what came meanwhile.
struct Slow {
    journal: FolderJournal,
    looks: AtomicUsize,
}

impl Slow {
    fn wait_for(&self, is: impl Fn() -> bool) {
        if self.looks.fetch_add(1, Ordering::SeqCst) == 0 {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while !is() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

impl Journal for Slow {
    fn changes(&self) -> io::Result<Vec<Name>> {
        self.journal.changes()
    }
    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
        self.wait_for(|| {
            self.journal
                .records(change)
                .is_ok_and(|records| !records.is_empty())
        });
        self.journal.records(change)
    }
    fn add(&self, change: Name, record: &[u8]) -> io::Result<()> {
        self.journal.add(change, record)
    }
    fn erase(&self, change: Name) -> io::Result<()> {
        self.journal.erase(change)
    }
}

#[tokio::test]
async fn one_that_begins_as_it_is_looked_for_is_not_taken_for_left() {
    let bench = Bench::new(40);
    let journal = Arc::new(Slow {
        journal: FolderJournal::at(bench.kept.path().join("slow")).expect("a journal"),
        looks: AtomicUsize::new(0),
    });
    bench.changer.attach(Some(journal.clone()));
    let name = Name::new();
    let target = bench.disk().await.target();
    let changer = bench.changer.clone();
    let looking = std::thread::spawn(move || changer.known(name));
    while journal.looks.load(Ordering::SeqCst) == 0 {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let work = bench
        .changer
        .begin(name, target, make(2, 10, None))
        .expect("new");
    assert!(matches!(looking.join().expect("looked"), ByName::None));
    assert_eq!(ended(&work).await, DONE);
    let said = bench.changer.outcome(name).expect("read").expect("there").2;
    assert_eq!(said, DONE);
}

#[tokio::test]
async fn a_format_that_lost_its_journal_says_that_all_can_be_written_over() {
    let bench = Bench::new(80);
    assert_eq!(bench.make(make(2, 60, None)).await, DONE);
    *bench.journal.left.lock().expect("unpoisoned") = Some(2);
    let format = Change::Format {
        number: Some(1),
        format: Some(Format::Ext4),
        name: String::new(),
    };
    let (_, work, _feed) = bench.start(format).await;
    while !bench.journal.waited.load(Ordering::SeqCst) {
        assert!(work.outcome.borrow().is_none(), "it ended first");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    bench.changer.attach(None);
    work.stop();
    let Outcome::CutOff(cut) = ended(&work).await else {
        panic!("it was erased")
    };
    assert_eq!(
        (cut.reversible, cut.written, cut.most),
        (false, 0, 60 * MIB)
    );
}

#[tokio::test]
async fn why_no_disk_is_known_is_said_and_a_change_can_go_on_afterwards() {
    for (way, after) in [
        (Way::Finish, DONE),
        (Way::Reverse, Outcome::NotDone(Why::Stopped)),
    ] {
        let mut bench = Bench::new(40);
        let target = bench.disk().await.target();
        let name = bench.cut_in_the_last_step(make(2, 10, None)).await;
        let claims = Arc::new(Claims {
            linux: Linux::at(bench.computer.path()),
            claimed: Mutex::default(),
            is_taken: AtomicBool::new(false),
            panics: AtomicBool::new(false),
            says_nothing: AtomicBool::new(true),
            is_slow: AtomicBool::new(false),
            fails: AtomicBool::new(false),
            is_only_seen: AtomicBool::new(false),
            is_only_met: AtomicBool::new(false),
            looks: AtomicBool::new(false),
            looked: Mutex::new(None),
        });
        let kept = bench.kept.path().to_owned();
        bench.changer = Arc::new(Changer::new(
            claims.clone(),
            Arc::new(|_, _| None),
            256 * MIB,
            kept,
        ));
        bench.changer.attach(Some(bench.journal.clone()));
        let why = Why::Unlisted("no /sys".to_owned());
        assert_eq!(bench.range(&target, 1), Err(why.clone()));
        let Outcome::CutOff(cut) = bench.go_on(name, way).await else {
            panic!("it went on")
        };
        assert_eq!((cut.why, cut.reversible), (why, true));
        claims.says_nothing.store(false, Ordering::SeqCst);
        assert_eq!(bench.go_on(name, way).await, after);
    }
}

/// Writes an MBR with these parts, each from a sector on and so many long.
fn write_mbr(disk: &Path, parts: [(u32, u32); 4]) {
    let slots = parts.map(|(start, length)| {
        let mut slot = [0; 16];
        slot[4] = if length > 0 { 0x83 } else { 0 };
        slot[8..12].copy_from_slice(&start.to_le_bytes());
        slot[12..].copy_from_slice(&length.to_le_bytes());
        slot
    });
    write(disk, 446, &[slots.as_flattened(), &[0x55, 0xAA]].concat());
}

fn format(number: Option<u64>, format: Option<Format>) -> Change {
    Change::Format {
        number,
        format,
        name: String::new(),
    }
}

#[tokio::test]
async fn a_part_that_lies_over_the_table_or_another_part_is_left_alone() {
    // As a disk image to install from has: a part from the very start, with another in it.
    for (parts, number) in [
        ([(0, 40960), (0, 0), (0, 0), (0, 0)], 1),
        ([(2048, 40960), (20480, 2048), (0, 0), (0, 0)], 1),
        ([(2048, 40960), (20480, 2048), (0, 0), (0, 0)], 2),
    ] {
        let bench = Bench::new(40);
        write_mbr(&bench.disk, parts);
        let before = bench.image();
        for change in [
            format(Some(number), Some(Format::Ext4)),
            Change::Image {
                number: Some(number),
                length: None,
                mark: Vec::new(),
            },
        ] {
            assert_eq!(bench.disk().await.allows(&change), Err(Why::OddTable));
            assert_eq!(bench.make(change).await, Outcome::NotDone(Why::OddTable));
        }
        assert!(bench.image() == before);
    }
    // One right after the table is no such part.
    let bench = Bench::new(40);
    write_mbr(&bench.disk, [(1, 40960), (0, 0), (0, 0), (0, 0)]);
    assert_eq!(bench.disk().await.allows(&format(Some(1), None)), Ok(()));
    // One right beside another is.
    let bench = Bench::new(40);
    write_mbr(&bench.disk, [(2048, 20480), (22528, 20480), (0, 0), (0, 0)]);
    assert_eq!(bench.make(format(Some(1), Some(Format::Ext4))).await, DONE);
    assert_eq!(bench.make(format(Some(2), Some(Format::Ext4))).await, DONE);
}

#[tokio::test]
async fn an_erased_part_stays_cut_off_whatever_keeps_it_from_going_on() {
    // Its number is another one's by now, or no one's.
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    let name = bench
        .cut_after(2, format(Some(1), Some(Format::Ext4)))
        .await;
    let again = ["-d", "1", "-n", "2:4096:65535", text(&bench.disk)];
    assert!(tool("sgdisk", &again).status.success());
    let is_cut = |outcome: Outcome, why: Why| {
        assert!(
            matches!(outcome, Outcome::CutOff(CutOff { why: is, reversible: false, .. }) if is == why)
        );
    };
    is_cut(bench.go_on(name, Way::Finish).await, Why::NoPart);
    is_cut(
        bench.changer.outcome(name).expect("read").expect("there").2,
        Why::NoPart,
    );

    // It is given a disk image for sectors of another size.
    let bench = Bench::new(80);
    let whole = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let (name, work, sender) = bench.start(whole).await;
    // Cut off before the first stretch was safe.
    *bench.journal.left.lock().expect("unpoisoned") = Some(3);
    let image = system(45);
    tokio::select! {
        () = async {
            feed(&sender, &image).await;
            std::future::pending().await
        } => {}
        () = async {
            while !bench.journal.waited.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        } => {}
    }
    work.stop();
    assert!(matches!(ended(&work).await, Outcome::CutOff(_)));
    *bench.journal.left.lock().expect("unpoisoned") = None;
    let mut other = vec![0; 40 * MIB as usize];
    other[510..512].copy_from_slice(&[0x55, 0xAA]);
    other[450] = 0xEE;
    let table = crate::edit::Gpt::empty(4096).halves(&super::listings::Held::of(other.clone()));
    let [first, _] = table.expect("read").expect("fits");
    other[..first.new.len()].copy_from_slice(&first.new);
    let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
    feed(&work.feed, &other).await;
    is_cut(ended(&work).await, Why::Missized);
    is_cut(
        bench.changer.outcome(name).expect("read").expect("there").2,
        Why::Missized,
    );
}

#[tokio::test]
async fn a_change_that_only_the_journal_does_not_know_is_done_whichever_way_it_is_gone_on_with() {
    for way in [Way::Finish, Way::Reverse] {
        let mut bench = Bench::new(60);
        let name = bench.cut_after(2, make(2, 50, Some(Format::Ext4))).await;
        // The person sees the part, and puts something on it.
        put_file(Format::Ext4, &bench.disk, 2 * MIB, 50);
        assert_eq!(bench.go_on(name, way).await, DONE);
        assert!(bench.has_file(Format::Ext4, (2 * MIB, 50 * MIB)));
        assert_eq!(parts(&bench.disk().await).1.len(), 1);
        // So is a resize, whose filesystem was used since.
        let name = bench
            .cut_after(
                2,
                Change::Resize {
                    number: 1,
                    length: 40 * MIB,
                },
            )
            .await;
        let part = bench.scratch.path().join("used");
        fs::write(&part, &bench.image()[2 * MIB as usize..42 * MIB as usize]).expect("written");
        assert!(
            tool("debugfs", &["-w", "-R", "ssv mnt_count 7", text(&part)])
                .status
                .success()
        );
        write(&bench.disk, 2 * MIB, &fs::read(&part).expect("read"));
        let used = bench.image();
        assert_eq!(bench.go_on(name, way).await, DONE);
        assert!(bench.image() == used);
    }
    // The first half of the table is the one that a system goes by, or the second where the first isn't whole.
    for is_damaged in [false, true] {
        let mut bench = Bench::new(60);
        assert_eq!(bench.make(make(2, 5, None)).await, DONE);
        if is_damaged {
            write(&bench.disk, 512, &[0; 512]);
        }
        let before = bench.image();
        let name = bench.cut_after(2, make(10, 40, None)).await;
        let made = bench.image();
        let (first, second) = (..MIB as usize, 59 * MIB as usize..);
        // Only the half that is written first is.
        if is_damaged {
            write(&bench.disk, 59 * MIB, &before[second]);
        } else {
            write(&bench.disk, 0, &before[first]);
            assert_eq!(
                bench.go_on(name, Way::Reverse).await,
                Outcome::NotDone(Why::Stopped)
            );
            assert!(bench.image() == before);
            continue;
        }
        let is_kept = |outcome: Outcome| {
            let Outcome::CutOff(cut) = outcome else {
                panic!("its part is gone")
            };
            assert_eq!((cut.why, cut.reversible), (Why::NotReversible, false));
        };
        is_kept(bench.go_on(name, Way::Reverse).await);
        is_kept(bench.changer.outcome(name).expect("read").expect("there").2);
        assert_eq!(bench.go_on(name, Way::Finish).await, DONE);
        assert!(bench.image() == made);
    }
    let mut bench = Bench::new(60);
    assert_eq!(bench.make(make(2, 50, None)).await, DONE);
    let made = bench.image();
    // With neither, it can be reversed.
    let name = bench.cut_after(2, Change::Delete { number: 1 }).await;
    write(&bench.disk, 0, &made);
    assert_eq!(
        bench.go_on(name, Way::Reverse).await,
        Outcome::NotDone(Why::Stopped)
    );
    assert!(bench.image() == made);
}

#[tokio::test]
async fn the_only_good_half_of_a_table_is_known() {
    for is_damaged in [false, true] {
        let mut bench = Bench::new(40);
        assert_eq!(bench.make(make(2, 10, None)).await, DONE);
        if is_damaged {
            write(&bench.disk, 512, &[0; 512]);
        }
        let name = bench.cut_after(2, make(20, 10, None)).await;
        let records = bench.journal.records(name).expect("read");
        let state = crate::engine::State::of(&records);
        let Some(crate::engine::State::Ready { step, .. }) = state else {
            panic!("it is ready")
        };
        assert_eq!(step.first_was_whole, !is_damaged);
    }
}

#[tokio::test]
async fn a_name_is_not_taken_for_what_a_tool_says_of_a_filesystem() {
    // Each would be read as a line, or a number, of the tool's.
    for name in ["Block size 1", "needs_recovery", "\nBlock size: 1"] {
        let bench = Bench::new(80);
        assert_eq!(bench.make(make(2, 60, None)).await, DONE);
        put_file(Format::Ext4, &bench.disk, 2 * MIB, 60);
        let part = bench.scratch.path().join("named");
        fs::write(&part, &bench.image()[2 * MIB as usize..62 * MIB as usize]).expect("written");
        assert!(tool("tune2fs", &["-L", name, text(&part)]).status.success());
        write(&bench.disk, 2 * MIB, &fs::read(&part).expect("read"));
        let before = bench.image();
        let resized = bench
            .make(Change::Resize {
                number: 1,
                length: 40 * MIB,
            })
            .await;
        if name.starts_with('\n') {
            assert!(
                matches!(resized, Outcome::NotDone(Why::Tool(_))),
                "{resized:?}"
            );
            assert!(bench.image() == before);
        } else {
            assert_eq!(resized, DONE, "{name}");
            assert!(bench.has_file(Format::Ext4, (2 * MIB, 40 * MIB)));
        }
    }
}

#[tokio::test]
async fn no_change_is_made_to_the_disk_that_has_the_journal() {
    let bench = Bench::new(40);
    let numbers =
        std::os::unix::fs::MetadataExt::dev(&fs::metadata(bench.kept.path()).expect("read"));
    let numbers = format!(
        "{}:{}",
        rustix::fs::major(numbers),
        rustix::fs::minor(numbers)
    );
    let why = || {
        Outcome::NotDone(Why::Journal(
            "it is on the disk that is to be changed".to_owned(),
        ))
    };
    let link = |to: &str| {
        let at = bench.computer.path().join("sys/dev/block");
        let _ = fs::remove_dir_all(&at);
        fs::create_dir_all(&at).expect("made");
        std::os::unix::fs::symlink(bench.computer.path().join(to), at.join(&numbers))
            .expect("linked");
    };
    // Its folder is on a part of the disk.
    bench.computer.part("sda", "sda5", 30 * MIB, "8:5");
    link("sys/block/sda/sda5");
    assert_eq!(bench.make(make(2, 10, None)).await, why());
    // Or on something that is built on it.
    bench.computer.put("sys/block/dm-0/slaves/sda5", "");
    fs::create_dir_all(bench.computer.path().join("sys/class/block")).expect("made");
    std::os::unix::fs::symlink(
        bench.computer.path().join("sys/block/sda/sda5"),
        bench.computer.path().join("sys/class/block/sda5"),
    )
    .expect("linked");
    link("sys/block/dm-0");
    assert_eq!(bench.make(make(2, 10, None)).await, why());
    // On another disk, it is in no one's way.
    bench.computer.put("sys/block/sdb/size", "1");
    link("sys/block/sdb");
    fs::remove_dir_all(bench.computer.path().join("sys/block/sda/sda5")).expect("removed");
    assert_eq!(bench.make(make(2, 10, None)).await, DONE);
}

#[tokio::test]
async fn what_would_be_dropped_without_a_word_is_refused() {
    let bench = Bench::new(40);
    let whole = format(None, Some(Format::Ext4));
    assert_eq!(bench.make(whole).await, Outcome::NotDone(Why::OnlyPart));
    let named = |length: usize| Change::Make {
        start: 2 * MIB,
        length: 10 * MIB,
        format: None,
        // Two of the table's units each.
        name: "\u{1F4BE}".repeat(length),
    };
    assert_eq!(bench.make(named(19)).await, Outcome::NotDone(Why::TooLong));
    assert_eq!(bench.make(named(18)).await, DONE);
    assert_eq!(
        bench.disk().await.part(1).expect("there").name,
        "\u{1F4BE}".repeat(18)
    );
}

#[tokio::test]
async fn a_range_that_is_stopped_lets_go_of_the_part() {
    let bench = Bench::new(60);
    assert_eq!(bench.make(make(2, 50, Some(Format::Ext4))).await, DONE);
    let target = bench.disk().await.target();
    let work = Arc::new(Work::new(
        target,
        Change::Resize {
            number: 1,
            length: 0,
        },
    ));
    work.stop();
    assert_eq!(bench.changer.range(&work), Err(Why::Stopped));
}

#[tokio::test]
async fn an_older_table_is_not_taken_for_the_one_that_the_disk_has() {
    let bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 10, None)).await, DONE);
    // An MBR takes the place of the first half, and its part goes over the second.
    write(&bench.disk, 0, &[0; 34 * 512]);
    write_mbr(
        &bench.disk,
        [(2048, 38 * 2048 + 2048), (0, 0), (0, 0), (0, 0)],
    );
    assert_eq!(bench.make(format(Some(1), Some(Format::Ext4))).await, DONE);
}

#[tokio::test]
async fn a_range_that_no_one_waits_for_is_waited_out() {
    let mut bench = Bench::new(40);
    let claims = Arc::new(Claims {
        linux: Linux::at(bench.computer.path()),
        claimed: Mutex::default(),
        is_taken: AtomicBool::new(false),
        panics: AtomicBool::new(false),
        says_nothing: AtomicBool::new(false),
        is_slow: AtomicBool::new(false),
        fails: AtomicBool::new(false),
        is_only_seen: AtomicBool::new(false),
        is_only_met: AtomicBool::new(false),
        looks: AtomicBool::new(false),
        looked: Mutex::new(None),
    });
    let kept = bench.kept.path().to_owned();
    bench.changer = Arc::new(Changer::new(
        claims.clone(),
        Arc::new(|_, _| None),
        256 * MIB,
        kept,
    ));
    bench.changer.attach(Some(bench.journal.clone()));
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    // The system has the part too, and a listing shows that it is held.
    bench.computer.part("sda", "sda1", 2 * MIB, "8:1");
    let target = bench.disk().await.target();
    let range = Arc::new(Work::new(
        target,
        Change::Resize {
            number: 1,
            length: 0,
        },
    ));
    let ranging = bench.changer.ranging(&range);
    claims.is_taken.store(true, Ordering::SeqCst);
    let erase = || format(Some(1), None);
    // Someone waits for it still.
    assert_eq!(
        bench.make(erase()).await,
        Outcome::NotDone(Why::InUse(Use::Held))
    );
    range.stop();
    // One that waits for it can be stopped.
    let (_, work, _feed) = bench.start(erase()).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(work.outcome.borrow().is_none());
    work.stop();
    assert_eq!(ended(&work).await, Outcome::NotDone(Why::Stopped));
    // And it goes on once the part is let go of.
    let (_, work, _feed) = bench.start(erase()).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(work.outcome.borrow().is_none());
    claims.is_taken.store(false, Ordering::SeqCst);
    drop(ranging);
    assert_eq!(ended(&work).await, DONE);
}

/// A journal that can be read so many times more, and then is gone.
struct Fading {
    journal: Arc<Cut>,
    reads: AtomicUsize,
}

impl Journal for Fading {
    fn changes(&self) -> io::Result<Vec<Name>> {
        self.journal.changes()
    }
    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
        let left = self
            .reads
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            });
        left.map_err(|_| io::Error::other("out of reach"))?;
        self.journal.records(change)
    }
    fn add(&self, _: Name, _: &[u8]) -> io::Result<()> {
        Err(io::Error::other("out of reach"))
    }
    fn erase(&self, change: Name) -> io::Result<()> {
        self.journal.erase(change)
    }
}

#[tokio::test]
async fn whether_a_change_can_be_reversed_is_said_without_the_journal_too() {
    let mounted = Why::InUse(Use::Mounted("/mnt".to_owned()));
    for (way, why, reversible) in [
        (Way::Finish, mounted, true),
        (Way::Reverse, Why::NotReversible, false),
    ] {
        let mut bench = Bench::new(60);
        assert_eq!(bench.make(make(2, 5, None)).await, DONE);
        let before = bench.image();
        let name = bench.cut_after(2, make(10, 40, None)).await;
        // The first half of the table has the part, and the second doesn't yet.
        write(&bench.disk, 59 * MIB, &before[59 * MIB as usize..]);
        bench.computer.part("sda", "sda2", 10 * MIB, "8:2");
        bench.computer.put(
            "proc/self/mountinfo",
            "1 1 8:2 / /mnt rw - ext4 /dev/sda2 rw\n",
        );
        // It is read as the change is gone on with, and once more before that is begun.
        bench.changer.attach(Some(Arc::new(Fading {
            journal: bench.journal.clone(),
            reads: AtomicUsize::new(2),
        })));
        let work = bench.changer.go_on(name, way).expect("goes on");
        // By now it has found that it can't go on, and looks for the journal.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        work.stop();
        let Outcome::CutOff(cut) = ended(&work).await else {
            panic!("it went on")
        };
        assert_eq!((cut.why, cut.reversible), (why, reversible));
    }
}

#[tokio::test]
async fn a_name_is_one_changes_only() {
    let mut bench = Bench::new(40);
    let name = Name::new();
    let target = bench.disk().await.target();
    let begin = |bench: &Bench, target: &crate::Target, change| {
        bench.changer.begin(name, target.clone(), change)
    };
    let work = begin(&bench, &target, make(2, 10, None)).expect("new");
    assert_eq!(ended(&work).await, DONE);
    let made = bench.image();
    // Asked for again it is the same, also where the disk was listed again since.
    let now = bench.disk().await.target();
    assert_ne!(now, target);
    for again in [&target, &now] {
        let work = begin(&bench, again, make(2, 10, None)).expect("the same");
        assert_eq!(ended(&work).await, DONE);
    }
    assert_eq!(
        begin(&bench, &now, make(20, 10, None)).map(drop),
        Err(Why::OtherChange)
    );
    // The journal knows it too, after the server started again.
    bench.restart();
    let work = begin(&bench, &now, Change::Delete { number: 1 }).expect("asked");
    assert_eq!(ended(&work).await, Outcome::NotDone(Why::OtherChange));
    let work = begin(&bench, &target, make(2, 10, None)).expect("the same");
    assert_eq!(ended(&work).await, DONE);
    assert!(bench.image() == made);
}

#[tokio::test]
async fn a_disk_image_of_which_nothing_is_right_is_wanted_as_a_whole() {
    let image = system(45);
    let bench = Bench::new(80);
    let whole = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let (name, work, sender) = bench.start(whole).await;
    feed(&sender, &image[..36 * MIB as usize]).await;
    sender.send(Fed::Gone).await.expect("taken");
    assert!(matches!(ended(&work).await, Outcome::CutOff(_)));
    // As where the first stretch wasn't read back as it was written.
    let nothing = <sha2::Sha256 as sha2::Digest>::digest([]).into();
    let record = crate::engine::Record::Safe(0, nothing).to_bytes();
    bench.journal.add(name, &record).expect("added");
    let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
    let mut wants = work.wants.subscribe();
    let there = wants
        .wait_for(Option::is_some)
        .await
        .expect("wanted")
        .clone();
    assert_eq!(there.expect("some").len(), 0);
    feed(&work.feed, &image).await;
    work.feed
        .send(Fed::All(image.len() as u64))
        .await
        .expect("taken");
    assert_eq!(ended(&work).await, DONE);
    assert!(bench.image()[..image.len()] == image);
}

/// An NTFS filesystem of `mib` on which a Windows is asleep.
fn sleeping_windows(mib: u64) -> Vec<u8> {
    let folder = tempfile::tempdir().expect("a folder");
    let [part, sleep] = ["part", "sleep"].map(|name| folder.path().join(name));
    fs::File::create(&part)
        .and_then(|part| part.set_len(mib * MIB))
        .expect("made");
    fs::write(&sleep, [&b"hibr"[..], &[7; 100_000]].concat()).expect("written");
    assert!(
        tool("mkntfs", &["-F", "-Q", "-q", text(&part)])
            .status
            .success()
    );
    let copy = ["-f", "-q", text(&part), text(&sleep), "hiberfil.sys"];
    assert!(tool("ntfscp", &copy).status.success());
    fs::read(&part).expect("read")
}

#[tokio::test]
async fn of_two_systems_that_are_asleep_neither_is_passed_over() {
    let windows = sleeping_windows(30);
    let mut linux = vec![0; MIB as usize];
    linux[4086..4096].copy_from_slice(b"S1SUSPEND\0");
    for (first, second) in [(&windows, &linux), (&linux, &windows)] {
        let bench = Bench::new(80);
        assert_eq!(bench.make(make(2, 30, None)).await, DONE);
        assert_eq!(bench.make(make(40, 30, None)).await, DONE);
        write(&bench.disk, 2 * MIB, first);
        write(&bench.disk, 40 * MIB, second);
        let before = bench.image();
        for number in [1, 2] {
            for change in [
                format(Some(number), None),
                Change::Delete { number },
                Change::Image {
                    number: Some(number),
                    length: None,
                    mark: Vec::new(),
                },
            ] {
                assert_eq!(bench.disk().await.allows(&change), Err(Why::Asleep));
                assert_eq!(bench.make(change).await, Outcome::NotDone(Why::Asleep));
            }
        }
        assert_eq!(
            bench.make(make(72, 5, None)).await,
            Outcome::NotDone(Why::Asleep)
        );
        assert!(bench.image() == before);
        // One after the other can be discarded, and then the disk is changed as any other.
        assert_eq!(bench.make(Change::Discard { number: 1 }).await, DONE);
        assert_eq!(
            bench.make(Change::Delete { number: 1 }).await,
            Outcome::NotDone(Why::Asleep)
        );
        assert_eq!(bench.make(Change::Discard { number: 2 }).await, DONE);
        assert_eq!(bench.make(Change::Delete { number: 1 }).await, DONE);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_that_answers_slowly_is_listed_and_its_changes_can_be_stopped() {
    let mut bench = Bench::new(80);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    write(&bench.disk, 2 * MIB, &sleeping_windows(30));
    let target = bench.disk().await.target();
    let slow = || Claims {
        linux: Linux::at(bench.computer.path()),
        claimed: Mutex::default(),
        is_taken: AtomicBool::new(false),
        panics: AtomicBool::new(false),
        says_nothing: AtomicBool::new(false),
        is_slow: AtomicBool::new(true),
        fails: AtomicBool::new(false),
        is_only_seen: AtomicBool::new(false),
        is_only_met: AtomicBool::new(false),
        looks: AtomicBool::new(false),
        looked: Mutex::new(None),
    };
    let server = crate::Server::of(slow());
    let listed = tokio::spawn(async move { super::listed(&server).await });
    let kept = bench.kept.path().to_owned();
    let changer = Changer::new(Arc::new(slow()), Arc::new(|_, _| None), 256 * MIB, kept);
    bench.changer = Arc::new(changer);
    bench.changer.attach(Some(bench.journal.clone()));
    let work = bench
        .changer
        .begin(Name::new(), target, Change::Delete { number: 1 });
    let work = work.expect("a new name");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    work.stop();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(3), ended(&work)).await;
    assert_eq!(
        ended.expect("it ends at once"),
        Outcome::NotDone(Why::Stopped)
    );
    // All is told but whether a Windows is asleep.
    let disks = listed.await.expect("joined").expect("listed");
    let holds = &disks[0].part(1).expect("there").holds;
    assert!(
        matches!(holds, Holds::Filesystem { kind, asleep: None, .. } if kind == "ntfs"),
        "{holds:?}"
    );
}

#[tokio::test]
async fn where_a_windows_can_be_asleep_nothing_beside_it_is_changed() {
    let mut bench = Bench::new(80);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    write(&bench.disk, 2 * MIB, &sleeping_windows(30));
    let claims = Claims {
        linux: Linux::at(bench.computer.path()),
        claimed: Mutex::default(),
        is_taken: AtomicBool::new(false),
        panics: AtomicBool::new(false),
        says_nothing: AtomicBool::new(false),
        is_slow: AtomicBool::new(false),
        fails: AtomicBool::new(true),
        is_only_seen: AtomicBool::new(false),
        is_only_met: AtomicBool::new(false),
        looks: AtomicBool::new(false),
        looked: Mutex::new(None),
    };
    let kept = bench.kept.path().to_owned();
    bench.changer = Arc::new(Changer::new(
        Arc::new(claims),
        Arc::new(|_, _| None),
        256 * MIB,
        kept,
    ));
    bench.changer.attach(Some(bench.journal.clone()));
    let before = bench.image();
    assert_eq!(
        bench.make(make(40, 10, None)).await,
        Outcome::NotDone(Why::Unsure)
    );
    assert!(bench.image() == before);
    // It can be erased itself, and with the whole disk.
    assert_eq!(bench.make(format(Some(1), None)).await, DONE);
    write(&bench.disk, 0, &before);
    assert_eq!(bench.make(format(None, None)).await, DONE);
}

#[tokio::test]
async fn a_format_that_holds_back_too_much_erases_nothing() {
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, Some(Format::Ext4))).await, DONE);
    let before = bench.image();
    let among = |bench: &mut Bench, most| {
        let (linux, kept) = (
            Arc::new(Linux::at(bench.computer.path())),
            bench.kept.path().to_owned(),
        );
        bench.changer = Arc::new(Changer::new(linux, Arc::new(|_, _| None), most, kept));
        bench.changer.attach(Some(bench.journal.clone()));
    };
    among(&mut bench, MIB - 1);
    let to_fat = || format(Some(1), Some(Format::Fat));
    assert_eq!(bench.make(to_fat()).await, Outcome::NotDone(Why::TooMuch));
    assert!(bench.image() == before);
    among(&mut bench, MIB);
    assert_eq!(bench.make(to_fat()).await, DONE);
}

#[tokio::test]
async fn a_change_of_another_version_is_not_passed_over() {
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    let name = bench
        .cut_after(2, format(Some(1), Some(Format::Ext4)))
        .await;
    let records = bench.journal.records(name).expect("read");
    // What was asked for has a number that this version doesn't know, or a record is of no kind that it knows.
    let mut other = records.clone();
    let asked = Change::Format {
        number: Some(1),
        format: Some(Format::Ext4),
        name: String::new(),
    }
    .to_bytes();
    let at = other[0]
        .windows(asked.len())
        .position(|bytes| bytes == asked)
        .expect("there");
    other[0][at + 4] = 4;
    let unread = [records.clone(), vec![vec![99]]].concat();
    // One that a later version begins in a way of its own.
    let later = vec![vec![99], records[1].clone()];
    let unknown = || Why::UnknownChange(name);
    let over = [
        other.clone(),
        vec![crate::engine::Record::Done(Vec::new()).to_bytes()],
    ]
    .concat();
    for kept in [other, unread, later] {
        bench.journal.erase(name).expect("erased");
        for record in &kept {
            bench.journal.add(name, record).expect("added");
        }
        let before = bench.image();
        assert_eq!(
            bench.changer.left_over().map(|left| left.len()),
            Err(unknown())
        );
        assert_eq!(bench.changer.outcome(name).map(|_| ()), Err(unknown()));
        // Asked for again, it isn't said to be not done, and nothing else is changed.
        let target = bench.disk().await.target();
        let again = bench
            .changer
            .begin(name, target, format(Some(1), Some(Format::Ext4)));
        assert_eq!(
            ended(&again.expect("asked")).await,
            Outcome::NotKnown(unknown())
        );
        assert_eq!(
            bench.make(make(35, 2, None)).await,
            Outcome::NotDone(unknown())
        );
        assert!(bench.image() == before);
    }
    // One that is over is in no one's way.
    bench.journal.erase(name).expect("erased");
    for record in &over {
        bench.journal.add(name, record).expect("added");
    }
    assert_eq!(bench.changer.left_over().expect("read").len(), 0);
    // And it isn't made again, as if there were none.
    let before = bench.image();
    let target = bench.disk().await.target();
    let again = bench
        .changer
        .begin(name, target, format(Some(1), Some(Format::Ext4)));
    assert_eq!(
        ended(&again.expect("asked")).await,
        Outcome::NotKnown(unknown())
    );
    assert!(bench.image() == before && bench.journal.records(name).expect("read") == over);
    // The person can give it up. A record that comes after that says nothing.
    bench.changer.forget(name).expect("forgotten");
    bench.journal.add(name, &records[1]).expect("added");
    assert_eq!(bench.changer.left_over().expect("read").len(), 0);
}

/// A journal that can't be read once, and then can.
struct Hiccup {
    journal: Arc<Cut>,
    is_over: AtomicBool,
}

impl Journal for Hiccup {
    fn changes(&self) -> io::Result<Vec<Name>> {
        self.journal.changes()
    }
    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
        if self.is_over.swap(true, Ordering::SeqCst) {
            self.journal.records(change)
        } else {
            Err(io::Error::other("out of reach"))
        }
    }
    fn add(&self, change: Name, record: &[u8]) -> io::Result<()> {
        self.journal.add(change, record)
    }
    fn erase(&self, change: Name) -> io::Result<()> {
        self.journal.erase(change)
    }
}

#[tokio::test]
async fn a_change_that_is_over_is_not_left_out_where_the_journal_fails_for_a_moment() {
    let mut bench = Bench::new(40);
    let (name, work, _feed) = bench.start(make(2, 10, None)).await;
    assert_eq!(ended(&work).await, DONE);
    bench.restart();
    bench.changer.attach(Some(Arc::new(Hiccup {
        journal: bench.journal.clone(),
        is_over: AtomicBool::new(false),
    })));
    assert!(matches!(bench.changer.left_over(), Err(Why::Journal(_))));
    let left = bench.changer.left_over().expect("read");
    assert_eq!((left.len(), left[0].0, &left[0].3), (1, name, &DONE));
}

#[tokio::test]
async fn what_looks_at_a_disk_for_a_moment_is_waited_out() {
    let mut bench = Bench::new(40);
    let claims = Arc::new(Claims {
        linux: Linux::at(bench.computer.path()),
        claimed: Mutex::default(),
        is_taken: AtomicBool::new(false),
        panics: AtomicBool::new(false),
        says_nothing: AtomicBool::new(false),
        is_slow: AtomicBool::new(false),
        fails: AtomicBool::new(false),
        is_only_seen: AtomicBool::new(false),
        is_only_met: AtomicBool::new(false),
        looks: AtomicBool::new(false),
        looked: Mutex::new(None),
    });
    let kept = bench.kept.path().to_owned();
    bench.changer = Arc::new(Changer::new(
        claims.clone(),
        Arc::new(|_, _| None),
        256 * MIB,
        kept,
    ));
    bench.changer.attach(Some(bench.journal.clone()));
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    let moment = std::time::Duration::from_millis(300);
    // As udev has a new part, or as it is where a change is gone on with.
    claims.is_taken.store(true, Ordering::SeqCst);
    let (_, work, _feed) = bench.start(format(Some(1), None)).await;
    tokio::time::sleep(moment).await;
    assert!(work.outcome.borrow().is_none());
    claims.is_taken.store(false, Ordering::SeqCst);
    assert_eq!(ended(&work).await, DONE);
    let name = bench
        .cut_in_the_last_step(Change::Delete { number: 1 })
        .await;
    let kept = bench.kept.path().to_owned();
    bench.changer = Arc::new(Changer::new(
        claims.clone(),
        Arc::new(|_, _| None),
        256 * MIB,
        kept,
    ));
    bench.changer.attach(Some(bench.journal.clone()));
    claims.is_taken.store(true, Ordering::SeqCst);
    bench.computer.part("sda", "sda1", 2 * MIB, "8:1");
    let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
    tokio::time::sleep(moment).await;
    assert!(work.outcome.borrow().is_none());
    claims.is_taken.store(false, Ordering::SeqCst);
    assert_eq!(ended(&work).await, DONE);
    // What stays is refused, and one that waits can be stopped.
    claims.is_taken.store(true, Ordering::SeqCst);
    let (_, work, _feed) = bench.start(format(None, None)).await;
    tokio::time::sleep(moment).await;
    work.stop();
    let stopped = tokio::time::timeout(moment, ended(&work)).await;
    assert_eq!(stopped, Ok(Outcome::NotDone(Why::Stopped)));
    let held = Outcome::NotDone(Why::InUse(Use::Held));
    assert_eq!(bench.make(format(None, None)).await, held);
}

#[tokio::test]
async fn a_disk_that_is_taken_is_refused_whenever_that_is_found() {
    let mut bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    let name = bench
        .cut_in_the_last_step(Change::Delete { number: 1 })
        .await;
    let claims = Arc::new(Claims {
        linux: Linux::at(bench.computer.path()),
        claimed: Mutex::default(),
        is_taken: AtomicBool::new(false),
        panics: AtomicBool::new(false),
        says_nothing: AtomicBool::new(false),
        is_slow: AtomicBool::new(false),
        fails: AtomicBool::new(false),
        is_only_seen: AtomicBool::new(true),
        is_only_met: AtomicBool::new(false),
        looks: AtomicBool::new(false),
        looked: Mutex::new(None),
    });
    let kept = bench.kept.path().to_owned();
    bench.changer = Arc::new(Changer::new(
        claims.clone(),
        Arc::new(|_, _| None),
        256 * MIB,
        kept,
    ));
    bench.changer.attach(Some(bench.journal.clone()));
    let before = bench.image();
    let held = Why::InUse(Use::Held);
    for only in [&claims.is_only_seen, &claims.is_only_met] {
        claims.is_only_seen.store(false, Ordering::SeqCst);
        only.store(true, Ordering::SeqCst);
        let work = bench.changer.go_on(name, Way::Finish).expect("goes on");
        let Outcome::CutOff(cut) = ended(&work).await else {
            panic!("it is still cut off")
        };
        assert_eq!(cut.why, held);
        assert!(bench.image() == before);
    }
}

#[tokio::test]
async fn to_wait_for_a_disk_does_not_have_the_system_look_at_it_again() {
    let mut bench = Bench::new(40);
    let claims = Arc::new(Claims {
        linux: Linux::at(bench.computer.path()),
        claimed: Mutex::default(),
        is_taken: AtomicBool::new(false),
        panics: AtomicBool::new(false),
        says_nothing: AtomicBool::new(false),
        is_slow: AtomicBool::new(false),
        fails: AtomicBool::new(false),
        is_only_seen: AtomicBool::new(false),
        is_only_met: AtomicBool::new(false),
        looks: AtomicBool::new(true),
        looked: Mutex::new(None),
    });
    let kept = bench.kept.path().to_owned();
    bench.changer = Arc::new(Changer::new(claims, Arc::new(|_, _| None), 256 * MIB, kept));
    bench.changer.attach(Some(bench.journal.clone()));
    assert_eq!(bench.make(make(2, 30, None)).await, DONE);
    // One change right after the other, each to the whole disk.
    assert_eq!(bench.make(format(None, None)).await, DONE);
    assert_eq!(bench.make(format(None, None)).await, DONE);
}

#[tokio::test]
async fn a_disk_that_is_slow_to_look_at_is_waited_for_as_well() {
    let bench = Bench::new(40);
    let (_, work, _feed) = bench.start(make(2, 10, None)).await;
    assert_eq!(ended(&work).await, DONE);
    let began = std::time::Instant::now();
    let tries = AtomicUsize::new(0);
    let went = bench.changer.unless_passing(&work, || {
        if tries.fetch_add(1, Ordering::SeqCst) > 0 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(2100));
        Err(Why::InUse(Use::Held))
    });
    assert_eq!((went, tries.into_inner()), (Ok(()), 2));
    // No one has it by then, so it isn't waited for any longer.
    assert!(began.elapsed() < std::time::Duration::from_millis(3500));
}

#[tokio::test]
async fn only_what_a_change_touches_is_waited_for() {
    let bench = Bench::new(40);
    assert_eq!(bench.make(make(2, 10, None)).await, DONE);
    assert_eq!(bench.make(make(12, 10, None)).await, DONE);
    let target = bench.disk().await.target();
    for (number, start) in [(1, 2 * MIB), (2, 12 * MIB)] {
        let name = format!("sda{number}");
        bench
            .computer
            .part("sda", &name, start, &format!("8:{number}"));
        let at = format!("sys/block/sda/{name}");
        bench
            .computer
            .put(&format!("{at}/partition"), format!("{number}\n"));
        bench
            .computer
            .put(&format!("{at}/size"), format!("{}\n", 10 * MIB / 512));
    }
    bench.computer.put("proc/77/comm", "dd\n");
    fs::create_dir_all(bench.computer.path().join("proc/77/fd")).expect("made");
    let open = bench.computer.path().join("proc/77/fd/3");
    let dd = Use::Open("dd".to_owned());
    let delete = |number| Change::Delete { number };
    // What dd has open, and whether that is in the way of deleting each part, of making one behind both and
    // one where each is, and of a change to the whole disk.
    for (device, waits) in [
        ("/dev/sda", [false, false, false, false, false, true]),
        ("/dev/sda1", [true, false, false, false, true, true]),
        ("/dev/sda2", [false, true, false, true, false, true]),
    ] {
        std::os::unix::fs::symlink(device, &open).expect("linked");
        let changes = [
            delete(1),
            delete(2),
            make(22, 5, None),
            make(12, 10, None),
            make(2, 10, None),
            format(None, None),
        ];
        let used = changes.map(|change| bench.changer.is_used(&target, &change, &dd));
        assert_eq!(used, waits, "{device}");
        let other = Use::Open("cat".to_owned());
        assert!(!bench.changer.is_used(&target, &format(None, None), &other));
        fs::remove_file(&open).expect("closed");
    }
}
