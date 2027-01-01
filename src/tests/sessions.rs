// SPDX-License-Identifier: BUSL-1.1
//! Changes from one computer to another, over a session in memory.

use std::fs;
use std::path::PathBuf;

use contracts_behaviors::testing::{lose, sides_as};
use contracts_portal::memory::Memory;

use super::MIB;
use super::made::{Computer, parts, text, tool};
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
        let server = Server::at(computer.path());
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
    let Ok(Said::Wants) = changing.next().await else {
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
            Said::Wants => {}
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
    loop {
        match changing.next().await.expect("goes on") {
            Said::Wants => break,
            Said::Far { .. } => {}
            Said::Over(outcome) => panic!("{outcome:?}"),
        }
    }
    // It is given from its start, and what is there isn't sent.
    let mut feeding = changing.feed().await.expect("fed");
    for piece in image.chunks(700_001) {
        feeding.give(piece).await.expect("taken");
    }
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
        assert_eq!(changing.next().await, Ok(Said::Wants));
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
    assert_eq!(none, Err(NotAnswered::NoChange));
    // Nor is one stopped that is over.
    assert_eq!(
        joined.client.stop(changing.name()).await,
        Err(NotAnswered::NoChange)
    );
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
    assert_eq!(first.next().await, Ok(Said::Wants));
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
    let linux = || Server::at(pair.computer.path());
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

/// Each open conversation is a stream of its opener's, of which an application has only so many for all of its libraries.
#[test]
fn neither_side_opens_more_than_eight_conversations_at_once() {
    let contract = include_str!("../../disks.contract");
    let mut open = std::collections::HashMap::<&str, u64>::new();
    let limits = contract
        .lines()
        .filter_map(|line| line.strip_prefix("limit ")?.split_once(' '));
    for (kind, limit) in limits {
        let kind = format!("kind {kind} = ");
        let opens = contract
            .lines()
            .find_map(|line| line.strip_prefix(&kind)?.split_once(':'));
        *open.entry(opens.expect("the kind").0).or_default() +=
            limit.parse::<u64>().expect("a number");
    }
    assert_eq!((open["client"], open["server"]), (8, 7));
    let kinds = contract
        .lines()
        .filter(|line| line.starts_with("kind "))
        .count();
    assert_eq!(
        contract
            .lines()
            .filter(|line| line.starts_with("limit "))
            .count(),
        kinds
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn what_there_is_no_room_for_waits_and_a_change_can_still_be_stopped() {
    let pair = Pair::new(40);
    for (disk, serial) in [("sdb", "S2"), ("sdc", "S3"), ("sdd", "S4")] {
        pair.computer.disk(disk, 40, "ata1/x");
        pair.computer
            .put(&format!("sys/block/{disk}/serial"), serial);
    }
    let joined = pair.join().await;
    let client = &joined.client;
    let disks = client
        .list()
        .await
        .expect("asked")
        .whole()
        .await
        .expect("listed");
    let targets: Vec<_> = disks.iter().map(Disk::target).collect();
    assert_eq!(targets.len(), 4);
    let image = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let soon = std::time::Duration::from_millis(300);

    // Three changes, one of which has its disk image, and all else that a client can have open.
    let mut under_way = Vec::new();
    for target in &targets[..3] {
        let mut changing = client
            .make(Name::new(), target, &image)
            .await
            .expect("asked");
        assert_eq!(changing.next().await, Ok(Said::Wants));
        under_way.push(changing);
    }
    let mut feeding = under_way[0].feed().await.expect("fed");
    feeding
        .give(&vec![1; 17 * MIB as usize])
        .await
        .expect("taken");
    let _listing = client.list().await.expect("asked");
    assert_eq!(client.changes().await.expect("asked").len(), 3);
    let range = client.range(&targets[3], 1).await;
    assert_eq!(range, Err(NotAnswered::Refused(Why::NoPart)));

    // A fourth change and a second disk image wait.
    let name = Name::new();
    let mut fourth = Box::pin(client.make(name, &targets[3], &image));
    let (first, others) = under_way.split_at_mut(1);
    let first = &mut first[0];
    let mut second = Box::pin(others[0].feed());
    assert!(tokio::time::timeout(soon, &mut fourth).await.is_err());
    assert!(tokio::time::timeout(soon, &mut second).await.is_err());
    assert_eq!(pair.server.under_way().len(), 3);

    // The one that has its disk image is stopped, and they go on, though no one looks at what became of it.
    client.stop(first.name()).await.expect("asked");
    let mut second = second.await.expect("fed");
    second
        .give(&vec![2; 17 * MIB as usize])
        .await
        .expect("taken");
    let mut fourth = fourth.await.expect("asked");
    assert_eq!(fourth.next().await, Ok(Said::Wants));
    client.stop(name).await.expect("asked");
    assert_eq!(fourth.outcome().await, Ok(Outcome::NotDone(Why::Stopped)));
    assert!(feeding.give(&[1]).await.is_err());
    assert!(matches!(first.outcome().await, Ok(Outcome::CutOff(_))));
    // It says so again.
    assert!(matches!(first.outcome().await, Ok(Outcome::CutOff(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_that_are_over_make_room_before_anyone_looks() {
    let pair = Pair::new(40);
    let joined = pair.join().await;
    let mut unread = Vec::new();
    for n in 0..6 {
        let target = joined.disk().await.target();
        let change = make(1 + 2 * n, 1, None);
        unread.push(
            joined
                .client
                .make(Name::new(), &target, &change)
                .await
                .expect("asked"),
        );
        let name = unread[n as usize].name();
        let is_over = |known: &crate::Known| known.name == name && known.is == Is::Over;
        while !joined
            .client
            .changes()
            .await
            .expect("asked")
            .iter()
            .any(is_over)
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
    for mut changing in unread {
        assert_eq!(changing.outcome().await, Ok(DONE));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_range_that_is_no_longer_waited_for_makes_room_for_another() {
    let pair = Pair::new(40);
    let sides = sides_as(&disks::contract(), disks::client::SIDE).await;
    let (client, serving, _session) = sides.expect("both sides");
    let client = Client::<Memory>::bindings(None)
        .run(client)
        .expect("the client");
    // The first is never answered.
    let asked = std::sync::atomic::AtomicBool::new(false);
    let mut bindings = pair.server.bindings();
    bindings.range = disks::range::Server::new(disks::range::ServerSources {
        context: |_: &disks::Range| crate::serving::Ranging(None),
        ranging: move |_, _: disks::Range| {
            let is_first = !asked.swap(true, std::sync::atomic::Ordering::SeqCst);
            contracts_behaviors::typed::stock::once(async move {
                if is_first {
                    std::future::pending::<()>().await;
                }
                disks::Between { least: 1, most: 2 }.into()
            })
        },
    });
    let _serving = bindings.run(serving).expect("the server");
    let client = Client::new(client.kinds());
    let target = crate::Target {
        model: String::new(),
        serial: String::new(),
        length: MIB,
        etag: crate::Etag([0; 32]),
    };
    let soon = std::time::Duration::from_millis(300);
    let first = tokio::time::timeout(soon, client.range(&target, 1)).await;
    assert!(first.is_err());
    assert_eq!(client.range(&target, 1).await, Ok((1, 2)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_image_goes_on_though_its_change_is_no_longer_followed() {
    let pair = Pair::new(40);
    let joined = pair.join().await;
    let target = joined.disk().await.target();
    let image = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let name = Name::new();
    let mut changing = joined
        .client
        .make(name, &target, &image)
        .await
        .expect("asked");
    assert_eq!(changing.next().await, Ok(Said::Wants));
    let mut feeding = changing.feed().await.expect("fed");
    feeding
        .give(&vec![1; 20 * MIB as usize])
        .await
        .expect("taken");
    drop(changing);
    // What would come of the drop has time to.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    feeding
        .give(&vec![1; 20 * MIB as usize])
        .await
        .expect("taken");
    feeding.end().await.expect("taken");
    let mut again = joined.client.follow(name).await.expect("asked");
    assert_eq!(again.outcome().await, Ok(DONE));
    assert!(pair.image().iter().all(|&byte| byte == 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_image_that_waits_for_room_is_given_up_once_its_change_is_over() {
    let pair = Pair::new(40);
    pair.computer.disk("sdb", 40, "ata1/x");
    pair.computer.put("sys/block/sdb/serial", "S2");
    let joined = pair.join().await;
    let client = &joined.client;
    let disks = client
        .list()
        .await
        .expect("asked")
        .whole()
        .await
        .expect("listed");
    let image = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let mut both = Vec::new();
    for disk in &disks {
        let mut changing = client
            .make(Name::new(), &disk.target(), &image)
            .await
            .expect("asked");
        assert_eq!(changing.next().await, Ok(Said::Wants));
        both.push(changing);
    }
    let _feeding = both[0].feed().await.expect("fed");
    let waiting = both[1].feed();
    let stopped = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        client.stop(both[1].name()).await.expect("asked");
    };
    let (fed, ()) = tokio::join!(waiting, stopped);
    assert_eq!(fed.map(|_| ()), Err(NotAnswered::Lost));
    assert_eq!(both[1].outcome().await, Ok(Outcome::NotDone(Why::Stopped)));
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
    assert_eq!(changing.next().await, Ok(Said::Wants));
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

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_image_that_no_one_follows_ends_with_its_change() {
    let pair = Pair::new(40);
    let joined = pair.join().await;
    let target = joined.disk().await.target();
    let image = Change::Image {
        number: None,
        length: None,
        mark: Vec::new(),
    };
    let name = Name::new();
    let mut changing = joined
        .client
        .make(name, &target, &image)
        .await
        .expect("asked");
    assert_eq!(changing.next().await, Ok(Said::Wants));
    let mut feeding = changing.feed().await.expect("fed");
    feeding
        .give(&vec![1; 17 * MIB as usize])
        .await
        .expect("taken");
    drop(changing);
    joined.client.stop(name).await.expect("asked");
    let ends = async { while feeding.give(&[1; 65536]).await.is_ok() {} };
    tokio::time::timeout(std::time::Duration::from_secs(5), ends)
        .await
        .expect("it is told");
}

/// Has a disk image cut off after 32 MiB, and gives the change's name.
async fn cut_off(joined: &Joined, image: &[u8]) -> Name {
    let target = joined.disk().await.target();
    let (name, change) = (
        Name::new(),
        Change::Image {
            number: None,
            length: None,
            mark: Vec::new(),
        },
    );
    let mut changing = joined
        .client
        .make(name, &target, &change)
        .await
        .expect("asked");
    assert_eq!(changing.next().await, Ok(Said::Wants));
    let mut feeding = changing.feed().await.expect("fed");
    feeding
        .give(&image[..36 * MIB as usize])
        .await
        .expect("taken");
    drop(feeding);
    let Ok(Outcome::CutOff(cut)) = changing.outcome().await else {
        panic!("it isn't all")
    };
    assert_eq!((cut.why, cut.written), (Why::Stopped, 32 * MIB));
    name
}

#[tokio::test(flavor = "multi_thread")]
async fn another_disk_image_is_not_gone_on_with() {
    let pair = Pair::new(80);
    let joined = pair.join().await;
    let image: Vec<u8> = (0..50 * MIB).map(|n| (n % 251) as u8 | 1).collect();
    let name = cut_off(&joined, &image).await;
    let written = pair.image();
    let refused = Err(NotAnswered::Refused(Why::OtherImage));
    // It differs in the first stretch, in the last byte that is there, or ends before that.
    for (differs, length) in [
        (Some(5), 50 * MIB),
        (Some(32 * MIB - 1), 50 * MIB),
        (None, 20 * MIB),
        (None, 32 * MIB - 1),
    ] {
        let mut other = image[..length as usize].to_vec();
        if let Some(at) = differs {
            other[at as usize] ^= 1;
        }
        let mut changing = joined.client.finish(name).await.expect("asked");
        while changing.next().await.expect("goes on") != Said::Wants {}
        let mut feeding = changing.feed().await.expect("fed");
        let mut went = Ok(());
        for piece in other.chunks(MIB as usize) {
            went = feeding.give(piece).await;
            if went.is_err() {
                break;
            }
        }
        assert_eq!(went.is_err(), differs.is_some());
        if differs.is_some() {
            assert_eq!(went, refused);
            assert_eq!(feeding.give(&[1]).await, refused);
        }
        assert_eq!(feeding.end().await, refused);
        let Ok(Outcome::CutOff(cut)) = changing.outcome().await else {
            panic!("it is another one")
        };
        assert_eq!((cut.why, cut.written), (Why::OtherImage, 32 * MIB));
        assert!(pair.image() == written);
    }
    // The same one can be all that is there already, and more.
    let mut changing = joined.client.finish(name).await.expect("asked");
    while changing.next().await.expect("goes on") != Said::Wants {}
    let mut feeding = changing.feed().await.expect("fed");
    feeding.give(&image).await.expect("the same");
    feeding.end().await.expect("taken");
    assert_eq!(changing.outcome().await, Ok(DONE));
    assert!(pair.image()[..image.len()] == image);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_first_to_give_a_disk_image_gives_it() {
    let pair = Pair::new(80);
    let first = pair.join().await;
    let image: Vec<u8> = (0..50 * MIB).map(|n| (n % 251) as u8 | 1).collect();
    let target = first.disk().await.target();
    let (name, change) = (
        Name::new(),
        Change::Image {
            number: None,
            length: None,
            mark: Vec::new(),
        },
    );
    let mut changing = first
        .client
        .make(name, &target, &change)
        .await
        .expect("asked");
    assert_eq!(changing.next().await, Ok(Said::Wants));
    // Another client was told so too, before anyone gave it.
    let second = pair.join().await;
    let mut other = second.client.follow(name).await.expect("asked");
    assert_eq!(other.next().await, Ok(Said::Wants));
    let mut feeding = changing.feed().await.expect("fed");
    feeding
        .give(&image[..20 * MIB as usize])
        .await
        .expect("taken");
    let mut intruding = other.feed().await.expect("begun");
    intruding
        .give(&vec![7; MIB as usize])
        .await
        .expect("passed over");
    assert_eq!(intruding.end().await, Err(NotAnswered::Lost));
    // One that comes later isn't asked for it.
    let mut late = second.client.follow(name).await.expect("asked");
    assert!(matches!(late.next().await, Ok(Said::Far { .. })));
    feeding
        .give(&image[20 * MIB as usize..])
        .await
        .expect("taken");
    feeding.end().await.expect("taken");
    for changing in [&mut changing, &mut other, &mut late] {
        assert_eq!(changing.outcome().await, Ok(DONE));
    }
    assert!(pair.image()[..image.len()] == image);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_is_another_changes_is_refused_and_says_nothing_of_that() {
    let pair = Pair::new(40);
    let joined = pair.join().await;
    let target = joined.disk().await.target();
    let name = Name::new();
    let mut changing = joined
        .client
        .make(name, &target, &make(1, 1, None))
        .await
        .expect("asked");
    assert_eq!(changing.outcome().await, Ok(DONE));
    let mut other = joined
        .client
        .make(name, &target, &make(5, 1, None))
        .await
        .expect("asked");
    assert_eq!(
        other.outcome().await,
        Err(NotAnswered::Refused(Why::OtherChange))
    );
    let mut again = joined.client.follow(name).await.expect("asked");
    assert_eq!(again.outcome().await, Ok(DONE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_that_there_is_not_is_not_the_whole_disk() {
    let pair = Pair::new(40);
    let joined = pair.join().await;
    assert_eq!(joined.make(make(2, 20, Some(Format::Ext4))).await, DONE);
    let before = pair.image();
    for number in [0, 2, u64::MAX] {
        let number = Some(number);
        for change in [
            Change::Format {
                number,
                format: None,
                name: String::new(),
            },
            Change::Image {
                number,
                length: None,
                mark: Vec::new(),
            },
        ] {
            assert_eq!(joined.make(change).await, Outcome::NotDone(Why::NoPart));
        }
    }
    assert!(pair.image() == before);
}

/// A journal whose other computer never answers, as its program doesn't run its side; and what has to be held for that.
async fn unanswered(server: &Server) -> (ClientJournal<Memory>, impl Sized) {
    let sides = sides_as(&disks::contract(), disks::client::SIDE).await;
    let (client, serving, session) = sides.expect("both sides");
    let serving = server.bindings().run(serving).expect("the server");
    let journal = ClientJournal::new(serving.kinds());
    (journal, (client, serving, session))
}

/// What the journal is asked waits for the other computer, which may never answer: the program can end all the same.
#[test]
fn a_program_ends_while_its_journal_is_asked() {
    type Asks = fn(ClientJournal<Memory>) -> std::io::Result<()>;
    let asks: [Asks; 4] = [
        |journal| journal.changes().map(drop),
        |journal| journal.records(Name::new()).map(drop),
        |journal| journal.add(Name::new(), b"record"),
        |journal| journal.erase(Name::new()),
    ];
    let pair = Pair::new(20);
    for ask in asks {
        let runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = { runtime }.enable_all().build().expect("a runtime");
        let (asked, answer) = std::sync::mpsc::channel();
        let held = runtime.block_on(async {
            let (journal, held) = unanswered(&pair.server).await;
            tokio::task::spawn_blocking(move || asked.send(ask(journal)));
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            held
        });
        answer.try_recv().expect_err("it waits for an answer");
        let (ended, ends) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(runtime);
            ended.send(())
        });
        let soon = std::time::Duration::from_secs(20);
        ends.recv_timeout(soon).expect("the program ends");
        let why = answer.recv().expect("told").expect_err("no answer");
        assert!(why.to_string().contains("the program stopped"), "{why}");
        drop(held);
    }
}

/// It would wait for good there, for what only that thread could do.
#[tokio::test]
#[should_panic(expected = "block the current thread")]
async fn a_journal_that_is_asked_in_async_code_says_so() {
    let pair = Pair::new(20);
    let (journal, _held) = unanswered(&pair.server).await;
    let _ = journal.changes();
}
