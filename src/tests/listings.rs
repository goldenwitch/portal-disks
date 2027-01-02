// SPDX-License-Identifier: BUSL-1.1
//! What a real computer can't be made to do, and what a server that isn't this library's can: over a session in memory.

use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use contracts_behaviors::testing::{idle, lose, sides_as, within};
use contracts_behaviors::typed::stock;
use contracts_portal::memory::Memory;

#[cfg(target_os = "linux")]
use crate::bytes::Bytes;
use crate::client::{MESSAGES, TEXT};
use crate::disks::{self, list};
use crate::server::{Computer, Known, KnownPart};
use crate::{Client, Disk, Has, Holds, NotListed, Server, ServerBindings, Space, Use};

pub(super) const MIB: u64 = 1 << 20;

/// Bytes in memory, of which none past `readable` can be read.
#[derive(Clone)]
pub(super) struct Held {
    pub(super) bytes: Vec<u8>,
    pub(super) readable: u64,
}

impl Held {
    pub(super) fn of(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            readable: u64::MAX,
        }
    }
}

impl Bytes for Held {
    fn length(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        if at + into.len() as u64 > self.readable {
            return Err(io::Error::other("a bad sector (os error 5)"));
        }
        into.copy_from_slice(&self.bytes[at as usize..][..into.len()]);
        Ok(())
    }
}

/// A computer with these disks. One whose bytes are missing doesn't answer until it is let to.
pub(super) struct Made {
    disks: Result<Vec<(Known, Option<Held>)>, String>,
    opened: Arc<AtomicUsize>,
    answer: Mutex<Receiver<()>>,
    /// What something has for itself.
    held: Vec<&'static str>,
}

impl Computer for Made {
    fn disks(&self) -> Result<Vec<Known>, String> {
        let disks = self.disks.as_ref().map_err(Clone::clone)?;
        Ok(disks.iter().map(|(known, _)| known.clone()).collect())
    }

    fn is_held(&self, name: &str) -> bool {
        self.held.contains(&name)
    }

    fn to_change(&self, _: &str) -> io::Result<Arc<dyn crate::engine::Device>> {
        Err(io::Error::other("it is only looked at"))
    }

    fn has(&self, _: &str, _: &std::path::Path) -> bool {
        false
    }
    fn claim(&self, _: &str, _: Option<u64>) -> io::Result<Box<dyn Send>> {
        Err(io::Error::other("it is only looked at"))
    }

    fn take_up(&self, _: &str) -> bool {
        false
    }

    fn mount(
        &self,
        _: &std::path::Path,
        _: &str,
        _: &str,
        _: &std::path::Path,
    ) -> Result<Box<dyn Send>, crate::Why> {
        unreachable!("no files are opened")
    }

    fn open(&self, name: &str) -> io::Result<Box<dyn Bytes>> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        let mut disks = self.disks.iter().flatten();
        match disks.find(|(known, _)| known.name == name) {
            Some((_, Some(held))) => Ok(Box::new(held.clone())),
            _ => {
                let _ = self.answer.lock().expect("unpoisoned").recv();
                Err(io::Error::other("it was taken out"))
            }
        }
    }
}

pub(super) fn known(name: &str, held: &Held) -> Known {
    Known {
        name: name.to_owned(),
        length: held.length(),
        sector: 512,
        ..Known::default()
    }
}

/// A server of these disks, how often one was opened, and what lets one answer that doesn't.
pub(super) fn serving(disks: Vec<(Known, Option<Held>)>) -> (Server, Arc<AtomicUsize>, Sender<()>) {
    let (let_answer, answer) = channel();
    let opened = Arc::new(AtomicUsize::new(0));
    let made = Made {
        disks: Ok(disks),
        opened: opened.clone(),
        answer: Mutex::new(answer),
        held: Vec::new(),
    };
    (Server::of(made), opened, let_answer)
}

/// The bindings of a server whose listing is this, and which does nothing else.
pub(super) fn only_listing(list: list::Server<()>) -> ServerBindings {
    let (server, ..) = serving(Vec::new());
    ServerBindings {
        list,
        ..server.bindings()
    }
}

pub(super) async fn joined(
    server: ServerBindings,
) -> (
    Client<Memory>,
    disks::server::Running<Memory, (), Arc<[u8]>>,
    Memory,
) {
    let sides = sides_as(&disks::contract(), disks::client::SIDE).await;
    let (client, serving, session) = sides.expect("both sides");
    let client = Client::<Memory>::bindings(None)
        .run(client)
        .expect("the client");
    let serving = server.run(serving).expect("the server");
    (Client::new(client.kinds()), serving, session)
}

