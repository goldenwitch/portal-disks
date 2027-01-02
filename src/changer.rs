// SPDX-License-Identifier: BUSL-1.1
//! Makes changes on the server: checks each, prepares it or erases, and goes on with one that was cut off.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};

use crate::change::{Change, CutOff, Fields, Outcome, Target, Why, field};
use crate::disk::{Disk, Has, Holds, Part, Use};
use crate::edit::Gpt;
use crate::engine::{
    self, Device, Erasing, Far, Piece, Record, STRETCH, State, Step, Stopped, Way, tell,
};
use crate::journal::{Journal, Name};
use crate::look::{Look, Opened};
use crate::server::{Computer, listed, words};
use crate::serving::channel;
use crate::tools::Refused;
use crate::view::{BLOCK, Failed, InUse, View};
use crate::{Format, holds, table};

const MIB: u64 = 1 << 20;

/// How long something that has a disk in use can take to leave it, before a change is refused.
const PASSING: Duration = Duration::from_secs(2);

/// How long to wait before a journal that can't be reached is tried again.
const AGAIN: Duration = Duration::from_millis(200);

/// Says why a disk, or a part of it, isn't to be changed.
pub(crate) type Protects = Arc<dyn Fn(&Disk, Option<&Part>) -> Option<String> + Send + Sync>;

/// A piece of a disk image.
pub(crate) enum Fed {
    /// From this place in it on.
    Bytes(u64, Vec<u8>),
    /// That was all of it, up to this place.
    All(u64),
    /// It isn't the one that the disk has the start of.
    Other,
    /// No more of it can be had.
    Gone,
}

/// The stretches of a disk image that are there: where each ends, and its digest.
pub(crate) type Stretches = Arc<[(u64, [u8; 32])]>;

/// A change that is under way, or whose outcome is waited for.
pub(crate) struct Work {
    pub(crate) target: Target,
    pub(crate) change: Change,
    stop: AtomicBool,
    /// Whether a journal can have anything of it.
    begun: AtomicBool,
    /// How many bytes are done, and of how many, as far as that is known.
    done: AtomicU64,
    of: AtomicU64,
    /// How much a format may have written over, once it may.
    most: AtomicU64,
    /// What is there of a disk image, once the rest is wanted.
    pub(crate) wants: watch::Sender<Option<Stretches>>,
    pub(crate) outcome: watch::Sender<Option<Outcome>>,
    /// Where a disk image is given, and where it is taken by the one that writes it.
    pub(crate) feed: mpsc::Sender<Fed>,
    fed: Mutex<mpsc::Receiver<Fed>>,
    /// Whether someone gives the disk image. No one else can go on with it, who could have another.
    is_fed: AtomicBool,
}

impl Work {
    pub(crate) fn new(target: Target, change: Change) -> Self {
        let (feed, fed) = channel();
        Self {
            feed,
            fed: Mutex::new(fed),
            is_fed: AtomicBool::new(false),
            target,
            change,
            stop: AtomicBool::new(false),
            begun: AtomicBool::new(false),
            done: AtomicU64::new(0),
            of: AtomicU64::new(0),
            most: AtomicU64::new(0),
            wants: watch::Sender::new(None),
            outcome: watch::Sender::new(None),
        }
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        // One that waits for a disk image looks only when something comes. If there is no room, something does.
        let _ = self.feed.try_send(Fed::Gone);
    }

    /// Says what came of it, and takes no more of a disk image.
    fn end(&self, outcome: Outcome) {
        self.fed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close();
        self.outcome.send_replace(Some(outcome));
    }

    /// Has the disk image given by the one who asks, and says whether that is the first.
    pub(crate) fn is_first_fed(&self) -> bool {
        !self.is_fed.swap(true, Ordering::Relaxed)
    }

    pub(crate) fn is_fed(&self) -> bool {
        self.is_fed.load(Ordering::Relaxed)
    }

    /// Whether this is that change, to a disk that can have been changed since.
    fn is_of(&self, target: &Target, change: &Change) -> bool {
        self.target.is_same(target) && self.change == *change
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub(crate) fn progress(&self) -> (u64, u64) {
        (
            self.done.load(Ordering::Relaxed),
            self.of.load(Ordering::Relaxed),
        )
    }
}

/// What is known of a change by its name.
pub(crate) enum ByName {
    Work(Arc<Work>),
    Over(Outcome),
    None,
}

pub(crate) struct Changer {
    computer: Arc<dyn Computer>,
    journal: Mutex<Option<Arc<dyn Journal>>>,
    protects: Protects,
    /// The most bytes to hold back.
    most: u64,
    /// Where views are shown.
    among: PathBuf,
    works: Mutex<HashMap<Name, Arc<Work>>>,
    /// Held while a change is taken on or forgotten, and while one that no one works on is looked for in the journal. So none of these
    /// goes by what another changes.
    settling: Mutex<()>,
    /// Nothing new is begun once the computer is to restart.
    closing: AtomicBool,
    /// The ranges that are worked out now, each of which has its part for itself.
    ranges: Mutex<Vec<Arc<Work>>>,
    /// The files that are open, or about to be.
    looks: Mutex<Vec<Arc<Look>>>,
}

/// How a change that went no further is left.
enum End {
    Not(Why),
    Cut(Why),
    /// The journal can have been told that it is ready.
    Unknown(Why),
}

impl From<Why> for End {
    fn from(why: Why) -> Self {
        Self::Not(why)
    }
}

impl From<Stopped> for Why {
    fn from(stopped: Stopped) -> Self {
        match stopped {
            Stopped::Journal(error) => Self::Journal(words(&error)),
            Stopped::Disk { error, at } => Self::Disk {
                at,
                said: words(&error),
            },
            Stopped::Disturbed { at } => Self::Disturbed { at },
            Stopped::Differs { at } => Self::Differs { at },
        }
    }
}

impl From<Refused> for Why {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Asleep => Self::Asleep,
            Refused::Unchecked => Self::Unchecked,
            Refused::Failed(said) => Self::Tool(said),
            Refused::Missing(tool) => Self::Missing(tool),
            Refused::Stopped => Self::Stopped,
        }
    }
}

impl From<Failed> for Why {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::Disk { error, at } => Self::Disk {
                at,
                said: words(&error),
            },
            Failed::TooMuch => Self::TooMuch,
        }
    }
}

pub(crate) fn disk_failed(error: &io::Error) -> Why {
    Why::Disk {
        at: 0,
        said: words(error),
    }
}

/// The journal that is attached now, tried again for as long as it can't be reached.
struct Patient<'a> {
    changer: &'a Changer,
    /// Gives up once this is set, or once the computer is to restart.
    until: Option<&'a AtomicBool>,
    /// The journal that is known to have the change's records so far.
    has_it: Mutex<Option<Arc<dyn Journal>>>,
}

impl<'a> Patient<'a> {
    fn new(changer: &'a Changer, until: Option<&'a AtomicBool>) -> Self {
        Self {
            changer,
            until,
            has_it: Mutex::default(),
        }
    }

