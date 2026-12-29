// SPDX-License-Identifier: BUSL-1.1
//! The computer that has the disks.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use contracts_behaviors::Failed;
use contracts_behaviors::typed::{Answer, Source};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::bytes::{Bytes, Within};
use crate::disk::{Disk, Etag, Has, Holds, Part, Space, Table, Use};
use crate::disks::{self, list};
use crate::{holds, table};

/// The server's bindings for one session, which the application passes with its own.
pub type ServerBindings = disks::server::Bindings<()>;

/// How long a disk has to be read. One that takes longer is listed as not read.
const PATIENCE: Duration = Duration::from_secs(20);

/// What the system says of a disk without reading it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Known {
    pub(crate) name: String,
    pub(crate) model: String,
    pub(crate) serial: String,
    pub(crate) attached: String,
    pub(crate) length: u64,
    pub(crate) sector: u64,
    pub(crate) removable: bool,
    pub(crate) read_only: bool,
    pub(crate) uses: Vec<Use>,
    /// The parts that the system has of it.
    pub(crate) parts: Vec<KnownPart>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct KnownPart {
    pub(crate) name: String,
    pub(crate) start: u64,
    pub(crate) uses: Vec<Use>,
}

/// The computer whose disks they are. Its calls can block.
pub(crate) trait Computer: Send + Sync + 'static {
    fn disks(&self) -> Result<Vec<Known>, String>;
    /// Whether something has a disk or a part for itself.
    fn is_held(&self, name: &str) -> bool;
    fn open(&self, name: &str) -> std::io::Result<Box<dyn Bytes>>;
}

/// Lets clients see this computer's disks. One serves every session.
#[derive(Clone)]
pub struct Server {
    computer: Arc<dyn Computer>,
    /// A turn at each disk, by its name. A read that has begun goes on though no one waits for it, so one that
    /// doesn't answer would otherwise take up a thread for every listing.
    pub(crate) turns: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl Server {
    /// The computer that this program runs on. It needs root, to read the disks.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn new() -> Self {
        Self::of(crate::linux::Linux::at("/"))
    }

    pub(crate) fn of(computer: impl Computer) -> Self {
        Self {
            computer: Arc::new(computer),
            turns: Arc::default(),
        }
    }

    /// Its bindings, which the application passes with its own as it starts its side.
    #[must_use]
    pub fn bindings(&self) -> ServerBindings {
        let server = self.clone();
        disks::server::Bindings {
            list: list::Server::new(list::ServerSources {
                context: |_| (),
                listing: move |_, _| Lister(server.list(), Vec::new().into_iter()),
            }),
        }
    }

    /// Reads the disks, all at once, and gives what is said of each as soon as that is known.
    pub(crate) fn list(&self) -> mpsc::Receiver<Vec<list::Listing>> {
        let (tell, told) = mpsc::channel(1);
        let server = self.clone();
        tokio::spawn(async move {
            let gone = tell.clone();
            tokio::select! {
                () = server.tell(tell) => {}
                // No one listens any more.
                () = gone.closed() => {}
            }
        });
        told
    }

    async fn tell(self, tell: mpsc::Sender<Vec<list::Listing>>) {
        let computer = self.computer.clone();
        // No disk has the empty name. So one listing at a time looks which there are, however many are asked for.
        let turn = self.turn("").lock_owned().await;
        let known = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            computer.disks()
        });
        let known = known
            .await
            .unwrap_or_else(|_| Err("the listing failed".to_owned()));
        let last = match known {
            Ok(known) => {
                let mut reads = tokio::task::JoinSet::new();
                for known in known {
                    reads.spawn(self.clone().read(known));
                }
                while let Some(disk) = reads.join_next().await {
                    if let Ok(disk) = disk
                        && tell.send(said(disk)).await.is_err()
                    {
                        return;
                    }
                }
                list::Listing::Listed
            }
            Err(why) => disks::Unlisted {
                reason: cut(&why, 1024),
            }
            .into(),
        };
        // If no one listens any more, no one is to be told.
        let _ = tell.send(vec![last]).await;
    }

    fn turn(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        turns.entry(name.to_owned()).or_default().clone()
    }

    async fn read(self, known: Known) -> Disk {
        let (computer, asked) = (self.computer.clone(), known.clone());
        let turn = self.turn(&known.name);
        let read = async {
            let turn = turn.lock_owned().await;
            let read = tokio::task::spawn_blocking(move || {
                let _turn = turn;
                look(&*computer, asked)
            });
            read.await
                .unwrap_or_else(|_| Err("reading it failed".to_owned()))
        };
        let read = tokio::time::timeout(PATIENCE, read).await;
        let read = read.unwrap_or_else(|_| Err("it doesn't answer".to_owned()));
        let looked = read.unwrap_or_else(|why| Looked {
            known,
            has: Has::Whole(Holds::Unread(why)),
            also: None,
            marks: Vec::new(),
        });
        disk(looked)
    }
}

#[cfg(target_os = "linux")]
impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