pub(super) async fn listed(server: &Server) -> Result<Vec<Disk>, NotListed> {
    let (client, _serving, _) = joined(server.bindings()).await;
    client.list().await?.whole().await
}

/// What a client makes of a server that says this.
async fn told(says: Vec<list::Listing>, last: list::Listing) -> Result<Vec<Disk>, NotListed> {
    let bindings = only_listing(list::Server::new(list::ServerSources {
        context: |_| (),
        listing: move |_, _| stock::list(says.clone(), last.clone()),
    }));
    let (client, _serving, _) = joined(bindings).await;
    within(client.list()).await?.whole().await
}

fn a_disk(name: &str) -> list::Listing {
    disks::Disk {
        name: name.to_owned(),
        model: "a\u{1b}model".to_owned(),
        serial: "1\u{202e}2".to_owned(),
        attached: "usb".to_owned(),
        length: 8 * MIB,
        sector: 512,
        removable: true,
        read_only: false,
        etag: [7; 32],
    }
    .into()
}

fn a_part(number: u64) -> list::Listing {
    let name = "a\nname".to_owned();
    disks::Part {
        number,
        name,
        start: MIB,
        length: MIB,
    }
    .into()
}

#[tokio::test]
async fn a_disk_that_does_not_answer_holds_up_no_other_and_no_thread_for_each_listing() {
    let good = Held::of(vec![0; 2 * MIB as usize]);
    let disks = vec![
        (known("sda", &good), None),
        (known("sdb", &good), Some(good)),
    ];
    let (server, opened, let_answer) = serving(disks);
    let (client, _serving, _) = joined(server.bindings()).await;
    for _ in 0..3 {
        let mut listing = client.list().await.expect("asked");
        let first = listing.next().await.expect("listed").expect("a disk");
        assert_eq!(
            (first.name.as_str(), &first.has),
            ("sdb", &Has::Whole(Holds::Empty))
        );
    }
    // The one that doesn't answer was tried once, and the good one each time.
    assert_eq!(opened.load(Ordering::SeqCst), 4);
    drop(let_answer);
    let disks = listed(&server).await.expect("listed");
    assert_eq!(
        disks[0].has,
        Has::Whole(Holds::Unread("it was taken out".to_owned()))
    );
}

#[tokio::test(start_paused = true)]
async fn a_disk_that_never_answers_is_listed_as_not_read() {
    let disk = Held::of(vec![0; 2 * MIB as usize]);
    let (server, _, let_answer) = serving(vec![(known("sda", &disk), None)]);
    // A paused clock goes on only when nothing else does, and a blocked thread keeps it from that.
    let turn = {
        let mut turns = server.turns.lock().expect("unpoisoned");
        turns.entry("sda".to_owned()).or_default().clone()
    };
    let _held = turn.lock_owned().await;
    let disks = listed(&server).await.expect("listed");
    assert_eq!(
        disks[0].has,
        Has::Whole(Holds::Unread("it doesn't answer".to_owned()))
    );
    assert_eq!(disks[0].length, 2 * MIB);
    drop(let_answer);
}

#[tokio::test]
async fn a_computer_that_can_not_tell_its_disks_says_why() {
    let made = Made {
        disks: Err("é".repeat(1024)),
        opened: Arc::default(),
        answer: Mutex::new(channel().1),
        held: Vec::new(),
    };
    let why = listed(&Server::of(made)).await;
    // As much as there is room for.
    assert_eq!(why, Err(NotListed::Unlisted("é".repeat(512))));
}

#[tokio::test]
async fn no_disks_is_an_empty_listing_and_ends_once() {
    let (server, ..) = serving(Vec::new());
    let (client, _serving, _) = joined(server.bindings()).await;
    let mut listing = client.list().await.expect("asked");
    assert_eq!(listing.next().await, Ok(None));
    assert_eq!(listing.next().await, Ok(None));
}

#[tokio::test]
async fn disks_come_in_the_order_of_their_names_in_a_whole_listing() {
    let held = Held::of(vec![0; 2 * MIB as usize]);
    let names = ["sdaa", "sdb", "sda"];
    let disks = names.map(|name| (known(name, &held), Some(held.clone())));
    let (server, ..) = serving(disks.into());
    let disks = listed(&server).await.expect("listed");
    let names: Vec<_> = disks.iter().map(|disk| disk.name.as_str()).collect();
    assert_eq!(names, ["sda", "sdb", "sdaa"]);
}

