// SPDX-License-Identifier: BUSL-1.1
//! The computer that has the disks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use contracts_behaviors::Failed;
use contracts_behaviors::typed::{Answer, Source};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::bytes::{Bytes, Within};
use crate::change::{Change, Format, Target, Why};
use crate::changer::{Changer, Protects};
use crate::disk::{Disk, Etag, Has, Holds, Part, Space, Table, Use};
use crate::disks::{self, list};
use crate::engine::Device;
use crate::journal::{Journal, Name};
use crate::later::cut;
use crate::view::{InUse, View};
use crate::{holds, serving, table};

/// The server's bindings for one session, which the application passes with its own.
pub type ServerBindings = disks::server::Bindings<
    (),
    (),
    (),
    crate::serving::Taking,
    Arc<[u8]>,
    (),
    crate::serving::Looking,
    crate::serving::Ranging,
    (),
    (),
    (),
>;

/// The most bytes that are held back in memory, unless the application says otherwise.
const MOST: u64 = 512 << 20;

/// A change that is under way.
#[derive(Clone, Debug)]
pub struct UnderWay {
    pub name: Name,
    pub target: Target,
    pub change: Change,
    /// How many bytes are done, and of how many, which is 0 if that isn't known.
    pub done: u64,
    pub of: u64,
}

/// How long a disk has to be read. One that takes longer is listed as not read.
const PATIENCE: Duration = Duration::from_secs(20);

/// How long files have to be closed before a restart.
const TO_CLOSE: Duration = Duration::from_secs(10);

/// How long it can take to find out whether a Windows is asleep on a disk. A listing is good without it, and says then that it can't tell.
const TO_WAKE: Duration = Duration::from_secs(5);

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
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct KnownPart {
    pub(crate) name: String,
    pub(crate) number: u64,
    pub(crate) start: u64,
    pub(crate) length: u64,
    pub(crate) uses: Vec<Use>,
}

impl Known {
    /// Whether it is the disk that a change is for, however it was changed in between.
    pub(crate) fn is(&self, target: &Target) -> bool {
        let (model, serial) = (self.model.as_str(), self.serial.as_str());
        (model, serial, self.length) == (&target.model, &target.serial, target.length)
    }
}

/// The computer whose disks they are. Its calls can block.
pub(crate) trait Computer: Send + Sync + 'static {
    fn disks(&self) -> Result<Vec<Known>, String>;
    /// Whether something has a disk or a part for itself.
    fn is_held(&self, name: &str) -> bool;
    fn open(&self, name: &str) -> std::io::Result<Box<dyn Bytes>>;
    /// Opens a disk to change it.
    fn to_change(&self, name: &str) -> std::io::Result<Arc<dyn Device>>;
    /// Has a disk, or the part of it that starts at `part`, for the library alone until what this gives is dropped.
    fn claim(&self, name: &str, part: Option<u64>) -> std::io::Result<Box<dyn Send>>;
    /// Whether a folder is on a disk, as far as the system says.
    fn has(&self, name: &str, folder: &std::path::Path) -> bool;
    /// Has the system see a disk's parts as they are now, and says whether it does.
    fn take_up(&self, name: &str) -> bool;
    /// Opens the filesystem of `kind` that is in `file`, in the new folder `at`, until what this gives is dropped.
    fn mount(&self, file: &Path, kind: &str, with: &str, at: &Path) -> Result<Box<dyn Send>, Why>;
}

impl Disk {
    /// Has the application say what it protects.
    pub(crate) fn protect(&mut self, protects: &Protects) {
        let of = |disk: &Disk, part| protects(disk, part);
        let whys: Vec<_> = self.parts().map(|part| of(self, Some(part))).collect();
        let why = of(self, None);
        if let Has::Parts(_, spaces) = &mut self.has {
            let parts = spaces.iter_mut().filter_map(|space| match space {
                Space::Part(part) => Some(part),
                Space::Free { .. } => None,
            });
            parts.zip(whys).for_each(|(part, why)| part.protected = why);
        }
        self.protected = why;
    }
}

/// A disk as a listing has it. Views of it are shown in `among`. Once `stop` is set, it no longer finds out whether a Windows is asleep there.
pub(crate) fn listed(
    computer: &dyn Computer,
    known: Known,
    among: &Path,
    stop: &AtomicBool,
) -> Disk {
    let unread = known.clone();
    let views = Views {
        among,
        stop,
        until: None,
    };
    disk(look(computer, known, &views).unwrap_or_else(|why| Looked::unread(unread, why)))
}