struct Looked {
    known: Known,
    has: Has,
    also: Option<Holds>,
    /// The identifiers of what is on it.
    marks: Vec<u8>,
}

/// Adds what the system doesn't name, but has a part or the disk. A disk whose part is in use is never free itself, which says no more.
fn hold(computer: &dyn Computer, known: &mut Known) {
    for part in &mut known.parts {
        if part.uses.is_empty() && computer.is_held(&part.name) {
            part.uses.push(Use::Held);
        }
    }
    let used = known.parts.iter().any(|part| !part.uses.is_empty());
    if !used && known.uses.is_empty() && computer.is_held(&known.name) {
        known.uses.push(Use::Held);
    }
}

fn look(computer: &dyn Computer, mut known: Known) -> Result<Looked, String> {
    hold(computer, &mut known);
    let why = |error: std::io::Error| words(&error);
    let disk = computer.open(&known.name).map_err(why)?;
    let disk = &*disk;
    let (kind, entries) = match table::read(disk, known.sector).map_err(why)? {
        table::Table::Gpt(entries) => (Table::Gpt, entries),
        table::Table::Mbr(entries) => (Table::Mbr, entries),
        table::Table::Missized(sector, entries) => return Ok(missized(known, sector, &entries)),
        table::Table::None => {
            let (found, marks) = holds::read(disk).map_err(why)?;
            let has = Has::Whole(found);
            return Ok(Looked {
                known,
                has,
                also: None,
                marks,
            });
        }
    };
    // An MBR doesn't say how large its sectors are. What the parts have can tell.
    if kind == Table::Mbr && !makes_sense(disk, &entries) {
        for other in table::SECTORS {
            if other != known.sector
                && let Ok(table::Table::Mbr(others)) = table::read(disk, other)
                && makes_sense(disk, &others)
            {
                return Ok(missized(known, other, &others));
            }
        }
    }
    let (also, marks) = holds::whole(disk).map_err(why)?.unzip();
    let mut marks = marks.unwrap_or_default();
    let free = table::free(&entries, disk.length());
    let mut spaces: Vec<_> = free
        .into_iter()
        .map(|(start, length)| (start, Space::Free { start, length }))
        .collect();
    for entry in entries {
        let (found, ident) = holds::read(&part_of(disk, &entry))
            .unwrap_or_else(|error| (Holds::Unread(words(&error)), Vec::new()));
        marks.extend([entry.marks, ident].concat());
        let uses = known.parts.iter().find(|part| part.start == entry.start);
        let part = Part {
            number: entry.number,
            name: entry.name,
            start: entry.start,
            length: entry.length,
            holds: found,
            uses: uses.map(|part| part.uses.clone()).unwrap_or_default(),
        };
        spaces.push((entry.start, Space::Part(part)));
    }
    spaces.sort_by_key(|(start, _)| *start);
    let spaces = spaces.into_iter().map(|(_, space)| space).collect();
    let has = Has::Parts(kind, spaces);
    Ok(Looked {
        known,
        has,
        also,
        marks,
    })
}

fn part_of<'a>(disk: &'a dyn Bytes, entry: &table::Entry) -> Within<'a> {
    // A table can say more than the disk has.
    let length = entry.length.min(disk.length() - entry.start);
    Within {
        disk,
        start: entry.start,
        length,
    }
}

/// Whether anything is known on one of these parts, if there are any.
fn makes_sense(disk: &dyn Bytes, entries: &[table::Entry]) -> bool {
    let known = |entry| match holds::read(&part_of(disk, entry)) {
        Ok((holds, _)) => !matches!(holds, Holds::Empty | Holds::Unknown),
        Err(_) => false,
    };
    entries.iter().any(known)
}

fn missized(known: Known, sector: u64, entries: &[table::Entry]) -> Looked {
    let marks = entries.iter().flat_map(|entry| {
        let place = [entry.number, entry.start, entry.length].map(u64::to_le_bytes);
        [place.as_flattened(), &entry.marks].concat()
    });
    Looked {
        marks: marks.collect(),
        known,
        has: Has::Missized(sector),
        also: None,
    }
}

/// Why the system would not do something, without its number for it.
pub(crate) fn words(error: &std::io::Error) -> String {
    let said = error.to_string();
    said.split(" (os error").next().unwrap_or(&said).to_owned()
}

fn disk(looked: Looked) -> Disk {
    let Looked {
        known,
        has,
        also,
        marks,
    } = looked;
    let mut uses = known.uses;
    // The system can have parts that aren't in the table, or not any more. What uses those uses the disk.
    let listed = |start: u64| match &has {
        Has::Parts(_, spaces) => spaces
            .iter()
            .any(|space| matches!(space, Space::Part(part) if part.start == start)),
        _ => false,
    };
    let others = known.parts.into_iter().filter(|part| !listed(part.start));
    uses.extend(others.flat_map(|part| part.uses));
    let mut disk = Disk {
        name: known.name,
        model: known.model,
        serial: known.serial,
        attached: known.attached,
        length: known.length,
        sector: known.sector,
        removable: known.removable,
        read_only: known.read_only,
        has,
        also,
        uses,
        etag: Etag([0; 32]),
    };
    disk.etag = etag(&disk, &marks);
    disk
}