#[tokio::test]
async fn a_disk_that_can_be_read_in_part_says_what_could_not_be() {
    let mut held = Held::of(vec![0; 4 * MIB as usize]);
    held.readable = 0;
    let (server, ..) = serving(vec![(known("sda", &held), Some(held.clone()))]);
    let bad = Has::Whole(Holds::Unread("a bad sector".to_owned()));
    assert_eq!(listed(&server).await.expect("listed")[0].has, bad);
    // With its start alone, there is no telling whether it is empty.
    held.readable = 2 * MIB;
    let (server, ..) = serving(vec![(known("sda", &held), Some(held.clone()))]);
    assert_eq!(listed(&server).await.expect("listed")[0].has, bad);
}

#[tokio::test(start_paused = true)]
async fn what_changes_how_text_is_shown_is_taken_out() {
    use list::Listing as Says;
    let says = vec![
        a_disk("\t"),
        Says::Mbr,
        disks::Member {
            kind: "a\0b".to_owned(),
        }
        .into(),
        disks::Mounted {
            at: "/a\u{7}".to_owned(),
        }
        .into(),
        disks::Protected {
            reason: "\u{7}all".to_owned(),
        }
        .into(),
        a_part(1),
        disks::Filesystem {
            kind: "nt\0fs".to_owned(),
            name: "\u{2066}x".to_owned(),
            counted: false,
            used: 9,
            told: false,
            asleep: false,
        }
        .into(),
        Says::Swapping,
        disks::Under {
            device: "\r".to_owned(),
        }
        .into(),
        disks::Open {
            program: "\u{2028}".to_owned(),
        }
        .into(),
        disks::Free {
            start: 2 * MIB,
            length: MIB,
        }
        .into(),
        a_part(2),
        disks::Noted { change: [3; 16] }.into(),
        disks::Protected {
            reason: "\u{7}no".to_owned(),
        }
        .into(),
        Says::Read,
        a_disk("sda9"),
        disks::Member {
            kind: "\u{1}".to_owned(),
        }
        .into(),
        Says::Read,
        a_disk("sdb1"),
        disks::Unread {
            reason: "\u{200f}".to_owned(),
        }
        .into(),
        Says::Read,
        a_disk("sdc1"),
        disks::Encrypted {
            kind: "\u{85}".to_owned(),
        }
        .into(),
        Says::Read,
    ];
    let disks = told(says, Says::Listed).await.expect("listed");
    let [a, m, b, c] = &disks[..] else {
        panic!("{disks:?}")
    };
    assert_eq!(
        (a.name.as_str(), a.model.as_str(), a.serial.as_str()),
        ("\u{fffd}", "a\u{fffd}model", "1\u{fffd}2")
    );
    assert!(a.removable && !a.read_only);
    // What is on the disk itself, and what uses it, is said before its parts.
    assert_eq!(a.also, Some(Holds::Member("a\u{fffd}b".to_owned())));
    assert_eq!(a.uses, [Use::Mounted("/a\u{fffd}".to_owned())]);
    let Has::Parts(crate::Table::Mbr, spaces) = &a.has else {
        panic!("{a:?}")
    };
    let [
        Space::Part(one),
        Space::Free { start, length },
        Space::Part(two),
    ] = &spaces[..]
    else {
        panic!("{spaces:?}")
    };
    assert_eq!(
        (one.name.as_str(), *start, *length),
        ("a\u{fffd}name", 2 * MIB, MIB)
    );
    let kept = Holds::Filesystem {
        kind: "nt\u{fffd}fs".to_owned(),
        name: "\u{fffd}x".to_owned(),
        used: None,
        asleep: None,
    };
    assert_eq!(one.holds, kept);
    let replaced = || "\u{fffd}".to_owned();
    assert_eq!(
        one.uses,
        [Use::Swap, Use::Under(replaced()), Use::Open(replaced())]
    );
    assert_eq!(two.holds, Holds::CutOff(crate::Name([3; 16])));
    assert_eq!(two.protected, Some("\u{fffd}no".to_owned()));
    assert_eq!(
        (&one.protected, &a.protected),
        (&None, &Some("\u{fffd}all".to_owned()))
    );
    assert_eq!(m.has, Has::Whole(Holds::Member(replaced())));
    assert_eq!(b.has, Has::Whole(Holds::Unread(replaced())));
    assert_eq!(c.has, Has::Whole(Holds::Encrypted(replaced())));
}