    /// Another journal can have been attached since. A record that is added to one without those before it would be lost.
    fn has_the_rest(
        &self,
        journal: &Arc<dyn Journal>,
        change: Name,
        record: &[u8],
    ) -> io::Result<()> {
        let mut has_it = self.has_it.lock().unwrap_or_else(PoisonError::into_inner);
        let is_known = has_it
            .as_ref()
            .is_some_and(|known| Arc::ptr_eq(known, journal));
        if !is_known && !Record::is_first(record) && journal.records(change)?.is_empty() {
            return Err(io::Error::other(
                "it isn't the journal that the change was begun in",
            ));
        }
        *has_it = Some(journal.clone());
        Ok(())
    }

    fn with<T>(&self, ask: impl Fn(&Arc<dyn Journal>) -> io::Result<T>) -> io::Result<T> {
        loop {
            let journal = self.changer.journal();
            let went = match &journal {
                Some(journal) => ask(journal),
                None => Err(io::Error::other("there is none")),
            };
            let stopped = self
                .until
                .is_some_and(|until| until.load(Ordering::Relaxed));
            let given_up = stopped || self.changer.closing.load(Ordering::Relaxed);
            if went.is_ok() || given_up {
                return went;
            }
            std::thread::sleep(AGAIN);
        }
    }
}

impl Journal for Patient<'_> {
    fn changes(&self) -> io::Result<Vec<Name>> {
        self.with(|journal| journal.changes())
    }
    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
        self.with(|journal| journal.records(change))
    }
    fn add(&self, change: Name, record: &[u8]) -> io::Result<()> {
        self.with(|journal| {
            self.has_the_rest(journal, change, record)?;
            journal.add(change, record)
        })
    }
    fn erase(&self, change: Name) -> io::Result<()> {
        self.with(|journal| journal.erase(change))
    }
}

/// What the journal has of what was asked for.
fn asked(target: &Target, change: &Change) -> Vec<u8> {
    let mut asked = Vec::new();
    field(&mut asked, &target.to_bytes());
    field(&mut asked, &change.to_bytes());
    asked
}

fn of_asked(asked: &[u8]) -> Option<(Target, Change)> {
    let mut asked = Fields(asked);
    let target = Target::from_bytes(&asked.bytes()?)?;
    Some((target, Change::from_bytes(&asked.bytes()?)?))
}

fn said(outcome: (bool, bool)) -> Vec<u8> {
    vec![u8::from(outcome.0), u8::from(outcome.1)]
}

fn said_why(why: &Why) -> Vec<u8> {
    let (code, text, at) = why.code();
    let mut to = Vec::new();
    field(&mut to, &code.to_le_bytes());
    field(&mut to, text.as_bytes());
    field(&mut to, &at.to_le_bytes());
    to
}

fn not_done(why: &Why) -> Record {
    Record::NotDone(said_why(why))
}

fn why_not(from: &[u8]) -> Why {
    let mut from = Fields(from);
    let why = (|| Why::of(from.number()?, from.text()?, from.number()?))();
    why.unwrap_or(Why::Stopped)
}

/// A disk that is to be changed, as it is now.
struct Found {
    /// What the system calls it.
    name: String,
    listed: Disk,
    disk: Arc<dyn Device>,
}

impl Changer {
    pub(crate) fn new(
        computer: Arc<dyn Computer>,
        protects: Protects,
        most: u64,
        among: PathBuf,
    ) -> Self {
        Self {
            computer,
            journal: Mutex::default(),
            protects,
            most,
            among,
            works: Mutex::default(),
            settling: Mutex::default(),
            closing: AtomicBool::new(false),
            ranges: Mutex::default(),
            looks: Mutex::default(),
        }
    }

    pub(crate) fn attach(&self, journal: Option<Arc<dyn Journal>>) {
        *self.journal.lock().unwrap_or_else(PoisonError::into_inner) = journal;
    }

    fn journal(&self) -> Option<Arc<dyn Journal>> {
        self.journal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn works(&self) -> MutexGuard<'_, HashMap<Name, Arc<Work>>> {
        self.works.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn work(&self, name: Name) -> Option<Arc<Work>> {
        self.works().get(&name).cloned()
    }

    /// What is under way, each by its name.
    pub(crate) fn under_way(&self) -> Vec<(Name, Arc<Work>)> {
        let works = self.works();
        let under_way = works
            .iter()
            .filter(|(_, work)| work.outcome.borrow().is_none());
        under_way
            .map(|(name, work)| (*name, work.clone()))
            .collect()
    }

    /// Begins nothing new, and stops what can be stopped.
    pub(crate) fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        self.under_way().iter().for_each(|(_, work)| work.stop());
    }

    /// The files that are open, or about to be.
    pub(crate) fn looks(&self) -> MutexGuard<'_, Vec<Arc<Look>>> {
        self.looks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens the files of a part for a client.
    pub(crate) fn look(&self, look: &Arc<Look>) -> Result<Opened, Why> {
        self.looks().push(look.clone());
        let went = self.wait_for_looks(look).and_then(|()| look.open(self));
        went.inspect_err(|_| self.looked(look))
    }