/// Made from what the listing says of the disk but for what changes while it is used, and from the identifiers of what is on it.
fn etag(disk: &Disk, marks: &[u8]) -> Etag {
    let still = |holds: &Holds| match holds {
        Holds::Filesystem { kind, name, .. } => format!("{kind:?} {name:?}"),
        // Its words can be others for one and the same disk.
        Holds::Unread(_) => "unread".to_owned(),
        other => format!("{other:?}"),
    };
    let has = match &disk.has {
        Has::Whole(holds) => still(holds),
        Has::Missized(sector) => format!("missized {sector}"),
        Has::Parts(table, spaces) => {
            let each = spaces.iter().filter_map(|space| match space {
                Space::Part(part) => Some(format!(
                    "{} {:?} {} {} {}",
                    part.number,
                    part.name,
                    part.start,
                    part.length,
                    still(&part.holds)
                )),
                Space::Free { .. } => None,
            });
            format!("{table:?} {:?} {:?}", disk.also, each.collect::<Vec<_>>())
        }
    };
    let which = format!(
        "{:?} {:?} {} {} {has}",
        disk.model, disk.serial, disk.length, disk.sector
    );
    Etag(
        Sha256::new()
            .chain_update(which)
            .chain_update(marks)
            .finalize()
            .into(),
    )
}

/// `text`, as far as a field of `most` bytes has room for it.
fn cut(text: &str, most: usize) -> String {
    text[..text.floor_char_boundary(most)].to_owned()
}

/// The messages that say all of a disk.
fn said(disk: Disk) -> Vec<list::Listing> {
    let mut said: Vec<list::Listing> = vec![
        disks::Disk {
            name: cut(&disk.name, 256),
            model: cut(&disk.model, 256),
            serial: cut(&disk.serial, 256),
            attached: cut(&disk.attached, 64),
            length: disk.length,
            sector: disk.sector,
            removable: disk.removable,
            read_only: disk.read_only,
            etag: disk.etag.0,
        }
        .into(),
    ];
    let uses = |uses: Vec<Use>| uses.into_iter().map(using);
    let spaces = match disk.has {
        Has::Whole(holds) => {
            said.push(holding(holds));
            Vec::new()
        }
        Has::Missized(sector) => {
            said.push(disks::Missized { sector }.into());
            Vec::new()
        }
        Has::Parts(table, spaces) => {
            said.push(match table {
                Table::Gpt => list::Listing::Gpt,
                Table::Mbr => list::Listing::Mbr,
            });
            said.extend(disk.also.map(holding));
            spaces
        }
    };
    said.extend(uses(disk.uses));
    for space in spaces {
        match space {
            Space::Free { start, length } => said.push(disks::Free { start, length }.into()),
            Space::Part(part) => {
                let name = cut(&part.name, 256);
                let (number, start, length) = (part.number, part.start, part.length);
                said.push(
                    disks::Part {
                        number,
                        name,
                        start,
                        length,
                    }
                    .into(),
                );
                said.push(holding(part.holds));
                said.extend(uses(part.uses));
            }
        }
    }
    said.push(list::Listing::Read);
    said
}

fn holding(holds: Holds) -> list::Listing {
    match holds {
        Holds::Filesystem { kind, name, used } => disks::Filesystem {
            kind: cut(&kind, 32),
            name: cut(&name, 1024),
            counted: used.is_some(),
            used: used.unwrap_or_default(),
        }
        .into(),
        Holds::Swap { asleep } => disks::Swap { asleep }.into(),
        Holds::Encrypted(kind) => disks::Encrypted {
            kind: cut(&kind, 32),
        }
        .into(),
        Holds::Member(kind) => disks::Member {
            kind: cut(&kind, 32),
        }
        .into(),
        Holds::Empty => list::Listing::Empty,
        Holds::Unknown => list::Listing::Unknown,
        Holds::Unread(why) => disks::Unread {
            reason: cut(&why, 1024),
        }
        .into(),
    }
}

fn using(by: Use) -> list::Listing {
    match by {
        Use::Mounted(at) => disks::Mounted { at: cut(&at, 4096) }.into(),
        Use::Swap => list::Listing::Swapping,
        Use::Under(device) => disks::Under {
            device: cut(&device, 256),
        }
        .into(),
        Use::Held => list::Listing::Held,
        Use::Open(program) => disks::Open {
            program: cut(&program, 256),
        }
        .into(),
    }
}

/// Answers one request for the disks.
struct Lister(
    mpsc::Receiver<Vec<list::Listing>>,
    std::vec::IntoIter<list::Listing>,
);

impl Source<list::Listing> for Lister {
    fn next(&mut self) -> Answer<'_, list::Listing> {
        Box::pin(async move {
            loop {
                if let Some(next) = self.1.next() {
                    return Ok(next);
                }
                self.1 = self.0.recv().await.ok_or_else(Failed::default)?.into_iter();
            }
        })
    }
}