#[tokio::test(start_paused = true)]
async fn a_server_that_makes_no_sense_is_not_taken_at_its_word() {
    use list::Listing as Says;
    let free = || {
        Says::from(disks::Free {
            start: 0,
            length: 1,
        })
    };
    let nonsense = [
        vec![Says::Read],
        vec![Says::Gpt],
        vec![a_disk("a")],
        vec![a_disk("a"), Says::Read],
        vec![a_disk("a"), a_disk("b")],
        vec![a_disk("a"), a_disk("b"), Says::Empty, Says::Read],
        vec![
            a_disk("a"),
            disks::Protected {
                reason: String::new(),
            }
            .into(),
            Says::Empty,
            Says::Read,
        ],
        vec![a_disk("a"), Says::Swapping, Says::Empty, Says::Read],
        vec![a_disk("a"), free(), Says::Empty, Says::Read],
        vec![a_disk("a"), a_part(1)],
        vec![a_disk("a"), Says::Empty, Says::Empty, Says::Read],
        vec![a_disk("a"), Says::Empty, Says::Gpt, Says::Read],
        vec![a_disk("a"), Says::Empty, free(), Says::Read],
        vec![a_disk("a"), Says::Gpt, Says::Empty, Says::Empty, Says::Read],
        vec![
            a_disk("a"),
            Says::Gpt,
            Says::Swapping,
            Says::Empty,
            Says::Read,
        ],
        vec![a_disk("a"), Says::Gpt, free(), Says::Empty, Says::Read],
        vec![
            a_disk("a"),
            Says::Missized(disks::Missized { sector: 512 }),
            Says::Empty,
        ],
        vec![a_disk("a"), Says::Gpt, a_part(1), Says::Read],
        vec![
            a_disk("a"),
            Says::Gpt,
            a_part(1),
            free(),
            Says::Empty,
            Says::Read,
        ],
        vec![
            a_disk("a"),
            Says::Gpt,
            a_part(1),
            a_part(2),
            Says::Empty,
            Says::Read,
        ],
        vec![
            a_disk("a"),
            Says::Gpt,
            a_part(1),
            Says::Swapping,
            Says::Empty,
            Says::Read,
        ],
        vec![
            a_disk("a"),
            Says::Gpt,
            a_part(1),
            Says::Empty,
            Says::Unknown,
        ],
    ];
    for says in nonsense {
        let what = format!("{says:?}");
        assert_eq!(
            told(says, Says::Listed).await,
            Err(NotListed::Fault),
            "{what}"
        );
    }
}

#[tokio::test]
async fn what_has_a_part_for_itself_is_told_of_once_and_where_it_is() {
    let held = Held::of(vec![0; 2 * MIB as usize]);
    let part = |name: &str, start| KnownPart {
        name: name.to_owned(),
        start,
        ..KnownPart::default()
    };
    let uses = async |is_held: &[&'static str], mounted: bool| {
        let mut disk = known("sda", &held);
        disk.parts = vec![part("sda1", 7), part("sda2", 8)];
        if mounted {
            disk.uses = vec![Use::Swap];
            disk.parts[0].uses = vec![Use::Mounted("/".to_owned())];
        }
        let made = Made {
            disks: Ok(vec![(disk, Some(held.clone()))]),
            opened: Arc::default(),
            answer: Mutex::new(channel().1),
            held: is_held.to_vec(),
        };
        // The disk has no table, so what uses its parts uses the disk.
        listed(&Server::of(made))
            .await
            .expect("listed")
            .remove(0)
            .uses
    };
    assert_eq!(uses(&[], false).await, []);
    assert_eq!(uses(&["sda"], false).await, [Use::Held]);
    assert_eq!(uses(&["sda", "sda2"], false).await, [Use::Held]);
    let mounted = || Use::Mounted("/".to_owned());
    assert_eq!(uses(&["sda", "sda1"], true).await, [Use::Swap, mounted()]);
    assert_eq!(
        uses(&["sda2"], true).await,
        [Use::Swap, mounted(), Use::Held]
    );
}

