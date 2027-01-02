// SPDX-License-Identifier: BUSL-1.1
//! The files of a part, opened from another computer on a disk that is as it was after.
//!
//! The kernel mounts them, for which this has to be root. Without that, what comes before is tested.

use std::fs;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contracts_behaviors::testing::{lose, sides_as};
use contracts_portal::memory::Memory;

use super::MIB;
use super::made::{Computer, fill, run, tool, write};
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
    /// Someone has the part, though nothing shows it.
    is_taken: AtomicBool,
    /// Why the system opens nothing, if it doesn't.
    refuses: Mutex<Option<Why>>,
    /// Nothing is opened while someone else has this.
    turn: Mutex<()>,
}

/// A computer whose system opens no filesystem. What stands for one writes where its log would be written back, and has one file.
struct Opens {
    linux: Linux,
    asked: Arc<Asked>,
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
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
    fn open(&self, name: &str) -> io::Result<Box<dyn crate::bytes::Bytes>> {
        self.linux.open(name)
    }
    fn to_change(&self, name: &str) -> io::Result<Arc<dyn crate::engine::Device>> {
        self.linux.to_change(name)
    }
    fn claim(&self, name: &str, part: Option<u64>) -> io::Result<Box<dyn Send>> {
        if self.asked.is_taken.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        self.asked.claimed.lock().expect("unpoisoned").push(part);
        self.linux.claim(name, part)
    }
    fn has(&self, name: &str, folder: &Path) -> bool {
        self.linux.has(name, folder)
    }
    fn take_up(&self, name: &str) -> bool {
        self.linux.take_up(name)
    }
    fn mount(&self, file: &Path, kind: &str, with: &str, at: &Path) -> Result<Box<dyn Send>, Why> {
        let opened = (kind.to_owned(), with.to_owned());
        let _turn = self.asked.turn.lock().expect("unpoisoned");
        self.asked.opened.lock().expect("unpoisoned").push(opened);
        if let Some(why) = self.asked.refuses.lock().expect("unpoisoned").clone() {
            return Err(why);
        }
        let file = fs::File::options().write(true).open(file).expect("open");
        file.write_all_at(&[7; 65536], MIB).expect("held back");
        file.sync_all().expect("held back");
        let folder = Folder(at.parent().expect("a folder").to_owned());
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
    let server = Server::of(Opens {
        linux,
        asked: asked.clone(),
    });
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
    let (ext4, fat) = (of("ext4", ""), of("vfat", "utf8=1"));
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
    assert_ne!(served.make(makes(16 * MIB, 2 * MIB)).await, DONE);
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
    asked.is_taken.store(true, Ordering::SeqCst);
    let taken = Why::InUse(Use::Held);
    assert_eq!(refused(served.files(Some(1)).await), taken);
    asked.is_taken.store(false, Ordering::SeqCst);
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
    let opened = {
        let turn = asked.turn.lock().expect("unpoisoned");
        let client = served.client.clone();
        let opens = tokio::spawn(async move { client.files(&target, Some(1)).await });
        while asked.claimed.lock().expect("unpoisoned").is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // The system is about to open them.
        let server = served.server.clone();
        let close = std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().expect("a runtime");
            runtime.block_on(server.close());
        });
        close.join().expect("closed");
        drop(turn);
        opens
    };
    assert_eq!(refused(opened.await.expect("asked")), Why::Stopped);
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
        number: Some(3),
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
    served.files(Some(1)).await.expect("opened");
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
        ("ext2", 1080, &[0x53, 0xEF], ("ext4", "")),
        ("xfs", 0, b"XFSB", ("xfs", "nouuid")),
        ("btrfs", 65600, b"_BHRfS_M", ("btrfs", "subvolid=5")),
        ("iso9660", 32769, b"CD001", ("iso9660", "")),
    ];
    for (kind, at, mark, _) in marks {
        begin.fill(0);
        begin[at..][..mark.len()].copy_from_slice(mark);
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
    served.server.close().await;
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

/// A computer with a disk of these parts, as `sfdisk` reads them, and someone who looks at it from another.
async fn served(mib: u64, parts: &str) -> Served {
    let computer = Computer::new();
    let server = Server::at(computer.path());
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
