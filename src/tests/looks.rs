// SPDX-License-Identifier: BUSL-1.1
//! The files of a part, opened from another computer on a disk that is as it was after.
//!
//! The kernel mounts them, for which this has to be root. Without that, what comes before is tested.

use std::fs;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contracts_behaviors::testing::{lose, sides_as};
use contracts_portal::memory::Memory;

use super::MIB;
use super::made::{Computer, fill, run, tool, write};
use crate::bytes::Bytes;
use crate::linux::Linux;
use crate::server::Computer as System;
use crate::{
    Change, Client, Disk, Files, FolderJournal, Name, NotAnswered, Outcome, Said, Server, Use, Why,
    disks,
};

/// What a computer was asked for, and how it answers.
#[derive(Default)]
struct Asked {
    /// Which filesystems were opened, and how.
    opened: Mutex<Vec<(String, String)>>,
    claimed: Mutex<Vec<Option<u64>>>,
    /// What someone has for himself now.
    taken: Arc<Mutex<Vec<Option<u64>>>>,
    /// How many milliseconds the system takes to close files.
    slow: AtomicU64,
    /// The first part can't be read.
    fails: AtomicBool,
    /// Why the system opens nothing, if it doesn't.
    refuses: Mutex<Option<Why>>,
    /// A program that reads on once the files are closed.
    reader: Mutex<Option<fs::File>>,
    /// Nothing is opened while someone else has this.
    turn: tokio::sync::Mutex<()>,
}

/// A computer whose system opens no filesystem. What stands for one writes where its log would be written back, and has one file.
struct Opens {
    linux: Linux,
    asked: Arc<Asked>,
}

/// A part that is someone's for as long as this is held.
struct Claimed(Arc<Mutex<Vec<Option<u64>>>>, Option<u64>);

impl Drop for Claimed {
    fn drop(&mut self) {
        let mut taken = self.0.lock().expect("unpoisoned");
        taken.retain(|part| *part != self.1);
    }
}

/// A disk whose first part can't be read.
struct Failing(Box<dyn Bytes>);

impl Bytes for Failing {
    fn length(&self) -> u64 {
        self.0.length()
    }
    fn read_at(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        if at < 17 * MIB && at + into.len() as u64 > MIB {
            return Err(io::Error::other("a bad sector"));
        }
        self.0.read_at(into, at)
    }
}

/// Files that are open, and the part that they are of.
struct Folder(PathBuf, Arc<Asked>);

impl Drop for Folder {
    fn drop(&mut self) {
        let taken = self.1.taken.lock().expect("unpoisoned").len();
        assert_ne!(taken, 0, "someone else could have had the part");
        std::thread::sleep(Duration::from_millis(self.1.slow.load(Ordering::SeqCst)));
        fs::remove_dir_all(&self.0).expect("removed");
    }
}