#[tokio::test]
async fn listings_that_no_one_waits_for_leave_nothing_behind() {
    let disk = Held::of(vec![0; 2 * MIB as usize]);
    let (server, _, let_answer) = serving(vec![(known("sda", &disk), None)]);
    let before = tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks();
    for _ in 0..50 {
        drop(server.list());
    }
    let left = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
            - before
    };
    assert!(left() >= 50);
    for _ in 0..1000 {
        if left() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    assert_eq!(left(), 0);
    drop(let_answer);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_goes_on_without_end_is_stopped() {
    use list::Listing as Says;
    let listed = async |uses: Vec<Says>| {
        let says = [vec![a_disk("a"), Says::Empty], uses, vec![Says::Read]].concat();
        let disks = told(says, Says::Listed).await;
        disks.map(|disks| disks[0].uses.len())
    };
    // There are four more messages.
    let most = MESSAGES - 4;
    assert_eq!(listed(vec![Says::Swapping; most]).await, Ok(most));
    assert_eq!(
        listed(vec![Says::Swapping; most + 1]).await,
        Err(NotListed::Fault)
    );
    // The disk itself has 16 bytes of text.
    let at = |length| {
        Says::from(disks::Mounted {
            at: "/".repeat(length),
        })
    };
    let long = vec![at(4096); TEXT / 4096 - 1];
    let last = |length| [long.clone(), vec![at(length)]].concat();
    assert_eq!(listed(last(4096 - 16)).await, Ok(TEXT / 4096));
    assert_eq!(listed(last(4096 - 15)).await, Err(NotListed::Fault));
}

#[tokio::test(start_paused = true)]
async fn all_text_counts() {
    use list::Listing as Says;
    let name = || "x".repeat(256);
    let kind = || "x".repeat(32);
    let of_disk = |says: Says| [a_disk("a"), Says::Gpt, says];
    // What each has of text, in bytes.
    let each: [(Says, usize); 9] = [
        (
            disks::Part {
                number: 1,
                name: name(),
                start: 0,
                length: 1,
            }
            .into(),
            256,
        ),
        (
            disks::Filesystem {
                kind: kind(),
                name: name(),
                counted: false,
                used: 0,
                told: false,
                asleep: false,
            }
            .into(),
            288,
        ),
        (disks::Encrypted { kind: kind() }.into(), 32),
        (disks::Member { kind: kind() }.into(), 32),
        (disks::Unread { reason: name() }.into(), 256),
        (disks::Under { device: name() }.into(), 256),
        (disks::Open { program: name() }.into(), 256),
        (Says::Held, 0),
        (disks::Protected { reason: name() }.into(), 256),
    ];
    for (says, length) in each {
        assert_eq!(
            crate::client::text(&heard(says.clone()).await),
            length,
            "{:?}",
            of_disk(says)
        );
    }
    assert_eq!(crate::client::text(&heard(a_disk("a")).await), 16);
}

/// A message as a client gets it.
async fn heard(says: list::Listing) -> list::Received {
    let bindings = only_listing(list::Server::new(list::ServerSources {
        context: |_| (),
        listing: move |_, _| stock::list(vec![says.clone()], list::Listing::Listed),
    }));
    let sides = sides_as(&disks::contract(), disks::client::SIDE).await;
    let (client, serving, _session) = sides.expect("both sides");
    let client = Client::<Memory>::bindings(None)
        .run(client)
        .expect("the client");
    let _serving = bindings.run(serving).expect("the server");
    let said = client.list.open_awaited(disks::List, ());
    match said.expect("asked").next().await {
        contracts_behaviors::typed::Next::Received(said) => said,
        contracts_behaviors::typed::Next::End(end) => panic!("{end:?}"),
    }
}

#[tokio::test]
async fn a_lost_session_ends_a_listing_and_the_next_says_so_too() {
    let disk = Held::of(vec![0; 2 * MIB as usize]);
    let (server, _, let_answer) = serving(vec![(known("sda", &disk), None)]);
    let (client, _serving, session) = joined(server.bindings()).await;
    let mut listing = client.list().await.expect("asked");
    lose(&session);
    assert_eq!(listing.next().await, Err(NotListed::Lost));
    assert_eq!(listing.next().await, Err(NotListed::Lost));
    assert_eq!(client.list().await.err(), Some(NotListed::Lost));
    drop(let_answer);
}

#[tokio::test(start_paused = true)]
async fn a_listing_that_is_dropped_makes_room_for_another() {
    // A server that says nothing.
    let bindings = only_listing(list::Server::new(list::ServerSources {
        context: |_| (),
        listing: |_, _| stock::once(std::future::pending::<list::Listing>()),
    }));
    let (client, _serving, _) = joined(bindings).await;
    let mut held = within(client.list()).await.expect("asked");
    for _ in 0..8 {
        idle().await;
        drop(held);
        held = within(client.list()).await.expect("asked");
    }
    drop(held);
}

#[test]
fn each_error_is_in_words_of_its_own() {
    let said = [
        NotListed::Unlisted("no /sys".to_owned()),
        NotListed::Lost,
        NotListed::Fault,
    ]
    .map(|why| why.to_string());
    assert_eq!(
        said[0],
        "the other computer can't tell which disks it has: no /sys"
    );
    assert!(said.iter().all(|said| said.contains(' ')));
    assert_ne!(said[1], said[2]);
}