/// Lets clients see and change this computer's disks. One serves every session.
#[derive(Clone)]
pub struct Server {
    computer: Arc<dyn Computer>,
    changer: Arc<Changer>,
    protects: Protects,
    most: u64,
    among: PathBuf,
    /// A turn at each disk, by its name. A read that has begun goes on though no one waits for it, so one that
    /// doesn't answer would otherwise take up a thread for every listing.
    pub(crate) turns: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl Server {
    /// The computer that this program runs on. It needs root, to read the disks. Without Linux, a listing fails and says why, and no disk
    /// can be changed.
    #[must_use]
    pub fn new() -> Self {
        #[cfg(target_os = "linux")]
        return Self::at("/");
        #[cfg(not(target_os = "linux"))]
        Self::of(crate::elsewhere::Elsewhere)
    }

    /// The computer whose `/sys`, `/proc` and `/dev` are under `root`, on Linux alone. It is for an application's tests, over disks that are
    /// files: [the docs](https://github.com/goldenwitch/portal-disks/blob/main/docs/change-the-disks.md#test-your-application) say what has to
    /// be there. What is at `dev/<name>` is really written to. Another root can't stand for a live system, as a container's for its
    /// host: what has its disks in use couldn't be told.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self::of(crate::linux::Linux::at(root))
    }

    pub(crate) fn of(computer: impl Computer) -> Self {
        Self::with(
            Arc::new(computer),
            Arc::new(|_, _| None),
            MOST,
            std::env::temp_dir(),
        )
    }

    pub(crate) fn with(
        computer: Arc<dyn Computer>,
        protects: Protects,
        most: u64,
        among: PathBuf,
    ) -> Self {
        let changer = Changer::new(computer.clone(), protects.clone(), most, among.clone());
        Self {
            computer,
            changer: Arc::new(changer),
            protects,
            most,
            among,
            turns: Arc::default(),
        }
    }

    /// Asks `protects` before each change whether the disk, and then the part if it is to one, may be changed. It says why if not.
    /// This is for before the first session.
    #[must_use]
    pub fn protecting(
        self,
        protects: impl Fn(&Disk, Option<&Part>) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self::with(self.computer, Arc::new(protects), self.most, self.among)
    }

    /// Holds back `most` bytes at most, in memory. A resize that has to hold back more isn't done. It is 512 MiB otherwise. This is for before the first
    /// session.
    #[must_use]
    pub fn holding(self, most: u64) -> Self {
        Self::with(self.computer, self.protects, most, self.among)
    }

    /// Attaches the journal, in place of any before it. No change is made without one.
    pub fn attach(&self, journal: impl Journal + 'static) {
        self.changer.attach(Some(Arc::new(journal)));
    }

    /// Goes on without a journal, as once the session that it was reached by is over. Changes that are under way wait for the next.
    pub fn detach(&self) {
        self.changer.attach(None);
    }

    /// The changes that are under way, to tell a person what a restart would cut off.
    #[must_use]
    pub fn under_way(&self) -> Vec<UnderWay> {
        let works = self.changer.under_way().into_iter().map(|(name, work)| {
            let (done, of) = work.progress();
            UnderWay {
                name,
                target: work.target.clone(),
                change: work.change.clone(),
                done,
                of,
            }
        });
        works.collect()
    }