impl System for Opens {
    fn disks(&self) -> Result<Vec<crate::server::Known>, String> {
        self.linux.disks()
    }
    fn is_held(&self, name: &str) -> bool {
        self.linux.is_held(name)
    }
    fn open(&self, name: &str) -> io::Result<Box<dyn Bytes>> {
        let disk = self.linux.open(name)?;
        Ok(if self.asked.fails.load(Ordering::SeqCst) {
            Box::new(Failing(disk))
        } else {
            disk
        })
    }
    fn to_change(&self, name: &str) -> io::Result<Arc<dyn crate::engine::Device>> {
        self.linux.to_change(name)
    }
    fn claim(&self, name: &str, part: Option<u64>) -> io::Result<Box<dyn Send>> {
        let mut taken = self.asked.taken.lock().expect("unpoisoned");
        if taken.contains(&part) {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        taken.push(part);
        drop(self.linux.claim(name, part)?);
        self.asked.claimed.lock().expect("unpoisoned").push(part);
        Ok(Box::new(Claimed(self.asked.taken.clone(), part)))
    }
    fn has(&self, name: &str, folder: &Path) -> bool {
        self.linux.has(name, folder)
    }
    fn take_up(&self, name: &str) -> bool {
        self.linux.take_up(name)
    }
    fn mount(&self, file: &Path, kind: &str, with: &str, at: &Path) -> Result<Box<dyn Send>, Why> {
        let opened = (kind.to_owned(), with.to_owned());
        let _turn = self.asked.turn.blocking_lock();
        self.asked.opened.lock().expect("unpoisoned").push(opened);
        if let Some(why) = self.asked.refuses.lock().expect("unpoisoned").clone() {
            return Err(why);
        }
        let reader = fs::File::open(file).expect("open");
        *self.asked.reader.lock().expect("unpoisoned") = Some(reader);
        let file = fs::File::options().write(true).open(file).expect("open");
        file.write_all_at(&[7; 65536], MIB).expect("held back");
        file.sync_all().expect("held back");
        let folder = Folder(
            at.parent().expect("a folder").to_owned(),
            self.asked.clone(),
        );
        fs::create_dir_all(at).expect("made");
        fs::write(at.join("a file"), "here").expect("written");
        Ok(Box::new(folder))
    }
}

/// Three parts: a filesystem, one of another kind, and an empty one.
const PARTS: &str = "label: gpt\nstart=2048, size=16MiB\nsize=40MiB\nsize=4MiB\n";

async fn made_up() -> (Served, Arc<Asked>) {
    let asked = Arc::<Asked>::default();
    let computer = Computer::new();
    let linux = Linux::at(computer.path());
    let opens = Opens {
        linux,
        asked: asked.clone(),
    };
    let server = server(&computer, opens);
    let served = of(computer, server, 64, PARTS).await;
    fill(&served.disk, MIB, 16, "mkfs.ext4", &["-q", "-F"]);
    fill(&served.disk, 17 * MIB, 40, "mkfs.fat", &[]);
    (served, asked)
}

/// Waits until a folder is gone, which is a moment after no one wants it.
async fn gone(folder: &str) {
    while Path::new(folder).exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn refused(went: Result<Files<Memory>, NotAnswered>) -> Why {
    match went {
        Err(NotAnswered::Refused(why)) => why,
        Err(other) => panic!("{other}"),
        Ok(files) => panic!("opened at {}", files.folder()),
    }
}

#[tokio::test]
async fn files_are_open_for_as_long_as_they_are_wanted_and_the_disk_stays_as_it_was() {
    let (served, asked) = made_up().await;
    let before = fs::read(&served.disk).expect("read");
    let files = served.files(Some(1)).await.expect("opened");
    let file = Path::new(files.folder()).join("a file");
    assert_eq!(fs::read_to_string(file).expect("read"), "here");
    // Another part's wait until these are closed.
    let mut others = Box::pin(served.files(Some(2)));
    let soon = tokio::time::timeout(Duration::from_millis(300), &mut others);
    assert!(soon.await.is_err());
    let folder = files.folder().to_owned();
    drop(files);
    let others = others.await.expect("opened");
    gone(&folder).await;
    let of = |kind: &str, with: &str| (kind.to_owned(), with.to_owned());
    let (ext4, fat) = (of("ext4", "errors=continue"), of("vfat", "utf8=1"));
    assert_eq!(*asked.opened.lock().expect("unpoisoned"), [ext4, fat]);
    // The session is over, and no one can say that they aren't wanted.
    lose(&served.session);
    gone(others.folder()).await;
    assert!(
        fs::read(&served.disk).expect("read") == before,
        "the disk changed"
    );
}

#[tokio::test]
async fn a_part_whose_files_are_open_is_not_changed_and_another_is() {
    let (served, _) = made_up().await;
    let journal = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
    let journal = FolderJournal::at(journal.path().join("journal")).expect("a journal");
    served.server.attach(journal);
    let files = served.files(Some(1)).await.expect("opened");
    let held = || Outcome::NotDone(Why::InUse(Use::Held));
    let erases = Change::Format {
        number: None,
        format: None,
        name: String::new(),
    };
    assert_eq!(served.make(Change::Delete { number: 1 }).await, held());
    assert_eq!(served.make(erases).await, held());
    // The parts beside each other share no byte.
    let done = served.make(Change::Delete { number: 2 }).await;
    assert!(matches!(done, Outcome::Done { .. }), "{done:?}");
    let makes = |start, length| Change::Make {
        start,
        length,
        format: None,
        name: String::new(),
    };
    assert_eq!(served.make(makes(17 * MIB, 40 * MIB)).await, DONE);
    let folder = files.folder().to_owned();
    drop(files);
    gone(&folder).await;
    let done = served.make(Change::Delete { number: 1 }).await;
    assert!(matches!(done, Outcome::Done { .. }), "{done:?}");
}

#[tokio::test]
async fn what_has_no_files_to_open_says_so() {
    let (served, asked) = made_up().await;
    assert_eq!(refused(served.files(Some(3)).await), Why::NoFiles);
    assert_eq!(refused(served.files(Some(4)).await), Why::NoPart);
    assert_eq!(refused(served.files(Some(0)).await), Why::NoPart);
    // The disk has parts, and no files of its own.
    assert_eq!(refused(served.files(None).await), Why::NoPart);
    let as_it_was = served.listed().await.target();
    fill(&served.disk, 17 * MIB, 40, "mkfs.ext4", &["-q", "-F"]);
    let changed = served.client.files(&as_it_was, Some(1)).await;
    assert_eq!(refused(changed), Why::Changed);
    assert!(asked.opened.lock().expect("unpoisoned").is_empty());

    let why = Why::Missing("way to read ext4".to_owned());
    *asked.refuses.lock().expect("unpoisoned") = Some(why.clone());
    assert_eq!(refused(served.files(Some(1)).await), why);
    asked.taken.lock().expect("unpoisoned").push(Some(MIB));
    let taken = Why::InUse(Use::Held);
    assert_eq!(refused(served.files(Some(1)).await), taken);
    asked.taken.lock().expect("unpoisoned").clear();
    let claimed = asked.claimed.lock().expect("unpoisoned").clone();
    assert_eq!(claimed, [Some(MIB)], "the part alone");
    let note = [&crate::engine::NOTE[..], &[7; 16]].concat();
    write(&served.disk, 57 * MIB, &note);
    assert_eq!(refused(served.files(Some(3)).await), Why::Busy);
    // Nothing is left of any of that.
    *asked.refuses.lock().expect("unpoisoned") = None;
    served.files(Some(1)).await.expect("opened");
}

#[tokio::test]
async fn a_disk_that_is_one_filesystem_has_files_of_its_own() {
    let (served, asked) = made_up().await;
    fill(&served.disk, 0, 64, "mkfs.ext4", &["-q", "-F"]);
    let files = served.files(None).await.expect("opened");
    assert_eq!(*asked.claimed.lock().expect("unpoisoned"), [None]);
    assert!(Path::new(files.folder()).join("a file").exists());
}

#[tokio::test]
async fn a_part_can_be_changed_up_to_where_one_whose_files_are_open_begins() {
    let (served, _) = made_up().await;
    let journal = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
    served
        .server
        .attach(FolderJournal::at(journal.path()).expect("a journal"));
    let _files = served.files(Some(2)).await.expect("opened");
    assert_eq!(served.make(Change::Delete { number: 1 }).await, DONE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_that_comes_as_files_are_opened_leaves_none_open() {
    let (served, asked) = made_up().await;
    let target = served.listed().await.target();
    asked.slow.store(300, Ordering::SeqCst);
    let (opens, close) = {
        let turn = asked.turn.lock().await;
        let client = served.client.clone();
        let opens = tokio::spawn(async move { client.files(&target, Some(1)).await });
        while asked.claimed.lock().expect("unpoisoned").is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // The system is about to open them.
        let server = served.server.clone();
        let close = tokio::spawn(async move { server.close().await });
        std::thread::sleep(Duration::from_millis(100));
        drop(turn);
        (opens, close)
    };
    close.await.expect("closed");
    assert!(asked.taken.lock().expect("unpoisoned").is_empty());
    // They were open for a moment, or not at all.
    if let Ok(mut files) = opens.await.expect("asked") {
        assert!(!Path::new(files.folder()).exists());
        files.closed().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_were_just_let_go_of_are_waited_for() {
    let (served, asked) = made_up().await;
    asked.slow.store(300, Ordering::SeqCst);
    let target = served.listed().await.target();
    let open = async || served.client.files(&target, Some(1)).await;
    drop(open().await.expect("opened"));
    // The system is still at it, and no one else has the part.
    let files = open().await.expect("opened again");
    let folder = files.folder().to_owned();
    drop(files);
    served.server.close().await;
    assert!(!Path::new(&folder).exists(), "the computer restarts");
    assert!(asked.taken.lock().expect("unpoisoned").is_empty());
}

#[tokio::test]
async fn a_filesystem_that_is_on_other_disks_too_is_not_opened() {
    let (served, asked) = made_up().await;
    // A log that is elsewhere: the ext4 has one, and no file for it.
    write(&served.disk, MIB + 1024 + 224, &[0; 4]);
    assert_eq!(refused(served.files(Some(1)).await), Why::Spread);
    let mut btrfs = vec![0; 2 * MIB as usize];
    btrfs[65600..][..8].copy_from_slice(b"_BHRfS_M");
    btrfs[65536 + 136] = 2;
    write(&served.disk, MIB, &btrfs);
    assert_eq!(refused(served.files(Some(1)).await), Why::Spread);
    assert!(asked.opened.lock().expect("unpoisoned").is_empty());
    // One that has no log has none elsewhere.
    fill(&served.disk, MIB, 16, "mkfs.ext2", &["-q", "-F"]);
    let files = served.files(Some(1)).await.expect("opened");
    assert!(files.is_current());
}

#[tokio::test]
async fn an_ntfs_says_whether_its_log_was_applied() {
    let (served, asked) = made_up().await;
    fill(&served.disk, 17 * MIB, 40, "mkntfs", &["-q", "-F", "-f"]);
    // What a Btrfs of several disks left there, as a quick format does, says nothing of it.
    write(&served.disk, 17 * MIB + 65600, b"_BHRfS_M");
    assert!(served.files(Some(2)).await.expect("opened").is_current());
    // A log that is unused is all ones, and one that isn't a log can't be applied.
    let disk = fs::read(&served.disk).expect("read");
    let unused = [0xFF; MIB as usize];
    let log = disk.windows(unused.len()).position(|bytes| bytes == unused);
    let log = log.expect("a log") as u64;
    write(&served.disk, log, &[0x41; 65536]);
    let broken = fs::read(&served.disk).expect("read");
    let files = served.files(Some(2)).await.expect("opened");
    assert!(!files.is_current());
    // The system opens none with such a log, so it is given one that is empty, and the disk keeps what it has.
    let reader = asked.reader.lock().expect("unpoisoned").take();
    let mut given = vec![0; 65536];
    let reader = reader.expect("open");
    reader
        .read_exact_at(&mut given, log - 17 * MIB)
        .expect("read");
    assert!(given == unused[..65536]);
    assert!(fs::read(&served.disk).expect("read") == broken);
}

#[tokio::test]
async fn files_that_can_not_be_closed_keep_no_computer_from_restarting() {
    let (served, asked) = made_up().await;
    let target = served.listed().await.target();
    let client = served.client.clone();
    let turn = asked.turn.lock().await;
    let opens = tokio::spawn(async move { client.files(&target, Some(1)).await });
    while asked.claimed.lock().expect("unpoisoned").is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The system opens them for as long as `turn` is held.
    tokio::time::pause();
    let mut close = std::pin::pin!(served.server.close());
    for _ in 0..2 {
        let soon =
            std::future::poll_fn(|context| std::task::Poll::Ready(close.as_mut().poll(context)));
        assert!(soon.await.is_pending());
        tokio::time::advance(Duration::from_secs(6)).await;
    }
    close.await;
    drop(turn);
    tokio::time::resume();
    drop(opens.await.expect("asked"));
}

#[tokio::test]
async fn a_part_that_can_not_be_read_is_not_said_to_be_empty() {
    let (served, asked) = made_up().await;
    asked.fails.store(true, Ordering::SeqCst);
    let Why::Disk { said, .. } = refused(served.files(Some(1)).await) else {
        panic!("it was the disk");
    };
    assert!(said.contains("a bad sector"), "{said}");
}

#[tokio::test]
async fn a_disk_that_is_being_changed_has_no_files_to_open() {
    let (served, _) = made_up().await;
    let journal = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
    served
        .server
        .attach(FolderJournal::at(journal.path()).expect("a journal"));
    let target = served.listed().await.target();
    let image = Change::Image {
        number: Some(1),
        length: None,
        mark: Vec::new(),
    };
    let name = Name::new();
    let changing = served.client.make(name, &target, &image).await;
    let mut changing = changing.expect("asked");
    assert_eq!(changing.next().await, Ok(Said::Wants));
    let now = served.files(Some(1)).await;
    assert_eq!(refused(now), Why::Busy);
    served.client.stop(name).await.expect("asked");
    changing.outcome().await.expect("an outcome");
    served.client.forget(name).await.expect("forgotten");
    served.files(Some(2)).await.expect("opened");
}

#[tokio::test]
async fn one_of_two_disks_that_look_the_same_has_no_files_to_open() {
    let (served, _) = made_up().await;
    let target = served.listed().await.target();
    served.computer.disk("sdb", 64, "ata2/x");
    let went = served.client.files(&target, Some(1)).await;
    assert_eq!(refused(went), Why::Twins);
}

/// A filesystem, where it has its mark, and how it is asked for.
type Mark = (
    &'static str,
    usize,
    &'static [u8],
    (&'static str, &'static str),
);

#[tokio::test]
async fn each_filesystem_is_asked_for_as_the_system_knows_it() {
    let (served, asked) = made_up().await;
    let mut begin = vec![0; 2 * MIB as usize];
    let marks: [Mark; 6] = [
        ("ntfs", 3, b"NTFS    ", ("ntfs3", "iocharset=utf8")),
        ("exfat", 3, b"EXFAT   ", ("exfat", "iocharset=utf8")),
        ("ext2", 1080, &[0x53, 0xEF], ("ext4", "errors=continue")),
        ("xfs", 0, b"XFSB", ("xfs", "nouuid")),
        ("btrfs", 65600, b"_BHRfS_M", ("btrfs", "subvolid=5")),
        ("iso9660", 32769, b"CD001", ("iso9660", "iocharset=utf8")),
    ];
    for (kind, at, mark, _) in marks {
        begin.fill(0);
        begin[at..][..mark.len()].copy_from_slice(mark);
        if kind == "btrfs" {
            // It is on one disk.
            begin[65536 + 136] = 1;
        }
        write(&served.disk, MIB, &begin);
        let files = served.files(Some(1)).await;
        files.unwrap_or_else(|why| panic!("{kind}: {why}"));
    }
    let wanted = marks.map(|(.., (kind, with))| (kind.to_owned(), with.to_owned()));
    assert_eq!(*asked.opened.lock().expect("unpoisoned"), wanted);
}

#[tokio::test]
async fn what_is_mounted_is_not_opened() {
    let (served, _) = made_up().await;
    let computer = &served.computer;
    computer.part("sda", "sda1", MIB, "8:1");
    computer.put("proc/self/mounts", "/dev/sda1 /mnt ext4 rw 0 0\n");
    computer.put(
        "proc/self/mountinfo",
        "30 1 8:1 / /mnt rw - ext4 /dev/sda1 rw\n",
    );
    let mounted = Why::InUse(Use::Mounted("/mnt".to_owned()));
    assert_eq!(refused(served.files(Some(1)).await), mounted);
}

#[tokio::test]
async fn a_restart_closes_the_files_and_opens_no_more() {
    let (served, _) = made_up().await;
    let mut files = served.files(Some(1)).await.expect("opened");
    let close = tokio::time::timeout(Duration::from_secs(5), served.server.close());
    close.await.expect("it waits for no reader");
    assert!(!Path::new(files.folder()).exists(), "the computer restarts");
    files.closed().await;
    assert_eq!(refused(served.files(Some(1)).await), Why::Stopped);
    // It didn't restart after all.
    served.server.open();
    served.files(Some(1)).await.expect("opened");
}

const DONE: Outcome = Outcome::Done {
    windows_checks: false,
    restart: false,
};

struct Served {
    computer: Computer,
    disk: PathBuf,
    server: Server,
    client: Client<Memory>,
    session: Memory,
    _sides: Box<dyn std::any::Any>,
}

/// The server of a computer, which keeps its files in that one's folder.
fn server(computer: &Computer, system: impl System) -> Server {
    let protects = Arc::new(|_: &Disk, _: Option<&crate::Part>| None);
    let among = computer.path().to_owned();
    Server::with(Arc::new(system), protects, 64 * MIB, among)
}

/// A computer with a disk of these parts, as `sfdisk` reads them, and someone who looks at it from another.
async fn served(mib: u64, parts: &str) -> Served {
    let computer = Computer::new();
    let linux = Linux::at(computer.path());
    let server = server(&computer, linux);
    of(computer, server, mib, parts).await
}

async fn of(computer: Computer, server: Server, mib: u64, parts: &str) -> Served {
    let disk = computer.disk("sda", mib, "ata1/x");
    if !parts.is_empty() {
        run("sfdisk", &["-q", disk.to_str().expect("a path")], parts);
    }
    let sides = sides_as(&disks::contract(), disks::client::SIDE).await;
    let (client, serving, session) = sides.expect("both sides");
    let client = Client::<Memory>::bindings(None)
        .run(client)
        .expect("the client");
    let serving = server.bindings().run(serving).expect("the server");
    Served {
        computer,
        disk,
        server,
        client: Client::new(client.kinds()),
        session,
        _sides: Box::new((client, serving)),
    }
}

impl Served {
    async fn listed(&self) -> Disk {
        let listing = self.client.list().await.expect("asked");
        listing.whole().await.expect("listed").remove(0)
    }

    async fn files(&self, number: Option<u64>) -> Result<Files<Memory>, NotAnswered> {
        let target = self.listed().await.target();
        self.client.files(&target, number).await
    }

    async fn make(&self, change: Change) -> Outcome {
        let target = self.listed().await.target();
        let changing = self.client.make(Name::new(), &target, &change).await;
        let mut changing = changing.expect("asked");
        changing.outcome().await.expect("an outcome")
    }

    /// Has a part, which starts here, hold what this file does.
    fn put(&self, from: &Path, at: u64) {
        let (from, to) = (from.display(), self.disk.display());
        let (from, to, at) = (
            format!("if={from}"),
            format!("of={to}"),
            format!("seek={at}"),
        );
        run("dd", &[&from, &to, "bs=1M", &at, "conv=notrunc,sparse"], "");
    }
}

/// A filesystem as its computer leaves it when it loses its power: its log has what the rest of it is yet to have.
fn crashed(kind: &str, makes: &[&str], mib: u64) -> Option<(tempfile::TempDir, PathBuf)> {
    let folder = tempfile::tempdir().expect("a folder");
    let (image, left, at) = (
        folder.path().join("image"),
        folder.path().join("left"),
        folder.path().join("at"),
    );
    fs::File::create(&image)
        .expect("made")
        .set_len(mib * MIB)
        .expect("made");
    fs::create_dir(&at).expect("made");
    let text = |path: &Path| path.to_str().expect("a path").to_owned();
    let (image, at) = (text(&image), text(&at));
    let made = tool(makes[0], &[&makes[1..], &[&image]].concat());
    assert!(made.status.success(), "{made:?}");
    let mounted = tool("mount", &["-t", kind, "-o", "loop", &image, &at]);
    if !mounted.status.success() {
        return None;
    }
    let of = |name: &str| Path::new(&at).join(name);
    fs::write(of("early"), "early").expect("written");
    run("sync", &["-f", &at], "");
    // What was saved for certain is in the log alone.
    let save = |name: &str, text: &str| {
        let file = fs::File::options().append(true).create(true).open(of(name));
        let mut file = file.expect("open");
        std::io::Write::write_all(&mut file, text.as_bytes()).expect("written");
        file.sync_all().expect("in the log");
    };
    for n in 0..40 {
        save(&format!("late{n}"), &format!("late {n}"));
    }
    save("early", " and late");
    fs::copy(&image, &left).expect("left so");
    run("umount", &[&at], "");
    Some((folder, left))
}

fn names(folder: &str) -> Vec<String> {
    let names = fs::read_dir(folder).expect("open");
    let names = names.map(|file| {
        file.expect("read")
            .file_name()
            .into_string()
            .expect("a name")
    });
    names.filter(|name| name != "lost+found").collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "it needs root, to mount"]
async fn a_part_whose_computer_lost_its_power_is_opened_whole_and_stays_as_it_was() {
    for (kind, makes, mib) in [
        ("ext4", &["mkfs.ext4", "-q", "-F"][..], 64),
        ("xfs", &["mkfs.xfs", "-q"][..], 320),
        ("btrfs", &["mkfs.btrfs", "-q"][..], 160),
    ] {
        let Some((_folder, left)) = crashed(kind, makes, mib) else {
            panic!("this kernel has no {kind}");
        };
        let parts = format!("label: gpt\nstart=2048, size={mib}MiB\nsize=4MiB\n");
        let served = served(mib + 8, &parts).await;
        served.put(&left, 1);
        let before = fs::read(&served.disk).expect("read");
        let files = served.files(Some(1)).await.expect("opened");
        assert_eq!(names(files.folder()).len(), 41, "{kind}");
        let of = |name: &str| Path::new(files.folder()).join(name);
        assert_eq!(
            fs::read_to_string(of("early")).expect("read"),
            "early and late"
        );
        assert_eq!(fs::read_to_string(of("late39")).expect("read"), "late 39");
        // No one can write there, and what is there isn't run.
        fs::write(of("new"), "").expect_err("to be read alone");

        // That part is for its files alone, and another can be changed.
        let target = served.listed().await.target();
        let journal = tempfile::tempdir_in("/var/tmp").expect("a folder");
        served
            .server
            .attach(FolderJournal::at(journal.path()).expect("a journal"));
        let deletes = async |number| {
            let name = Name::new();
            let change = crate::Change::Delete { number };
            let mut changing = served
                .client
                .make(name, &target, &change)
                .await
                .expect("asked");
            changing.outcome().await.expect("an outcome")
        };
        let refused = deletes(1).await;
        assert_eq!(refused, Outcome::NotDone(Why::InUse(Use::Held)), "{kind}");
        // Opened again, it is as it was the first time.
        drop(files);
        let files = served.files(Some(1)).await.expect("opened again");
        assert_eq!(names(files.folder()).len(), 41, "{kind}");
        let folder = files.folder().to_owned();
        drop(files);
        while Path::new(&folder).exists() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            fs::read(&served.disk).expect("read") == before,
            "{kind}: the disk changed"
        );
        let done = deletes(1).await;
        assert!(matches!(done, Outcome::Done { .. }), "{kind}: {done:?}");
    }
}

/// As where a copy is under way when the person lets go, or the computer is to restart.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "it needs root, to mount"]
async fn a_part_is_let_go_of_though_a_program_still_reads_a_file_there() {
    let served = served(64, "label: gpt\nstart=2048, size=40MiB\n").await;
    fill(
        &served.disk,
        MIB,
        40,
        "mkfs.ext4",
        &["-q", "-F", "-d", "src"],
    );
    let journal = tempfile::tempdir_in("/var/tmp").expect("a folder");
    served
        .server
        .attach(FolderJournal::at(journal.path()).expect("a journal"));
    let files = served.files(Some(1)).await.expect("opened");
    let folder = files.folder().to_owned();
    let open = fs::File::open(Path::new(&folder).join("lib.rs")).expect("open");
    tokio::time::timeout(Duration::from_secs(5), served.server.close())
        .await
        .expect("closed");
    assert!(!Path::new(&folder).exists());
    served.server.open();
    let done = served.make(Change::Delete { number: 1 }).await;
    assert!(matches!(done, Outcome::Done { .. }), "{done:?}");
    // That program gets an error, and nothing that isn't the file's.
    let mut read = vec![0; 64];
    let text = fs::read("src/lib.rs").expect("read");
    assert!(open.read_exact_at(&mut read, 0).is_err() || read == text[..64]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "it needs root, to mount"]
async fn what_a_disk_says_leads_to_nothing_else_on_the_server() {
    let served = served(300, "label: gpt\nstart=2048, size=40MiB\nsize=160MiB\n").await;
    let made = tempfile::tempdir().expect("a folder");
    let files = made.path().join("files");
    fs::create_dir(&files).expect("made");
    std::os::unix::fs::symlink("/etc/passwd", files.join("link")).expect("made");
    let from = files.to_str().expect("a path");
    let makes = ["-q", "-F", "-e", "panic", "-d", from];
    fill(&served.disk, MIB, 40, "mkfs.ext4", &makes);
    let files = served.files(Some(1)).await.expect("opened");
    let link = Path::new(files.folder()).join("link");
    assert_eq!(
        fs::read_link(&link).expect("a link"),
        Path::new("/etc/passwd")
    );
    fs::read(&link).expect_err("it isn't followed");
    let options = fs::read_dir("/proc/fs/ext4").expect("there").map(|disk| {
        let options = disk.expect("read").path().join("options");
        fs::read_to_string(options).unwrap_or_default()
    });
    assert!(
        options
            .into_iter()
            .all(|options| !options.contains("errors=panic"))
    );
    drop(files);

    // A Btrfs that is on this disk and on another.
    let disks = ["one", "other"].map(|name| {
        let disk = made.path().join(name);
        fs::File::create(&disk)
            .expect("made")
            .set_len(160 * MIB)
            .expect("made");
        disk
    });
    let paths = disks.each_ref().map(|disk| disk.to_str().expect("a path"));
    run(
        "mkfs.btrfs",
        &["-q", "-d", "raid0", "-m", "raid0", paths[0], paths[1]],
        "",
    );
    served.put(&disks[0], 41);
    assert_eq!(refused(served.files(Some(2)).await), Why::Spread);
}