    /// Waits until each look on the same disk that no one wants any more has let go of its part, which takes a moment.
    fn wait_for_looks(&self, look: &Look) -> Result<(), Why> {
        let is_left = |other: &Arc<Look>| other.is_stopped() && other.target.is_same(&look.target);
        loop {
            if look.is_stopped() || self.closing.load(Ordering::Relaxed) {
                return Err(Why::Stopped);
            }
            if !self.looks().iter().any(is_left) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Closes what `look` opened, which can take a moment.
    pub(crate) fn looked(&self, look: &Arc<Look>) {
        look.close();
        // Nothing of it is left only now, so a change or another look there can begin.
        self.looks().retain(|other| !Arc::ptr_eq(other, look));
    }

    /// Whether files are open that are between these places on a disk.
    fn is_looked_at(&self, disk: &Disk, from: u64, to: u64) -> bool {
        let looks = self.looks();
        let mut looks = looks.iter().filter(|look| disk.is(&look.target));
        looks.any(|look| look.touches(from, to))
    }

    /// Whether a change to a disk is under way.
    pub(crate) fn is_changing(&self, disk: &Disk) -> bool {
        let under_way = self.under_way();
        under_way.iter().any(|(_, work)| disk.is(&work.target))
    }

    pub(crate) fn computer(&self) -> &dyn Computer {
        &*self.computer
    }

    /// Where views are shown, and files.
    pub(crate) fn among(&self) -> &std::path::Path {
        &self.among
    }

    pub(crate) fn open(&self) {
        self.closing.store(false, Ordering::Relaxed);
    }

    /// Takes a change on, if it isn't yet, on a thread of its own. One that comes twice by one name is one change.
    pub(crate) fn begin(
        self: &Arc<Self>,
        name: Name,
        target: Target,
        change: Change,
    ) -> Result<Arc<Work>, Why> {
        let work = {
            let _settling = self.settling();
            let mut works = self.works();
            if let Some(work) = works.get(&name) {
                return if work.is_of(&target, &change) {
                    Ok(work.clone())
                } else {
                    Err(Why::OtherChange)
                };
            }
            let work = Arc::new(Work::new(target, change));
            works.insert(name, work.clone());
            work
        };
        let (changer, own) = (self.clone(), work.clone());
        std::thread::spawn(move || {
            changer.settle(name, &own, || changer.make(name, &own));
        });
        Ok(work)
    }

    /// Has a change go its way, and says what came of it. It ends even if this goes wrong in a way that no one thought of, and the
    /// journal has how far it came.
    fn settle(&self, name: Name, work: &Work, goes: impl FnOnce() -> Outcome) {
        let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(goes));
        let outcome = went
            .unwrap_or_else(|_| Outcome::NotKnown(Why::Tool("the server failed at it".to_owned())));
        if matches!(
            outcome,
            Outcome::NotKnown(_) | Outcome::NotDone(Why::OtherChange)
        ) {
            // It is looked for again when it is asked for again.
            self.works().remove(&name);
        }
        work.end(outcome);
    }

    /// Whether another change to the same disk is under way.
    fn is_busy(&self, name: Name, disk: &Disk) -> bool {
        self.under_way()
            .iter()
            .any(|(other, work)| *other != name && disk.is(&work.target))
    }

    /// Goes on with one that was cut off.
    pub(crate) fn go_on(self: &Arc<Self>, name: Name, way: Way) -> Result<Arc<Work>, Why> {
        let _settling = self.settling();
        let state = self.state(name)?.ok_or(Why::NoPart)?;
        let (target, change) = of_asked(&state.asked()).ok_or(Why::Changed)?;
        let work = Arc::new(Work {
            begun: AtomicBool::new(true),
            ..Work::new(target, change)
        });
        {
            let mut works = self.works();
            if works
                .get(&name)
                .is_some_and(|work| work.outcome.borrow().is_none())
            {
                return Err(Why::Busy);
            }
            works.insert(name, work.clone());
            if self.closing.load(Ordering::Relaxed) {
                works.remove(&name);
                return Err(Why::Stopped);
            }
        }
        let (changer, own) = (self.clone(), work.clone());
        std::thread::spawn(move || {
            changer.settle(name, &own, || {
                // It is read again now that no one else goes on with it: it can have been over meanwhile.
                let went = match changer.state(name) {
                    Ok(Some(state)) => {
                        // What is in the way is found before anything is written.
                        changer
                            .unless_passing(&own, || changer.resume(name, &own, state.clone(), way))
                    }
                    Ok(None) => Err(Why::Stopped),
                    Err(why) => Err(why),
                };
                went.unwrap_or_else(|why| changer.left(name, &own, why))
            });
        });
        Ok(work)
    }

    /// Erases the record of a change that is over, or that the person gives up.
    pub(crate) fn forget(&self, name: Name) -> Result<(), Why> {
        let _settling = self.settling();
        if self
            .work(name)
            .is_some_and(|work| work.outcome.borrow().is_none())
        {
            return Err(Why::Busy);
        }
        let journal = self.journal().ok_or(Why::NoJournal)?;
        journal
            .erase(name)
            .map_err(|error| Why::Journal(words(&error)))?;
        self.works().remove(&name);
        Ok(())
    }

    fn settling(&self) -> MutexGuard<'_, ()> {
        self.settling.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The change by a name, if it was asked for since the server started, and otherwise what the journal has of it.
    pub(crate) fn known(&self, name: Name) -> ByName {
        let _settling = self.settling();
        if let Some(work) = self.work(name) {
            return ByName::Work(work);
        }
        match self.outcome(name) {
            Ok(Some((_, _, outcome))) => ByName::Over(outcome),
            Ok(None) => ByName::None,
            Err(why) => ByName::Over(Outcome::NotKnown(why)),
        }
    }

    fn state(&self, name: Name) -> Result<Option<State>, Why> {
        Ok(State::of(&self.records(name)?))
    }

    fn records(&self, name: Name) -> Result<Vec<Vec<u8>>, Why> {
        let journal = self.journal().ok_or(Why::NoJournal)?;
        journal
            .records(name)
            .map_err(|error| Why::Journal(words(&error)))
    }

    /// The outcome of a change that no one works on, by the journal; none if it has none. One that is only begun is told there to be not
    /// done, so no one may take it on meanwhile.
    pub(crate) fn outcome(&self, name: Name) -> Result<Option<(Target, Change, Outcome)>, Why> {
        let records = self.records(name)?;
        let Some(state) = State::of(&records) else {
            return Ok(None);
        };
        // Without a word on it, the server's program ended.
        let stopped = records
            .last()
            .and_then(|record| match Record::from_bytes(record) {
                Some(Record::Stopped(why)) => Some(why_not(&why)),
                _ => None,
            });
        let Some((target, change)) = of_asked(&state.clone().asked()) else {
            return Ok(None);
        };
        let cut = |reversible, far: Far| {
            let why = stopped.clone().unwrap_or(Why::Stopped);
            Outcome::CutOff(CutOff {
                reversible: reversible && why != Why::NotReversible,
                why,
                written: far.safe,
                most: far.most,
            })
        };
        let outcome = match state {
            // Nothing that counts was written yet.
            State::Begun { .. } => {
                let journal = self.journal().ok_or(Why::NoJournal)?;
                tell(&*journal, name, &not_done(&Why::Stopped))?;
                Outcome::NotDone(Why::Stopped)
            }
            State::Ready { .. } => cut(true, Far::default()),
            State::Erasing { far, .. } => cut(false, far),
            State::Done { said, .. } => {
                let is = |n: usize| said.get(n) == Some(&1);
                Outcome::Done {
                    windows_checks: is(0),
                    restart: is(1),
                }
            }
            State::NotDone { why, .. } => Outcome::NotDone(why_not(&why)),
        };
        Ok(Some((target, change, outcome)))
    }

    /// Every change that the journal has and no one works on, with its outcome.
    pub(crate) fn left_over(&self) -> Result<Vec<(Name, Target, Change, Outcome)>, Why> {
        let journal = self.journal().ok_or(Why::NoJournal)?;
        let names = journal
            .changes()
            .map_err(|error| Why::Journal(words(&error)))?;
        let mut left = Vec::new();
        for name in names {
            let _settling = self.settling();
            if self
                .work(name)
                .is_some_and(|work| work.outcome.borrow().is_none())
            {
                continue;
            }
            if let Some((target, change, outcome)) = self.outcome(name)? {
                left.push((name, target, change, outcome));
            }
        }
        Ok(left)
    }

    /// The outcome of one that had begun and went no further, with why. The journal says where it is, so it is waited for.
    fn left(&self, name: Name, work: &Work, why: Why) -> Outcome {
        loop {
            match self.outcome(name) {
                Ok(Some((_, _, Outcome::CutOff(cut)))) => {
                    // It is told after a restart too, if the journal can still be reached.
                    if let Some(journal) = self.journal() {
                        let _ = tell(&*journal, name, &Record::Stopped(said_why(&why)));
                    }
                    let reversible = cut.reversible && why != Why::NotReversible;
                    return Outcome::CutOff(CutOff {
                        why,
                        reversible,
                        ..cut
                    });
                }
                Ok(Some((_, _, outcome))) => return outcome,
                // It is another journal, or none that can be reached.
                // Before a restart, all are stopped.
                Ok(None) | Err(_) if work.is_stopped() => {
                    let (written, _) = work.progress();
                    let erases = matches!(
                        work.change,
                        Change::Image { .. }
                            | Change::Format {
                                number: Some(_),
                                ..
                            }
                    );
                    return Outcome::CutOff(CutOff {
                        reversible: !erases && why != Why::NotReversible,
                        why,
                        written,
                        most: match work.most.load(Ordering::Relaxed) {
                            0 => written + STRETCH,
                            most => most,
                        },
                    });
                }
                Ok(None) | Err(_) => std::thread::sleep(AGAIN),
            }
        }
    }

    /// The one disk that is `target`, as it is now. `work` can be stopped meanwhile.
    fn find(&self, target: &Target, work: &Work) -> Result<Found, Why> {
        let known = self.computer.disks().map_err(Why::Unlisted)?;
        let mut same = known.into_iter().filter(|known| known.is(target));
        let known = same.next().ok_or(Why::Changed)?;
        if same.next().is_some() {
            return Err(Why::Twins);
        }
        let name = known.name.clone();
        let mut listed = listed(&*self.computer, known, &self.among, &work.stop);
        listed.protect(&self.protects);
        // Whether a system is asleep there can be missing from it then.
        if work.is_stopped() {
            return Err(Why::Stopped);
        }
        let disk = self
            .computer
            .to_change(&name)
            .map_err(|error| disk_failed(&error))?;
        Ok(Found { name, listed, disk })
    }

    /// Tries again where a program has the disk open, or something that isn't named has it, once that has left it. The system itself looks at a disk
    /// after each change.
    pub(crate) fn unless_passing<T>(
        &self,
        work: &Work,
        tries: impl Fn() -> Result<T, Why>,
    ) -> Result<T, Why> {
        let mut until = None;
        loop {
            let went = tries();
            let Err(Why::InUse(by @ (Use::Open(_) | Use::Held))) = &went else {
                return went;
            };
            // From when it was found in use, as a look at a slow disk can take longer than this.
            let until = *until.get_or_insert_with(|| Instant::now() + PASSING);
            if Instant::now() >= until {
                return went;
            }
            // Each try can open the disk to write, and the system looks at it again when that is closed. So this only asks who has it.
            loop {
                if work.is_stopped() {
                    return Err(Why::Stopped);
                }
                std::thread::sleep(Duration::from_millis(100));
                if Instant::now() >= until || !self.is_used(&work.target, &work.change, by) {
                    break;
                }
            }
        }
    }

    /// Whether `by` has something in use that a change to the disk that is `target` touches, as the system says without the disk being opened to
    /// write.
    pub(crate) fn is_used(&self, target: &Target, change: &Change, by: &Use) -> bool {
        let whole = is_of_all(change);
        let touches = |part: &crate::server::KnownPart| match change {
            Change::Make { start, length, .. } => {
                part.start < start.saturating_add(*length)
                    && *start < part.start.saturating_add(part.length)
            }
            _ => whole || number_of(change) == Some(part.number),
        };
        let is_in = |mut known: crate::server::Known| {
            crate::server::hold(&*self.computer, &mut known);
            // A program that has the disk itself open is in the way of a change to all of it alone.
            let of_disk = known
                .uses
                .iter()
                .filter(|user| whole || !matches!(user, Use::Open(_)));
            let parts = known.parts.iter().filter(|part| touches(part));
            of_disk
                .chain(parts.flat_map(|part| &part.uses))
                .any(|user| user == by)
        };
        let known = self.computer.disks().unwrap_or_default();
        known
            .into_iter()
            .filter(|known| known.is(target))
            .any(is_in)
    }

    /// Checks all that can be in the way of a change to `found`, and has what it touches for itself until what this gives is dropped.
    fn check(
        &self,
        name: Name,
        found: &Found,
        change: &Change,
        work: &Work,
    ) -> Result<Box<dyn Send>, Why> {
        let Found { listed, .. } = found;
        listed.allows(change)?;
        // What is free has no files.
        let place = number_of(change)
            .and_then(|number| listed.part(number))
            .map(|part| (part.start, part.start.saturating_add(part.length)))
            .or(is_of_all(change).then_some((0, u64::MAX)));
        if place.is_some_and(|(from, to)| self.is_looked_at(listed, from, to)) {
            return Err(Why::InUse(Use::Held));
        }
        if let Some(part) = number_of(change).and_then(|number| listed.part(number)) {
            let place = (part.start, part.length);
            let is_apart = table::is_apart(&*found.disk, listed.sector, place);
            if !is_apart.map_err(|error| disk_failed(&error))? {
                return Err(Why::OddTable);
            }
        }
        let folder = self.journal().and_then(|journal| journal.folder());
        if folder.is_some_and(|folder| self.computer.has(&found.name, &folder)) {
            return Err(Why::Journal(
                "it is on the disk that is to be changed".to_owned(),
            ));
        }

        let left = self.left_over()?.into_iter();
        let cut = |(_, target, _, outcome): (Name, Target, Change, Outcome)| {
            listed.is(&target) && matches!(outcome, Outcome::CutOff(_))
        };
        // One that is gone on with meanwhile is in one of the two, as this is looked at after.
        if left.filter(|left| left.0 != name).any(cut) || self.is_busy(name, listed) {
            return Err(Why::Busy);
        }
        let whole = is_of_all(change);
        let number = number_of(change);
        let start = number
            .and_then(|number| listed.part(number))
            .map(|part| part.start);
        let claimed = self.claim(found, whole, start)?;
        // Something can have written to it since it was looked at, and what the system remembers of the disk doesn't show what was
        // written to a part.
        found.disk.forget().map_err(|error| disk_failed(&error))?;
        let now = self.find(&found.listed.target(), work)?.listed;
        if now.etag != listed.etag {
            return Err(Why::Changed);
        }
        // To discard a sleep touches nothing but its own part, and what is erased as a whole has no other.
        let mut others = now.parts().filter(|part| Some(part.number) != number);
        let is_awake = |part: &Part| !matches!(&part.holds, Holds::Filesystem { asleep, .. } if is_ntfs(part) && *asleep != Some(false));
        if !whole && !matches!(change, Change::Discard { .. }) && !others.all(is_awake) {
            return Err(Why::Unsure);
        }
        Ok(claimed)
    }

    /// Has the disk, or the part that starts at `start`, for this change alone.
    fn claim(&self, found: &Found, whole: bool, start: Option<u64>) -> Result<Box<dyn Send>, Why> {
        if !whole && start.is_none() {
            return Ok(Box::new(()));
        }
        let claimed = self.computer.claim(&found.name, start);
        claimed.map_err(|error| match error.kind() {
            io::ErrorKind::ResourceBusy => Why::InUse(Use::Held),
            _ => disk_failed(&error),
        })
    }

    fn view(&self, found: &Found, place: (u64, u64), in_use: InUse) -> Result<View, Why> {
        self.view_of(found.disk.clone(), place, in_use)
    }

    pub(crate) fn view_of(
        &self,
        disk: Arc<dyn Device>,
        place: (u64, u64),
        in_use: InUse,
    ) -> Result<View, Why> {
        let view = View::of(disk, place, in_use, self.most, &self.among);
        view.map_err(|error| {
            Why::Tool(format!(
                "a view of the part can't be shown: {}",
                words(&error)
            ))
        })
    }

    fn make(&self, name: Name, work: &Work) -> Outcome {
        // It can have been asked for before the server started again.
        match self.outcome(name) {
            Ok(Some((target, change, outcome))) => {
                return if work.is_of(&target, &change) {
                    outcome
                } else {
                    Outcome::NotDone(Why::OtherChange)
                };
            }
            Ok(None) => {}
            // It can have been begun.
            Err(why) => return Outcome::NotKnown(why),
        }
        if self.closing.load(Ordering::Relaxed) {
            return Outcome::NotDone(Why::Stopped);
        }
        if let Err(why) = self.wait_for_ranges(work) {
            return Outcome::NotDone(why);
        }
        let Work { target, change, .. } = work;
        let went = self.unless_passing(work, || {
            let found = self.find(target, work)?;
            if found.listed.etag != target.etag {
                return Err(Why::Changed);
            }
            let claimed = self.check(name, &found, change, work)?;
            Ok((found, claimed))
        });
        let (found, claimed) = match went {
            Ok(went) => went,
            Err(why) => return Outcome::NotDone(why),
        };
        let went = if let Change::Image { .. }
        | Change::Format {
            number: Some(_), ..
        } = change
        {
            self.erase(name, work, &found, None)
        } else {
            self.prepare(name, work, &found)
        };
        drop(claimed);
        self.over(name, work, &found, went)
    }

    /// Tells the journal how a change ended, and the system of what is there now.
    fn over(&self, name: Name, work: &Work, found: &Found, went: Result<(), End>) -> Outcome {
        let change = &work.change;
        let patient = Patient::new(self, None);
        match went {
            Ok(()) => {
                let on_ntfs = number_of(change)
                    .and_then(|number| found.listed.part(number))
                    .is_some_and(is_ntfs);
                let windows_checks = on_ntfs && matches!(change, Change::Resize { .. });
                let restart = !self.computer.take_up(&found.name);
                let recorded = tell(
                    &patient,
                    name,
                    &Record::Done(said((windows_checks, restart))),
                );
                if let Err(stopped) = recorded {
                    // The journal says still that it is to be finished.
                    return Outcome::NotKnown(stopped.into());
                }
                Outcome::Done {
                    windows_checks,
                    restart,
                }
            }
            Err(End::Not(why)) => {
                // The journal that is there now can be another one, which would be waited for if it were told of what it has nothing of.
                if work.begun.load(Ordering::Relaxed) {
                    let _ = tell(&Patient::new(self, Some(&work.stop)), name, &not_done(&why));
                }
                Outcome::NotDone(why)
            }
            Err(End::Cut(why)) => self.left(name, work, why),
            Err(End::Unknown(why)) => Outcome::NotKnown(why),
        }
    }

    /// Prepares a change, and writes it in one last step.
    fn prepare(&self, name: Name, work: &Work, found: &Found) -> Result<(), End> {
        let begun = Patient::new(self, Some(&work.stop));
        work.begun.store(true, Ordering::Relaxed);
        tell(
            &begun,
            name,
            &Record::Begun(asked(&work.target, &work.change)),
        )
        .map_err(Why::from)?;
        let step = self.step(work, found)?;
        found.disk.keep().map_err(|error| disk_failed(&error))?;
        if work.is_stopped() {
            return Err(Why::Stopped.into());
        }
        // From here on it is finished. Until the journal has this, it can be stopped, and then only the journal can say whether it has.
        let patient = Patient::new(self, Some(&work.stop));
        if let Err(stopped) = tell(&patient, name, &Record::Ready(step.clone())) {
            return Err(End::Unknown(stopped.into()));
        }
        // It can have waited long for that.
        step.undisturbed(&*found.disk, name)
            .map_err(|stopped| End::Cut(stopped.into()))?;
        step.write(&*found.disk, name, Way::Finish)
            .map_err(|stopped| End::Cut(stopped.into()))
    }

    fn step(&self, work: &Work, found: &Found) -> Result<Step, Why> {
        let Found { listed, disk, .. } = found;
        let gone = |error: io::Error| disk_failed(&error);
        let table = || {
            Gpt::of(&**disk, listed.sector)
                .map_err(gone)?
                .ok_or(Why::Changed)
        };
        let part = |number: &u64| listed.part(*number).ok_or(Why::NoPart);
        match &work.change {
            Change::Make {
                start,
                length,
                format,
                name,
            } => {
                let length = length / MIB * MIB;
                let before = if listed.has == Has::Whole(Holds::Empty) {
                    Gpt::empty(listed.sector)
                } else {
                    table()?
                };
                // What was there before is no more, or the system would find it again.
                for at in [*start, start + length - MIB] {
                    disk.write_at(&vec![0; MIB as usize], at).map_err(gone)?;
                }
                if let Some(format) = format {
                    let view = self.view(found, (*start, length), InUse::none(length))?;
                    let made = format.make(&view.file(), name, *start, listed.sector, &work.stop);
                    made.map_err(|refused| why(&view, refused))?;
                }
                let mut after = before.clone();
                let for_windows = matches!(format, Some(Format::Ntfs | Format::Fat));
                after
                    .make(*start, length, for_windows, name)
                    .ok_or(Why::NoRoom)?;
                if listed.has != Has::Whole(Holds::Empty) && table()? != before {
                    return Err(Why::Changed);
                }
                self.halves(found, &after)
            }
            Change::Delete { number } => {
                let mut after = table()?;
                after.delete(*number).ok_or(Why::NoPart)?;
                self.halves(found, &after)
            }
            Change::Resize { number, length } => {
                self.resized(work, found, part(number)?, length / MIB * MIB)
            }
            Change::Format { .. } => {
                let mut step = self.halves(found, &Gpt::empty(listed.sector))?;
                let halves = step.halves.as_ref().ok_or(Why::Changed)?;
                // A mark can be anywhere near the start and the end. The table has the first and the last of that.
                let (first, second) = (halves[0].new.len() as u64, halves[1].at);
                let last = (disk.length() / MIB).saturating_sub(1) * MIB;
                for (from, to) in [(first, MIB), (last, second)] {
                    step.marks
                        .push(self.piece(found, from, vec![0; (to - from) as usize])?);
                }
                Ok(step)
            }
            Change::Discard { number } => self.awake(work, found, part(number)?),
            Change::Mend { number } => {
                let part = part(number)?;
                let view = self.view(found, (part.start, part.length), InUse::all())?;
                Format::mend(&view.file(), &work.stop).map_err(|refused| why(&view, refused))?;
                let pieces = view.held()?;
                self.noted(found, part.start, part.length, pieces)
            }
            Change::Image { .. } => Err(Why::OnlyWhole),
        }
    }

    fn halves(&self, found: &Found, table: &Gpt) -> Result<Step, Why> {
        let halves = table
            .halves(&*found.disk)
            .map_err(|error| disk_failed(&error))?
            .ok_or(Why::OddTable)?;
        Ok(Step {
            halves: Some(halves),
            first_was_whole: matches!(
                table::half(&*found.disk, found.listed.sector, 1),
                Ok(Some(_))
            ),
            ..Step::default()
        })
    }

    fn piece(&self, found: &Found, at: u64, new: Vec<u8>) -> Result<Piece, Why> {
        let mut old = vec![0; new.len()];
        found
            .disk
            .read_at(&mut old, at)
            .map_err(|error| Why::Disk {
                at,
                said: words(&error),
            })?;
        Ok(Piece { at, old, new })
    }

    /// What was held back in a part, with its first MiB apart, where the note goes.
    fn noted(
        &self,
        found: &Found,
        start: u64,
        length: u64,
        pieces: Vec<Piece>,
    ) -> Result<Step, Why> {
        let first = length.min(MIB);
        let mut old = vec![0; first as usize];
        found
            .disk
            .read_at(&mut old, start)
            .map_err(|error| Why::Disk {
                at: start,
                said: words(&error),
            })?;
        let mut new = old.clone();
        let (held, others): (Vec<_>, Vec<_>) = pieces
            .into_iter()
            .partition(|piece| piece.at < start + first);
        for piece in held {
            new[(piece.at - start) as usize..][..piece.new.len()].copy_from_slice(&piece.new);
        }
        Ok(Step {
            start: Some(Piece {
                at: start,
                old,
                new,
            }),
            others,
            ..Step::default()
        })
    }

    fn resized(&self, work: &Work, found: &Found, part: &Part, length: u64) -> Result<Step, Why> {
        let kind = format_of(part).ok_or(Why::NotResizable)?;
        let gone = |error: io::Error| disk_failed(&error);
        let before = Gpt::of(&*found.disk, found.listed.sector)
            .map_err(gone)?
            .ok_or(Why::Changed)?;
        let place = (part.start, part.length);
        let look = self.view(found, place, InUse::all())?;
        kind.check(&look.file(), &work.stop)
            .map_err(|refused| why(&look, refused))?;
        drop(look);
        self.is_closed(work, found, part, kind)?;
        let look = self.view(found, place, InUse::all())?;
        let refused = |refused| why(&look, refused);
        if length < part.length
            && kind.smallest(&look.file(), &work.stop).map_err(refused)? > length
        {
            return Err(Why::NoRoom);
        }
        let mut in_use = kind
            .in_use(&look.file(), part.length, &work.stop)
            .map_err(refused)?;
        drop(look);
        // What is past the new end has to go elsewhere, and that is nearly all that is written.
        work.of
            .store(in_use.bytes(length, part.length), Ordering::Relaxed);
        let most = length.max(part.length);
        in_use.free_from(part.length.div_ceil(BLOCK), most / BLOCK);
        let view = self.view(found, (part.start, most), in_use)?;
        let resized = std::thread::scope(|threads| {
            let tool = threads.spawn(|| {
                // The tool wants one that was checked just before, which is written down in the filesystem.
                if kind == Format::Ext4 {
                    Format::mend(&view.file(), &work.stop)?;
                }
                kind.resize(&view.file(), length, &work.stop)
            });
            while !tool.is_finished() {
                work.done.store(view.written(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(20));
            }
            let resized = tool
                .join()
                .unwrap_or_else(|_| Err(Refused::Failed("the resize failed".to_owned())));
            work.done.store(view.written(), Ordering::Relaxed);
            resized
        });
        resized.map_err(|refused| why(&view, refused))?;
        let pieces = view.held()?;
        drop(view);
        let mut step = self.noted(found, part.start, length.min(part.length), pieces)?;
        let mut after = before.clone();
        after.resize(part.number, length).ok_or(Why::NoPart)?;
        if Gpt::of(&*found.disk, found.listed.sector)
            .map_err(gone)?
            .as_ref()
            != Some(&before)
        {
            return Err(Why::Changed);
        }
        let table = self.halves(found, &after)?;
        (step.halves, step.first_was_whole) = (table.halves, table.first_was_whole);
        Ok(step)
    }

    /// What an ext4 filesystem has in use is known only if it was closed properly.
    fn is_closed(&self, work: &Work, found: &Found, part: &Part, kind: Format) -> Result<(), Why> {
        if kind != Format::Ext4 {
            return Ok(());
        }
        let view = self.view(found, (part.start, part.length), InUse::all())?;
        let is_closed = Format::is_closed(&view.file(), &work.stop);
        if is_closed.map_err(|refused| why(&view, refused))? {
            Ok(())
        } else {
            Err(Why::Unclosed)
        }
    }

    /// Discards what a system that is asleep left on a part.
    fn awake(&self, work: &Work, found: &Found, part: &Part) -> Result<Step, Why> {
        if part.holds == (Holds::Swap { asleep: true }) {
            // The mark of swap is the last thing in its first page. A system that sleeps there puts its own in that place.
            let at = part.start + 4096 - 512;
            let mut sector = vec![0; 512];
            found
                .disk
                .read_at(&mut sector, at)
                .map_err(|error| Why::Disk {
                    at,
                    said: words(&error),
                })?;
            sector[502..].copy_from_slice(b"SWAPSPACE2");
            return Ok(Step {
                others: vec![self.piece(found, at, sector)?],
                ..Step::default()
            });
        }
        if !is_ntfs(part) {
            return Err(Why::NotAsleep);
        }
        // Until its log is applied, the filesystem doesn't say reliably what it has in use. So all is held back.
        let view = self.view(found, (part.start, part.length), InUse::all())?;
        if !Format::is_asleep(&view.file(), &work.stop).map_err(|refused| why(&view, refused))? {
            return Err(Why::NotAsleep);
        }
        let discarded = Format::discard(&view.file(), &work.stop);
        discarded.map_err(|refused| why(&view, refused))?;
        let pieces = view.held()?;
        self.noted(found, part.start, part.length, pieces)
    }

    /// Writes over a part or a disk, from the start or from where it was cut off.
    fn erase(&self, name: Name, work: &Work, found: &Found, far: Option<Far>) -> Result<(), End> {
        // One that was begun stays cut off, whatever keeps it from going on.
        let begun_before = far.is_some();
        let not = |why| {
            if begun_before {
                End::Cut(why)
            } else {
                End::Not(why)
            }
        };
        let part = number_of(&work.change)
            .map(|number| found.listed.part(number).ok_or(not(Why::NoPart)))
            .transpose()?;
        let (from, length) =
            part.map_or((0, found.listed.length), |part| (part.start, part.length));
        // What marks the end of what was there, which a disk image can be too short to reach.
        let last = (from + length)
            .saturating_sub(MIB)
            .max(from + engine::held(length));
        let clear = [(last, from + length - last)];
        let patient = Patient::new(self, Some(&work.stop));
        let mut fed = work.fed.lock().unwrap_or_else(PoisonError::into_inner);
        let mut image = match &work.change {
            Change::Image { length: said, .. } => Some(Image::new(work, &mut fed, *said, length)),
            _ => None,
        };
        // Nothing is erased before it is known that a computer could start from it here.
        let safe = far.as_ref().map_or(0, |far| far.safe);
        if let Some(image) = &mut image {
            work.done.store(safe, Ordering::Relaxed);
            // One that is written again from its start has a stretch of no length.
            let there = far.iter().flat_map(|far| &far.stretches);
            image.has = there.filter(|(end, _)| *end > 0).copied().collect();
            let first = image.next_stretch(safe).map_err(not)?;
            if safe == 0 && part.is_none() && holds::is_missized(first, found.listed.sector) {
                return Err(not(Why::Missized));
            }
        }
        if let (
            Change::Format {
                format: Some(format),
                name,
                ..
            },
            false,
        ) = (&work.change, begun_before)
        {
            let place = (from, found.listed.sector);
            format
                .would_make(&self.among, length, name, place, &work.stop)
                .map_err(|refused| End::Not(refused.into()))?;
            // The tool works on a view, which can't be shown everywhere, and holds back the first MiB.
            drop(self.view(found, (from, length), InUse::all())?);
            if self.most < engine::held(length) {
                return Err(Why::TooMuch.into());
            }
        }
        let until_stopped = Patient::new(self, Some(&work.stop));
        let begun = match far {
            None => {
                let asked = asked(&work.target, &work.change);
                work.begun.store(true, Ordering::Relaxed);
                let begun = Erasing::begin(
                    &*found.disk,
                    &until_stopped,
                    name,
                    (from, length),
                    asked,
                    &clear,
                );
                begun.map(Some).map_err(|stopped| match stopped {
                    Stopped::Journal(error) => End::Not(Why::Journal(words(&error))),
                    other => End::Cut(other.into()),
                })?
            }
            Some(far) => Erasing::again(&*found.disk, &patient, name, (from, length), far, &clear)
                .map_err(|stopped| End::Cut(stopped.into()))?,
        };
        let Some(mut erasing) = begun.map(|erasing| erasing.with(&patient)) else {
            // The note never came to the disk. If all is as it was, nothing did.
            let is_as_it_was = found.listed.etag == work.target.etag;
            return Err(if is_as_it_was {
                End::Not(Why::Stopped)
            } else {
                End::Cut(Why::Disturbed { at: from })
            });
        };
        let went = match (&mut image, &work.change) {
            (Some(image), _) => image.write(&mut erasing, safe, &patient, name),
            (None, Change::Format { format, name, .. }) => {
                self.formatted(work, found, &mut erasing, (from, length), *format, name)
            }
            _ => Err(Why::OnlyWhole),
        };
        let start = went.map_err(End::Cut)?;
        erasing
            .end(&start)
            .map_err(|stopped| End::Cut(stopped.into()))
    }

    /// Has a tool make a filesystem over a part, and gives its first MiB.
    fn formatted(
        &self,
        work: &Work,
        found: &Found,
        erasing: &mut Erasing,
        (from, length): (u64, u64),
        format: Option<Format>,
        name: &str,
    ) -> Result<Vec<u8>, Why> {
        work.most.store(length, Ordering::Relaxed);
        erasing.allow(length)?;
        let Some(format) = format else {
            return Ok(vec![0; engine::held(length) as usize]);
        };
        let mut in_use = InUse::none(length);
        (0..MIB / BLOCK).for_each(|block| in_use.take(block));
        let view = View::blank(
            found.disk.clone(),
            (from, length),
            in_use,
            self.most,
            &self.among,
        );
        let view = view.map_err(|error| Why::Tool(words(&error)))?;
        let made = format.make(&view.file(), name, from, found.listed.sector, &work.stop);
        made.map_err(|refused| why(&view, refused))?;
        Ok(view.first(engine::held(length))?)
    }

    fn resume(&self, name: Name, work: &Work, state: State, way: Way) -> Result<Outcome, Why> {
        self.wait_for_ranges(work)?;
        let found = self.find(&work.target, work)?;
        found.listed.leaves_be(&work.change)?;
        let whole = is_of_all(&work.change);
        // The table can have the part or not by now, or by another number, so it is known by where it is.
        let part = number_of(&work.change).and_then(|number| found.listed.part(number));
        let start = match (&state, &work.change) {
            _ if whole => None,
            (State::Erasing { from, .. }, _) => Some(*from),
            (
                State::Ready {
                    step:
                        Step {
                            start: Some(start), ..
                        },
                    ..
                },
                _,
            ) => Some(start.at),
            (_, Change::Make { start, .. }) => Some(*start),
            _ => part.map(|part| part.start),
        };
        if self.is_busy(name, &found.listed) {
            return Err(Why::Busy);
        }
        // It can have been cut off on the way from one length to another, so what is open anywhere on the disk counts.
        if self.is_looked_at(&found.listed, 0, u64::MAX) {
            return Err(Why::InUse(Use::Held));
        }
        if let State::Ready { step, .. } = &state {
            // After a program has ended, the system can give back what the disk doesn't have yet.
            found.disk.keep().map_err(|error| disk_failed(&error))?;
            if step.is_complete(&*found.disk, name) {
                return Ok(self.over(name, work, &found, Ok(())));
            }
            // A part that is made can have files on it as soon as the system sees it.
            let is_made = matches!(work.change, Change::Make { .. });
            if way == Way::Reverse && is_made && step.is_shown(&*found.disk) {
                return Err(Why::NotReversible);
            }
        }
        let mut uses: Vec<_> = found
            .listed
            .parts()
            .filter(|_| whole)
            .flat_map(|part| &part.uses)
            .collect();
        uses.extend(
            found
                .listed
                .uses
                .iter()
                .filter(|by| whole || !matches!(by, Use::Open(_))),
        );
        if let Some(by) = uses.first() {
            return Err(Why::InUse((*by).clone()));
        }
        if let Some(start) = start {
            found
                .listed
                .is_free(start, part.map_or(1, |part| part.length))?;
        }
        let claimed = self.claim(&found, whole, start)?;
        found.disk.forget().map_err(|error| disk_failed(&error))?;
        match (state, way) {
            (State::Ready { step, .. }, way) => {
                step.undisturbed(&*found.disk, name)?;
                step.write(&*found.disk, name, way)?;
                // The system takes a part from its list only once no one has it.
                drop(claimed);
                let went = if way == Way::Finish {
                    Ok(())
                } else {
                    self.computer.take_up(&found.name);
                    Err(End::Not(Why::Stopped))
                };
                Ok(self.over(name, work, &found, went))
            }
            (
                State::Erasing {
                    from,
                    belongs: Some(belongs),
                    ..
                },
                Way::Finish,
            ) => {
                engine::belongs_there(&*found.disk, name, from, &belongs)?;
                engine::belong(&*found.disk, from, &belongs)?;
                drop(claimed);
                Ok(self.over(name, work, &found, Ok(())))
            }
            (State::Erasing { far, .. }, Way::Finish) => {
                let went = self.erase(name, work, &found, Some(far));
                drop(claimed);
                Ok(self.over(name, work, &found, went))
            }
            (State::Erasing { .. }, Way::Reverse) => Err(Why::NotReversible),
            _ => Ok(self.left(name, work, Why::Stopped)),
        }
    }

    fn ranges(&self) -> MutexGuard<'_, Vec<Arc<Work>>> {
        self.ranges.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until each range on the same disk that no one waits for any more has let go of its part, which takes a moment.
    fn wait_for_ranges(&self, work: &Work) -> Result<(), Why> {
        let is_left = |range: &Arc<Work>| range.is_stopped() && range.target.is_same(&work.target);
        while self.ranges().iter().any(is_left) {
            if work.is_stopped() {
                return Err(Why::Stopped);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    /// Has `work` known as a range that is worked out, until what this gives is dropped.
    pub(crate) fn ranging<'a>(&'a self, work: &'a Arc<Work>) -> impl Drop + use<'a> {
        struct Ranged<'a>(&'a Changer, &'a Arc<Work>);
        impl Drop for Ranged<'_> {
            fn drop(&mut self) {
                self.0.ranges().retain(|range| !Arc::ptr_eq(range, self.1));
            }
        }
        self.ranges().push(work.clone());
        Ranged(self, work)
    }

    /// How small and how large the part can be that `work` would resize. It goes on until that is stopped.
    pub(crate) fn range(&self, work: &Arc<Work>) -> Result<(u64, u64), Why> {
        // It is known as a range until it has let go of the part.
        let _ranged = self.ranging(work);
        self.wait_for_ranges(work)?;
        let (target, number) = (&work.target, number_of(&work.change).ok_or(Why::NoPart)?);
        let (found, _claimed) = self.unless_passing(work, || {
            let found = self.find(target, work)?;
            if found.listed.etag != target.etag {
                return Err(Why::Changed);
            }
            let length = found.listed.part(number).ok_or(Why::NoPart)?.length;
            // No name is this one's.
            let same = Change::Resize { number, length };
            let claimed = self.check(Name::new(), &found, &same, work)?;
            Ok((found, claimed))
        })?;
        let part = found.listed.part(number).ok_or(Why::NoPart)?;
        let kind = format_of(part).ok_or(Why::NotResizable)?;
        let view = self.view(&found, (part.start, part.length), InUse::all())?;
        kind.check(&view.file(), &work.stop)
            .map_err(|refused| why(&view, refused))?;
        if kind == Format::Ext4 {
            self.is_closed(work, &found, part, kind)?;
        }
        let least = kind
            .smallest(&view.file(), &work.stop)
            .map_err(|refused| why(&view, refused))?;
        let after = found.listed.free_after(part);
        Ok((
            least.next_multiple_of(MIB).min(part.length),
            part.length + after,
        ))
    }
}

/// Why a tool didn't do it: what the view knows, or what the tool said.
fn why(view: &View, refused: Refused) -> Why {
    match refused {
        Refused::Failed(_) => view.failed().map_or_else(|| refused.into(), Why::from),
        other => other.into(),
    }
}

/// Whether it is a change to the whole disk.
fn is_of_all(change: &Change) -> bool {
    matches!(
        change,
        Change::Format { number: None, .. } | Change::Image { number: None, .. }
    )
}

fn number_of(change: &Change) -> Option<u64> {
    match change {
        Change::Make { .. } => None,
        Change::Delete { number }
        | Change::Resize { number, .. }
        | Change::Discard { number }
        | Change::Mend { number } => Some(*number),
        Change::Format { number, .. } | Change::Image { number, .. } => *number,
    }
}

fn is_ntfs(part: &Part) -> bool {
    format_of(part) == Some(Format::Ntfs)
}

fn format_of(part: &Part) -> Option<Format> {
    match &part.holds {
        Holds::Filesystem { kind, .. } => Format::resizable(kind),
        _ => None,
    }
}

/// A disk image as it comes.
struct Image<'a> {
    work: &'a Work,
    fed: &'a mut mpsc::Receiver<Fed>,
    /// How long it was said to be, and the room that it has.
    said: Option<u64>,
    room: u64,
    /// What is there of it from before.
    has: Stretches,
    /// What has come and isn't written, and whether that is the end of it.
    came: Vec<u8>,
    ended: bool,
    /// Where `came` begins.
    at: u64,
}

impl<'a> Image<'a> {
    fn new(work: &'a Work, fed: &'a mut mpsc::Receiver<Fed>, said: Option<u64>, room: u64) -> Self {
        work.of.store(said.unwrap_or_default(), Ordering::Relaxed);
        Self {
            work,
            fed,
            said,
            room,
            has: Arc::default(),
            came: Vec::new(),
            ended: false,
            at: 0,
        }
    }

    /// Where the next byte belongs.
    fn wanted(&self) -> u64 {
        self.at + self.came.len() as u64
    }

    /// Waits until a stretch has come, or all of the disk image.
    fn next_stretch(&mut self, from: u64) -> Result<&[u8], Why> {
        if self.at < from {
            self.at = from;
        }
        // It is asked for once, and then comes to its end.
        if self.work.wants.borrow().is_none() {
            self.work.wants.send_replace(Some(self.has.clone()));
        }
        while !self.ended && (self.came.len() as u64) < STRETCH {
            if self.work.is_stopped() {
                return Err(Why::Stopped);
            }
            let wanted = self.wanted();
            match self.fed.blocking_recv() {
                Some(Fed::Bytes(at, bytes)) if at == wanted => self.came.extend(bytes),
                Some(Fed::All(at)) if at == wanted => self.ended = true,
                Some(Fed::Bytes(..) | Fed::All(_) | Fed::Other) => return Err(Why::OtherImage),
                Some(Fed::Gone) | None => return Err(Why::Stopped),
            }
            let end = self.wanted();
            if end > self.room {
                return Err(Why::NoRoom);
            }
            let other = |said| end > said || self.ended && end < said;
            if self.said.is_some_and(other) {
                return Err(Why::OtherImage);
            }
        }
        Ok(&self.came)
    }

    /// Writes what is left of it, and gives its first MiB.
    fn write(
        &mut self,
        erasing: &mut Erasing,
        safe: u64,
        journal: &dyn Journal,
        name: Name,
    ) -> Result<Vec<u8>, Why> {
        let mut start = if safe == 0 {
            Vec::new()
        } else {
            first_of(journal, name)?
        };
        loop {
            self.next_stretch(safe)?;
            if self.came.is_empty() {
                return Ok(start);
            }
            if self.at == 0 {
                start = self.came[..self.came.len().min(MIB as usize)].to_vec();
                // It isn't on the disk until the end, so it has to be somewhere else.
                tell(journal, name, &Record::First(start.clone()))?;
            }
            let length = self.came.len().min(STRETCH as usize);
            erasing.stretch(&self.came[..length])?;
            self.came.drain(..length);
            self.at += length as u64;
            self.work.done.store(self.at, Ordering::Relaxed);
        }
    }
}

/// The first MiB of a disk image, which the journal has.
fn first_of(journal: &dyn Journal, name: Name) -> Result<Vec<u8>, Why> {
    let records = journal
        .records(name)
        .map_err(|error| Why::Journal(words(&error)))?;
    let first = records
        .iter()
        // It can have been begun with another disk image before.
        .rev()
        .find_map(|record| match Record::from_bytes(record) {
            Some(Record::First(first)) => Some(first),
            _ => None,
        });
    first.ok_or(Why::OtherImage)
}
