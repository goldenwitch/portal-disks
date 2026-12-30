// SPDX-License-Identifier: BUSL-1.1
//! Changes from one computer to another, over a session in memory.

use std::fs;
use std::path::PathBuf;

use contracts_behaviors::testing::{lose, sides_as};
use contracts_portal::memory::Memory;

use super::MIB;
use super::made::{Computer, parts, text, tool};
use crate::linux::Linux;
use crate::{
    Change, Client, ClientJournal, Disk, FolderJournal, Format, Is, Journal as _, Name,
    NotAnswered, Outcome, Said, Server, Why, disks,
};

const DONE: Outcome = Outcome::Done {
    windows_checks: false,
    restart: false,
};

/// A server with one disk, and a client that keeps the journal.
struct Pair {
    computer: Computer,
    disk: PathBuf,
    kept: tempfile::TempDir,
    server: Server,
}

/// One session between the two.
struct Joined {
    client: Client<Memory>,
    session: Memory,
    _client: disks::client::Running<Memory, (), (), Images>,
    _serving: disks::server::Running<Memory, (), std::sync::Arc<[u8]>>,
}

type Images = std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<disks::image::Sending>>>;

impl Pair {
    fn new(mib: u64) -> Self {
        let computer = Computer::new();
        let disk = computer.disk("sda", mib, "ata1/x");
        computer.put("sys/block/sda/serial", "S1");
        let kept = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
        let server = Server::of(Linux::at(computer.path()));
        Self {
            computer,
            disk,
            kept,
            server,
        }
    }

    async fn join(&self) -> Joined {
        let sides = sides_as(&disks::contract(), disks::client::SIDE).await;
        let (client, serving, session) = sides.expect("both sides");
        let journal = FolderJournal::at(self.kept.path().join("journal")).expect("a journal");
        let journal = std::sync::Arc::new(journal);
        let client = Client::<Memory>::bindings(Some(journal))
            .run(client)
            .expect("the client");
        let serving = self.server.bindings().run(serving).expect("the server");
        self.server.attach(ClientJournal::new(serving.kinds()));
        Joined {
            client: Client::new(client.kinds()),
            session,
            _client: client,
            _serving: serving,
        }
    }

    fn image(&self) -> Vec<u8> {
        fs::read(&self.disk).expect("read")
    }
}

impl Joined {
    async fn disk(&self) -> Disk {
        self.client
            .list()
            .await
            .expect("asked")
            .whole()
            .await
            .expect("listed")
            .remove(0)
    }

    async fn make(&self, change: Change) -> Outcome {
        let name = Name::new();
        let target = self.disk().await.target();
        let mut changing = self
            .client
            .make(name, &target, &change)
            .await
            .expect("asked");
        assert_eq!(changing.name(), name);
        let outcome = changing.outcome().await.expect("an outcome");
        self.client.forget(name).await.expect("forgotten");
        outcome
    }
}

