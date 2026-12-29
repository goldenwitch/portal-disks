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
    /// The parts that the system has of it, each with its start and what has it in use.
    pub(crate) parts: Vec<(u64, Vec<Use>)>,
}

/// The computer whose disks they are. Its calls can block.
pub(crate) trait Computer: Send + Sync + 'static {
    fn disks(&self) -> Result<Vec<Known>, String>;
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
    fn list(&self) -> mpsc::Receiver<Vec<list::Listing>> {
        let (tell, told) = mpsc::channel(1);
        let server = self.clone();
        tokio::spawn(async move {
            let computer = server.computer.clone();
            let known = tokio::task::spawn_blocking(move || computer.disks()).await;
            let known = known.unwrap_or_else(|_| Err("the listing failed".to_owned()));
            let last = match known {
                Ok(known) => {
                    let mut reads = tokio::task::JoinSet::new();
                    for known in known {
                        reads.spawn(server.clone().read(known));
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
        });
        told
    }

    async fn read(self, known: Known) -> Disk {
        let (computer, asked) = (self.computer.clone(), known.clone());
        let turn = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            turns.entry(known.name.clone()).or_default().clone()
        };
        let read = async {
            let turn = turn.lock_owned().await;
            let read = tokio::task::spawn_blocking(move || {
                let _turn = turn;
                look(&*computer, &asked)
            });
            read.await
                .unwrap_or_else(|_| Err("reading it failed".to_owned()))
        };
        let read = tokio::time::timeout(PATIENCE, read).await;
        let read = read.unwrap_or_else(|_| Err("it doesn't answer".to_owned()));
        let (has, marks) = read.unwrap_or_else(|why| (Has::Whole(Holds::Unread(why)), Vec::new()));
        disk(known, has, &marks)
    }
}

#[cfg(target_os = "linux")]
impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

/// What a disk has on it, and the identifiers of that.
type Looked = (Has, Vec<u8>);

fn look(computer: &dyn Computer, known: &Known) -> Result<Looked, String> {
    let why = |error: std::io::Error| words(&error);
    let disk = computer.open(&known.name).map_err(why)?;
    let disk = &*disk;
    if let Some((found, marks)) = holds::whole(disk).map_err(why)? {
        return Ok((Has::Whole(found), marks));
    }
    let (kind, entries) = match table::read(disk, known.sector).map_err(why)? {
        table::Table::Gpt(entries) => (Table::Gpt, entries),
        table::Table::Mbr(entries) => (Table::Mbr, entries),
        table::Table::Missized(sector) => return Ok((Has::Missized(sector), Vec::new())),
        table::Table::None => {
            let (found, marks) = holds::read(disk).map_err(why)?;
            return Ok((Has::Whole(found), marks));
        }
    };
    let mut marks = Vec::new();
    let free = table::free(&entries, disk.length());
    let mut spaces: Vec<_> = free
        .into_iter()
        .map(|(start, length)| (start, Space::Free { start, length }))
        .collect();
    for entry in entries {
        // A table can say more than the disk has.
        let there = entry.length.min(disk.length() - entry.start);
        let part = Within {
            disk,
            start: entry.start,
            length: there,
        };
        let (found, ident) =
            holds::read(&part).unwrap_or_else(|error| (Holds::Unread(words(&error)), Vec::new()));
        marks.extend([entry.marks, ident].concat());
        let uses = known.parts.iter().find(|(start, _)| *start == entry.start);
        let part = Part {
            number: entry.number,
            name: entry.name,
            start: entry.start,
            length: entry.length,
            holds: found,
            uses: uses.map(|(_, uses)| uses.clone()).unwrap_or_default(),
        };
        spaces.push((entry.start, Space::Part(part)));
    }
    spaces.sort_by_key(|(start, _)| *start);
    let spaces = spaces.into_iter().map(|(_, space)| space).collect();
    Ok((Has::Parts(kind, spaces), marks))
}

/// Why the system would not do something, without its number for it.
pub(crate) fn words(error: &std::io::Error) -> String {
    let said = error.to_string();
    said.split(" (os error").next().unwrap_or(&said).to_owned()
}

fn disk(known: Known, has: Has, marks: &[u8]) -> Disk {
    let mut uses = known.uses;
    // The system can have parts that aren't in the table, or not any more. What uses those uses the disk.
    let listed = |start: u64| match &has {
        Has::Parts(_, spaces) => spaces
            .iter()
            .any(|space| matches!(space, Space::Part(part) if part.start == start)),
        _ => false,
    };
    let others = known.parts.into_iter().filter(|(start, _)| !listed(*start));
    uses.extend(others.flat_map(|(_, uses)| uses));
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
        uses,
        etag: Etag([0; 32]),
    };
    disk.etag = etag(&disk, marks);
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
            format!("{table:?} {:?}", each.collect::<Vec<_>>())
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