    /// Begins no change any more, stops those that can be stopped, and closes the files that clients have open. It returns once nothing is
    /// under way, so that the computer can restart.
    pub async fn close(&self) {
        self.changer.close();
        let looks = self.changer.looks().clone();
        let closing = looks.into_iter().map(|look| {
            let changer = self.changer.clone();
            tokio::task::spawn_blocking(move || changer.looked(&look))
        });
        let closing: Vec<_> = closing.collect();
        // One on a disk that doesn't answer can't be closed, and keeps no computer from restarting.
        let _ = tokio::time::timeout(TO_CLOSE, async {
            for closes in closing {
                let _ = closes.await;
            }
        })
        .await;
        while !self.changer.under_way().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Takes changes again, if the computer didn't restart after all.
    pub fn open(&self) {
        self.changer.open();
    }

    /// Its bindings, which the application passes with its own as it starts its side.
    #[must_use]
    pub fn bindings(&self) -> ServerBindings {
        let server = self.clone();
        let kinds = serving::kinds(&self.changer);
        disks::server::Bindings {
            change: kinds.change,
            changes: kinds.changes,
            erase: kinds.erase,
            image: kinds.image,
            keep: kinds.keep,
            look: kinds.look,
            range: kinds.range,
            recall: kinds.recall,
            settle: kinds.settle,
            which: kinds.which,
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
            let among = self.among.clone();
            let read = tokio::task::spawn_blocking(move || {
                let _turn = turn;
                let views = Views {
                    among: &among,
                    stop: &AtomicBool::new(false),
                    until: Some(Instant::now() + TO_WAKE),
                };
                look(&*computer, asked, &views)
            });
            read.await
                .unwrap_or_else(|_| Err("reading it failed".to_owned()))
        };
        let read = tokio::time::timeout(PATIENCE, read).await;
        let read = read.unwrap_or_else(|_| Err("it doesn't answer".to_owned()));
        let looked = read.unwrap_or_else(|why| Looked::unread(known, why));
        let mut disk = disk(looked);
        disk.protect(&self.protects);
        disk
    }
}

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

impl Looked {
    fn unread(known: Known, why: String) -> Self {
        Self {
            known,
            has: Has::Whole(Holds::Unread(why)),
            also: None,
            marks: Vec::new(),
        }
    }
}

/// Adds what the system doesn't name, but has a part or the disk. A disk whose part is in use is never free itself, which says no more.
pub(crate) fn hold(computer: &dyn Computer, known: &mut Known) {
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

/// A disk that is only looked at. What a tool writes to a view of it is held back, and goes nowhere.
pub(crate) struct ReadOnly(pub(crate) Arc<dyn Bytes>);

impl Bytes for ReadOnly {
    fn length(&self) -> u64 {
        self.0.length()
    }
    fn read_at(&self, into: &mut [u8], at: u64) -> std::io::Result<()> {
        self.0.read_at(into, at)
    }
}

impl Device for ReadOnly {
    fn write_at(&self, _: &[u8], _: u64) -> std::io::Result<()> {
        Err(std::io::ErrorKind::ReadOnlyFilesystem.into())
    }
    fn keep(&self) -> std::io::Result<()> {
        Ok(())
    }
    fn read_back(&self, into: &mut [u8], at: u64) -> std::io::Result<()> {
        self.0.read_at(into, at)
    }
}

/// Where a disk is shown to a tool that is to tell whether a Windows is asleep there, and what ends the wait for it.
struct Views<'a> {
    among: &'a Path,
    stop: &'a AtomicBool,
    until: Option<Instant>,
}

impl Views<'_> {
    /// Has the tool for it tell whether a Windows is asleep on an NTFS filesystem.
    fn wake(&self, holds: &mut Holds, disk: &Arc<dyn Bytes>, place: (u64, u64)) {
        let Holds::Filesystem { kind, asleep, .. } = holds else {
            return;
        };
        if kind != "ntfs" {
            return;
        }
        let disk = Arc::new(ReadOnly(disk.clone()));
        let Ok(view) = View::of(disk, place, InUse::all(), MOST, self.among) else {
            return;
        };
        let ends = AtomicBool::new(false);
        *asleep = std::thread::scope(|threads| {
            let told = threads.spawn(|| Format::is_asleep(&view.file(), &ends).ok());
            while !told.is_finished() {
                let is_late = self.until.is_some_and(|until| Instant::now() >= until);
                if is_late || self.stop.load(Ordering::Relaxed) {
                    ends.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            told.join().ok().flatten()
        });
        // The tool takes a disk that can't be read for one with nothing on it.
        if view.failed().is_some() {
            *asleep = None;
        }
    }
}

/// Reads what is on a disk. Whether a Windows is asleep there is found out by `views`.
fn look(computer: &dyn Computer, mut known: Known, views: &Views) -> Result<Looked, String> {
    hold(computer, &mut known);
    let why = |error: std::io::Error| words(&error);
    let whole: Arc<dyn Bytes> = computer.open(&known.name).map_err(why)?.into();
    let disk = &*whole;
    let (kind, entries) = match table::read(disk, known.sector).map_err(why)? {
        table::Table::Gpt(entries) => (Table::Gpt, entries),
        table::Table::Mbr(entries) => (Table::Mbr, entries),
        table::Table::Missized(sector, entries) => return Ok(missized(known, sector, &entries)),
        table::Table::None => {
            let (mut found, marks) = holds::read(disk).map_err(why)?;
            views.wake(&mut found, &whole, (0, disk.length()));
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
        let part = part_of(disk, &entry);
        let (mut found, ident) =
            holds::read(&part).unwrap_or_else(|error| (Holds::Unread(words(&error)), Vec::new()));
        views.wake(&mut found, &whole, (part.start, part.length));
        marks.extend([entry.marks, ident].concat());
        let uses = known.parts.iter().find(|part| part.start == entry.start);
        let part = Part {
            number: entry.number,
            name: entry.name,
            start: entry.start,
            length: entry.length,
            holds: found,
            uses: uses.map(|part| part.uses.clone()).unwrap_or_default(),
            protected: None,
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
        protected: None,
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
    let protected = |why: Option<String>| {
        why.map(|why| {
            disks::Protected {
                reason: cut(&why, 1024),
            }
            .into()
        })
    };
    said.extend(protected(disk.protected));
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
                said.extend(protected(part.protected));
            }
        }
    }
    said.push(list::Listing::Read);
    said
}

fn holding(holds: Holds) -> list::Listing {
    match holds {
        Holds::Filesystem {
            kind,
            name,
            used,
            asleep,
        } => disks::Filesystem {
            kind: cut(&kind, 32),
            name: cut(&name, 1024),
            counted: used.is_some(),
            used: used.unwrap_or_default(),
            told: asleep.is_some(),
            asleep: asleep.unwrap_or_default(),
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
        Holds::CutOff(name) => disks::Noted { change: name.0 }.into(),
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