fn make(start: u64, length: u64, format: Option<Format>) -> Change {
    Change::Make {
        start: start * MIB,
        length: length * MIB,
        format,
        name: "New".to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_is_divided_from_another_computer() {
    let pair = Pair::new(100);
    let joined = pair.join().await;
    assert_eq!(joined.make(make(1, 60, Some(Format::Ext4))).await, DONE);
    let target = joined.disk().await.target();
    let (least, most) = joined.client.range(&target, 1).await.expect("a range");
    assert!(least < 30 * MIB && most == 98 * MIB, "{least} {most}");
    assert_eq!(
        joined.client.range(&target, 2).await,
        Err(NotAnswered::Refused(Why::NoPart))
    );
    assert_eq!(
        joined
            .make(Change::Resize {
                number: 1,
                length: 30 * MIB
            })
            .await,
        DONE
    );
    assert_eq!(joined.make(make(40, 20, Some(Format::Ntfs))).await, DONE);
    assert_eq!(
        joined.make(Change::Delete { number: 7 }).await,
        Outcome::NotDone(Why::NoPart)
    );
    let disk = joined.disk().await;
    let places: Vec<_> = parts(&disk)
        .1
        .iter()
        .map(|part| (part.start / MIB, part.length / MIB))
        .collect();
    assert_eq!(places, [(1, 30), (40, 20)]);
    let said = tool("sgdisk", &["-v", text(&pair.disk)]);
    assert!(String::from_utf8_lossy(&said.stdout).contains("No problems found"));
    assert_eq!(joined.client.changes().await, Ok(Vec::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_image_goes_on_in_the_next_session() {
    let pair = Pair::new(80);
    let image: Vec<u8> = (0..50 * MIB).map(|n| (n % 251) as u8 | 1).collect();
    let name = Name::new();
    let change = Change::Image {
        number: None,
        length: Some(image.len() as u64),
        mark: b"v1".to_vec(),
    };
    let first = pair.join().await;
    let target = first.disk().await.target();
    let mut changing = first
        .client
        .make(name, &target, &change)
        .await
        .expect("asked");
    let Ok(Said::Wants { from: 0 }) = changing.next().await else {
        panic!("it wants the disk image")
    };
    let mut feeding = changing.feed().await.expect("fed");
    feeding
        .give(&image[..40 * MIB as usize])
        .await
        .expect("taken");
    loop {
        match changing.next().await.expect("goes on") {
            Said::Far { done, of } => {
                assert_eq!(of, Some(50 * MIB));
                if done >= 32 * MIB {
                    break;
                }
            }
            Said::Wants { .. } => {}
            Said::Over(outcome) => panic!("{outcome:?}"),
        }
    }
    // It is under way, and is one change however often it is asked for.
    let known = first.client.changes().await.expect("told");
    assert_eq!(
        (known.len(), known[0].name, &known[0].is, &known[0].change),
        (1, name, &Is::UnderWay, &change)
    );
    lose(&first.session);
    assert_eq!(changing.outcome().await, Err(NotAnswered::Lost));
    // Where the change is, the journal says, which is out of reach.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(pair.server.under_way().len(), 1);

    let next = pair.join().await;
    while !pair.server.under_way().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let known = next.client.changes().await.expect("told");
    let Is::CutOff(crate::CutOff {
        reversible: false,
        written,
        most,
        why: Why::Stopped,
    }) = known[0].is
    else {
        panic!("{known:?}")
    };
    assert_eq!((written, most), (32 * MIB, 32 * MIB));
    // The disk is known again by what the change says of it, though it has another etag.
    let disk = next.disk().await;
    assert!(disk.is(&known[0].target) && disk.target() != known[0].target);
    assert_eq!(
        (known[0].target.serial(), known[0].target.length()),
        ("S1", 80 * MIB)
    );
    let another = next.make(make(70, 1, None)).await;
    assert!(matches!(another, Outcome::NotDone(_)), "{another:?}");
    let mut changing = next.client.finish(name).await.expect("asked");
    let from = loop {
        match changing.next().await.expect("goes on") {
            Said::Wants { from } => break from,
            Said::Far { .. } => {}
            Said::Over(outcome) => panic!("{outcome:?}"),
        }
    };
    assert_eq!(from, written);
    let mut feeding = changing.feed().await.expect("fed");
    feeding.give(&image[from as usize..]).await.expect("taken");
    feeding.end().await.expect("taken");
    assert_eq!(changing.outcome().await, Ok(DONE));
    assert!(pair.image()[..image.len()] == image);
    // It is there to be asked for until it is forgotten.
    assert_eq!(
        next.client
            .follow(name)
            .await
            .expect("asked")
            .outcome()
            .await,
        Ok(DONE)
    );
    next.client.forget(name).await.expect("forgotten");
    assert_eq!(
        next.client
            .follow(name)
            .await
            .expect("asked")
            .outcome()
            .await,
        Err(NotAnswered::NoChange)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_is_stopped_and_a_restart_waits_for_it() {
    let pair = Pair::new(40);
    let joined = pair.join().await;
    let start = async || {
        let target = joined.disk().await.target();
        let change = Change::Image {
            number: None,
            length: None,
            mark: Vec::new(),
        };
        let changing = joined.client.make(Name::new(), &target, &change).await;
        let mut changing = changing.expect("asked");
        assert_eq!(changing.next().await, Ok(Said::Wants { from: 0 }));
        changing
    };
    let mut changing = start().await;
    joined.client.stop(changing.name()).await.expect("asked");
    assert_eq!(changing.outcome().await, Ok(Outcome::NotDone(Why::Stopped)));
    let mut changing = start().await;
    assert_eq!(pair.server.under_way().len(), 1);
    pair.server.close().await;
    assert_eq!(pair.server.under_way().len(), 0);
    assert_eq!(changing.outcome().await, Ok(Outcome::NotDone(Why::Stopped)));
    assert_eq!(
        joined.make(make(1, 1, None)).await,
        Outcome::NotDone(Why::Stopped)
    );
    pair.server.open();
    assert_eq!(joined.make(make(1, 1, None)).await, DONE);
    let none = joined.client.stop(Name::new()).await;
    assert_eq!(none, Err(NotAnswered::Refused(Why::NoPart)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_keeps_no_journal_changes_nothing() {
    let pair = Pair::new(20);
    let sides = sides_as(&disks::contract(), disks::client::SIDE).await;
    let (client, serving, _session) = sides.expect("both sides");
    let client = Client::<Memory>::bindings(None)
        .run(client)
        .expect("the client");
    let serving = pair.server.bindings().run(serving).expect("the server");
    // What the other computer says of each record is waited for.
    let journal = ClientJournal::new(serving.kinds());
    let told = tokio::task::spawn_blocking(move || {
        let name = Name::new();
        [journal.add(name, b"record"), journal.erase(name)]
            .map(|told| told.expect_err("no journal").to_string())
    });
    assert_eq!(
        told.await.expect("told"),
        ["this computer keeps no journal"; 2]
    );
    pair.server.attach(ClientJournal::new(serving.kinds()));
    let asking = Client::new(client.kinds());
    let disk = asking
        .list()
        .await
        .expect("asked")
        .whole()
        .await
        .expect("listed")
        .remove(0);
    let mut changing = asking
        .make(Name::new(), &disk.target(), &make(1, 1, None))
        .await
        .expect("asked");
    let why = Why::Journal("this computer keeps no journal".to_owned());
    assert_eq!(changing.outcome().await, Ok(Outcome::NotKnown(why)));
    assert!(pair.image().iter().all(|&byte| byte == 0));
    let _ = &pair.computer;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_is_no_longer_followed_makes_room_for_another() {
    let pair = Pair::new(40);
    let joined = pair.join().await;
    let target = joined.disk().await.target();
    let change = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let mut first = joined
        .client
        .make(Name::new(), &target, &change)
        .await
        .expect("asked");
    assert_eq!(first.next().await, Ok(Said::Wants { from: 0 }));
    // Without a length, how far it is is all that is known.
    let mut feeding = first.feed().await.expect("fed");
    feeding
        .give(&vec![1; 17 * MIB as usize])
        .await
        .expect("taken");
    assert_eq!(
        first.next().await,
        Ok(Said::Far {
            done: 16 * MIB,
            of: None
        })
    );
    for _ in 0..12 {
        let mut again = joined.client.follow(first.name()).await.expect("asked");
        assert!(again.next().await.is_ok());
    }
    drop(feeding);
    assert!(matches!(first.outcome().await, Ok(Outcome::CutOff(_))));
    lose(&joined.session);
    // The session learns of it a moment later.
    while joined.client.follow(Name::new()).await.is_ok() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let lost = joined.client.make(Name::new(), &target, &change).await;
    assert_eq!(lost.map(|_| ()), Err(NotAnswered::Lost));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_servers_application_says_what_is_protected_and_how_much_is_held_back() {
    let mut pair = Pair::new(60);
    let linux = || Server::of(Linux::at(pair.computer.path()));
    let protecting = linux().protecting(|disk, part| match part {
        Some(part) => (part.number == 2).then(|| "it is ours".to_owned()),
        None => (disk.serial == "S2").then(|| "all of it is ours".to_owned()),
    });
    let little = linux().holding(8192);
    let joined = pair.join().await;
    assert_eq!(joined.make(make(1, 20, Some(Format::Ext4))).await, DONE);
    assert_eq!(joined.make(make(30, 10, None)).await, DONE);

    pair.server = protecting;
    let joined = pair.join().await;
    let disk = joined.disk().await;
    assert_eq!(
        (&disk.protected, &disk.part(1).expect("there").protected),
        (&None, &None)
    );
    assert_eq!(
        disk.part(2).expect("there").protected,
        Some("it is ours".to_owned())
    );
    let ours = Outcome::NotDone(Why::Protected("it is ours".to_owned()));
    assert_eq!(joined.make(Change::Delete { number: 2 }).await, ours);
    pair.computer.put("sys/block/sda/serial", "S2");
    assert_eq!(
        joined.disk().await.protected,
        Some("all of it is ours".to_owned())
    );
    pair.computer.put("sys/block/sda/serial", "S1");

    pair.server = little;
    let joined = pair.join().await;
    let resize = Change::Resize {
        number: 1,
        length: 15 * MIB,
    };
    assert_eq!(
        joined.make(resize.clone()).await,
        Outcome::NotDone(Why::TooMuch)
    );
    pair.server.detach();
    let target = joined.disk().await.target();
    let mut changing = joined
        .client
        .make(Name::new(), &target, &resize)
        .await
        .expect("asked");
    assert_eq!(
        changing.outcome().await,
        Ok(Outcome::NotKnown(Why::NoJournal))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_image_whose_session_is_lost_at_once_keeps_no_disk_busy() {
    let pair = Pair::new(40);
    let first = pair.join().await;
    let target = first.disk().await.target();
    let image = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let name = Name::new();
    let mut changing = first
        .client
        .make(name, &target, &image)
        .await
        .expect("asked");
    assert_eq!(changing.next().await, Ok(Said::Wants { from: 0 }));
    let mut feeding = changing.feed().await.expect("fed");
    // Less than what is written at once, so nothing is erased.
    feeding.give(&vec![1; MIB as usize]).await.expect("taken");
    lose(&first.session);
    // The change learns of it while there is no journal to be reached.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let again = pair.join().await;
    let over = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !pair.server.under_way().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    });
    over.await.expect("it ends by itself");
    assert_eq!(again.make(make(1, 1, None)).await, DONE);
}
