// SPDX-License-Identifier: BUSL-1.1
//! The server's side of changes, and of a journal that the client has.

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use contracts_behaviors::typed::{Answer, Awaited, End, Given, Next, Source, stock};
use contracts_behaviors::{Failed, Refusal, Session};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};

use crate::change::{Change, CutOff, Outcome, Target, Why};
use crate::changer::{ByName, Changer, Fed, Work};
use crate::disks::{self, change, changes, erase, image, keep, look, range, recall, settle, which};
use crate::engine::Way;
use crate::journal::{Journal, Name};
use crate::later::{Later, cut};
use crate::look::Look;

/// How often the client is told how far a change is.
const OFTEN: Duration = Duration::from_millis(250);

/// The most bytes of a piece of a record in one message.
const PIECE: usize = 65536;

/// What the server's kinds are bound to, but for the listing.
pub(crate) struct Kinds {
    pub(crate) change: change::Server<()>,
    pub(crate) changes: changes::Server<()>,
    pub(crate) erase: erase::Server<()>,
    pub(crate) image: image::Server<Taking>,
    pub(crate) keep: keep::Server<Arc<[u8]>>,
    pub(crate) look: look::Server<Looking>,
    pub(crate) range: range::Server<Ranging>,
    pub(crate) recall: recall::Server<()>,
    pub(crate) settle: settle::Server<()>,
    pub(crate) which: which::Server<()>,
}

fn why(why: &Why) -> (u64, String, u64) {
    let (code, text, at) = why.code();
    (code, cut(&text, 4096), at)
}

pub(crate) fn kinds(changer: &Arc<Changer>) -> Kinds {
    let (changing, telling, taking) = (changer.clone(), changer.clone(), changer.clone());
    let (ranger, settling) = (changer.clone(), changer.clone());
    let (looker, looked) = (changer.clone(), changer.clone());
    Kinds {
        change: change::Server::new(change::ServerSources {
            context: |_| (),
            changing: move |_, from| Reporter::new(changing.clone(), from),
        }),
        changes: changes::Server::new(changes::ServerSources {
            context: |_| (),
            telling: move |_, _| {
                let changer = telling.clone();
                Later::of(move || told(&changer))
            },
        }),
        erase: erase::Server::new(),
        image: image::Server::new(image::ServerSources {
            context: move |asked: &disks::Image| {
                let work = taking.work(Name(asked.name));
                Taking {
                    work: work.filter(|work| work.is_first_fed()),
                    next: AtomicU64::new(asked.from),
                    all: AtomicBool::new(false),
                }
            },
            sent: |taking: Arc<Taking>, _| {
                let enough = taking.work.as_ref().map(|_| image::Sent::Enough);
                Later::of(move || enough.into_iter().collect())
            },
        })
        .on_bytes_returning_credit(|taking, said| async move {
            let at = taking
                .next
                .fetch_add(said.bytes.len() as u64, Ordering::Relaxed);
            taking.feed(Fed::Bytes(at, said.bytes)).await;
        })
        .on_all(|taking, _| async move {
            taking.all.store(true, Ordering::Relaxed);
            taking
                .feed(Fed::All(taking.next.load(Ordering::Relaxed)))
                .await;
        })
        .on_other(|taking, _| async move {
            taking.all.store(true, Ordering::Relaxed);
            taking.feed(Fed::Other).await;
        })
        .on_end(|taking, _| async move {
            if !taking.all.load(Ordering::Relaxed) {
                taking.feed(Fed::Gone).await;
            }
        })
        .in_order(),
        keep: keep::Server::new(keep::ServerSources {
            context: Given::<Arc<[u8]>>::new(),
            keeping: |record: Arc<Arc<[u8]>>, _| {
                let pieces = record.chunks(PIECE).map(|piece| {
                    disks::Piece {
                        piece: piece.to_vec(),
                    }
                    .into()
                });
                stock::list(pieces.collect::<Vec<_>>(), keep::Keeping::Whole)
            },
        }),
        look: look::Server::new(look::ServerSources {
            context: |asked: &disks::Look| {
                let target = Target::from_bytes(&asked.target);
                Looking(target.map(|target| Arc::new(Look::new(target, asked.number))))
            },
            opening: move |looking: Arc<Looking>, _| {
                let changer = looker.clone();
                Later::of(move || {
                    let went = looking.0.as_ref().ok_or(Why::Changed);
                    vec![match went.and_then(|look| changer.look(look)) {
                        Ok(opened) => disks::Seen {
                            folder: opened.folder.to_string_lossy().into_owned(),
                            current: opened.is_current,
                        }
                        .into(),
                        Err(not) => {
                            let (why, text, at) = why(&not);
                            disks::NotSeen { why, text, at }.into()
                        }
                    }]
                })
            },
            opened: |looking: Arc<Looking>, _| {
                stock::once(async move {
                    if let Some(look) = &looking.0 {
                        look.closed.notified().await;
                    }
                    look::Opened::Closed
                })
            },
        })
        // No one looks at them any more.
        .on_end(move |looking, _| {
            let changer = looked.clone();
            // Said at once, so that whoever asks next waits for it.
            if let Some(look) = &looking.0 {
                look.stop();
            }
            async move {
                let closes = move || {
                    if let Some(look) = &looking.0 {
                        changer.looked(look);
                    }
                };
                let _ = tokio::task::spawn_blocking(closes).await;
            }
        }),
        range: range::Server::new(range::ServerSources {
            context: |asked: &disks::Range| {
                let resize = Change::Resize {
                    number: asked.number,
                    length: 0,
                };
                let target = Target::from_bytes(&asked.target);
                Ranging(target.map(|target| Arc::new(Work::new(target, resize))))
            },
            ranging: move |ranging: Arc<Ranging>, _| {
                let changer = ranger.clone();
                Later::of(move || {
                    let went = ranging.0.as_ref().ok_or(Why::Changed);
                    let went = went.and_then(|work| changer.range(work));
                    vec![match went {
                        Ok((least, most)) => disks::Between { least, most }.into(),
                        Err(not) => {
                            let (why, text, at) = why(&not);
                            disks::NoRange { why, text, at }.into()
                        }
                    }]
                })
            },
        })
        // No one waits for it any more, and it has the part for itself.
        .on_end(|ranging, _| async move {
            if let Some(work) = &ranging.0 {
                work.stop();
            }
        }),
        recall: recall::Server::new(),
        settle: settle::Server::new(settle::ServerSources {
            context: |_| (),
            settling: move |_, from| {
                let changer = settling.clone();
                Later::of(move || {
                    let went = match from {
                        settle::SettlingFrom::Stop(asked) => changer
                            .work(Name(asked.name))
                            .filter(|work| work.outcome.borrow().is_none())
                            .map(|work| work.stop())
                            .ok_or(Why::NoPart),
                        settle::SettlingFrom::Forget(asked) => changer.forget(Name(asked.name)),
                    };
                    vec![match went {
                        Ok(()) => settle::Settling::Ended,
                        Err(not) => {
                            let (why, text, at) = why(&not);
                            disks::NotEnded { why, text, at }.into()
                        }
                    }]
                })
            },
        }),
        which: which::Server::new(),
    }
}

/// Files that a client asked for; none if they are of no disk.
pub struct Looking(pub(crate) Option<Arc<Look>>);

/// A range that is worked out, as for a resize; none if it is of no disk.
pub struct Ranging(pub(crate) Option<Arc<Work>>);

/// Takes in a disk image, for a change that wants it.
pub struct Taking {
    /// None if someone else gives it already.
    work: Option<Arc<Work>>,
    /// Where the next byte belongs.
    next: AtomicU64,
    /// Whether nothing more comes.
    all: AtomicBool,
}

impl Taking {
    async fn feed(&self, fed: Fed) {
        if let Some(work) = &self.work {
            // If the change is over, no one wants it.
            let _ = work.feed.send(fed).await;
        }
    }
}

fn told(changer: &Changer) -> Vec<changes::Telling> {
    let mut told: Vec<changes::Telling> = Vec::new();
    for (name, work) in changer.under_way() {
        let (name, target, change) = (name.0, work.target.to_bytes(), work.change.to_bytes());
        told.push(
            disks::UnderWay {
                name,
                target,
                change,
            }
            .into(),
        );
    }
    match changer.left_over() {
        Ok(left) => {
            for (name, target, change, outcome) in left {
                let (name, target, change) = (name.0, target.to_bytes(), change.to_bytes());
                told.push(match outcome {
                    Outcome::CutOff(CutOff {
                        reversible,
                        written,
                        most,
                        why: not,
                    }) => {
                        let (why, text, at) = why(&not);
                        disks::WasCutOff {
                            name,
                            target,
                            change,
                            reversible,
                            written,
                            most,
                            why,
                            text,
                            at,
                        }
                        .into()
                    }
                    _ => disks::Over {
                        name,
                        target,
                        change,
                    }
                    .into(),
                });
            }
            told.push(changes::Telling::Told);
        }
        Err(not) => {
            let (why, text, at) = why(&not);
            told.push(disks::Untold { why, text, at }.into());
        }
    }
    told
}

fn ended(outcome: Outcome) -> change::Changing {
    match outcome {
        Outcome::Done {
            windows_checks,
            restart,
        } => disks::Done {
            windows_checks,
            restart,
        }
        .into(),
        Outcome::NotKnown(not) => {
            let (why, text, at) = why(&not);
            disks::NotKnown { why, text, at }.into()
        }
        Outcome::NotDone(not) => {
            let (why, text, at) = why(&not);
            disks::NotDone { why, text, at }.into()
        }
        Outcome::CutOff(CutOff {
            why: not,
            reversible,
            written,
            most,
        }) => {
            let (why, text, at) = why(&not);
            disks::CutOff {
                reversible,
                written,
                most,
                why,
                text,
                at,
            }
            .into()
        }
    }
}

/// Tells a client how far a change is, and what came of it.
struct Reporter {
    changer: Arc<Changer>,
    asked: Option<change::ChangingFrom>,
    work: Option<Arc<Work>>,
    /// What was told last.
    far: (u64, u64),
    /// What is there of a disk image, as far as it isn't told yet, once the rest is wanted.
    there: Option<VecDeque<(u64, [u8; 32])>>,
    has_wanted: bool,
}

impl Reporter {
    fn new(changer: Arc<Changer>, from: change::ChangingFrom) -> Self {
        Self {
            changer,
            asked: Some(from),
            work: None,
            far: (0, 0),
            there: None,
            has_wanted: false,
        }
    }
}

/// The next stretches, as many as a message has room for, as `disks.contract` lays them out.
pub(crate) fn packed(there: &mut VecDeque<(u64, [u8; 32])>) -> Vec<u8> {
    let some = there.drain(..there.len().min(PIECE / 40));
    let each = some.map(|(end, digest)| [&end.to_le_bytes()[..], &digest].concat());
    each.flatten().collect()
}

fn find(changer: &Arc<Changer>, asked: change::ChangingFrom) -> ByName {
    use change::ChangingFrom as From;
    match asked {
        From::Make(asked) => {
            let (target, change) = (
                Target::from_bytes(&asked.target),
                Change::from_bytes(&asked.change),
            );
            match target.zip(change) {
                Some((target, change)) => match changer.begin(Name(asked.name), target, change) {
                    Ok(work) => ByName::Work(work),
                    Err(why) => ByName::Over(Outcome::NotDone(why)),
                },
                None => ByName::Over(Outcome::NotDone(Why::Changed)),
            }
        }
        From::Resume(asked) => {
            let way = if asked.finish {
                Way::Finish
            } else {
                Way::Reverse
            };
            match changer.go_on(Name(asked.name), way) {
                Ok(work) => ByName::Work(work),
                Err(_) => changer.known(Name(asked.name)),
            }
        }
        From::Await(asked) => changer.known(Name(asked.name)),
    }
}

impl Source<change::Changing> for Reporter {
    fn next(&mut self) -> Answer<'_, change::Changing> {
        Box::pin(async move {
            if let Some(asked) = self.asked.take() {
                let changer = self.changer.clone();
                let found = tokio::task::spawn_blocking(move || find(&changer, asked)).await;
                match found.map_err(|_| Failed::default())? {
                    ByName::Work(work) => self.work = Some(work),
                    ByName::Over(outcome) => return Ok(ended(outcome)),
                    ByName::None => return Ok(change::Changing::NoChange),
                }
            }
            let work = self.work.clone().ok_or_else(Failed::default)?;
            let (mut outcome, mut wants) = (work.outcome.subscribe(), work.wants.subscribe());
            loop {
                if self.there.is_none()
                    && let Some(there) = wants.borrow_and_update().clone()
                {
                    self.there = Some(there.iter().copied().collect());
                }
                // Someone else can give it already.
                if let Some(there) = self
                    .there
                    .as_mut()
                    .filter(|_| !self.has_wanted && !work.is_fed())
                {
                    let stretches = packed(there);
                    if !stretches.is_empty() {
                        return Ok(disks::Has { stretches }.into());
                    }
                    self.has_wanted = true;
                    return Ok(change::Changing::Wants);
                }
                if let Some(over) = outcome.borrow_and_update().clone() {
                    return Ok(ended(over));
                }
                let far = work.progress();
                if far != self.far {
                    self.far = far;
                    return Ok(disks::Far {
                        done: far.0,
                        of: far.1,
                    }
                    .into());
                }
                tokio::select! {
                    _ = outcome.changed() => {}
                    _ = wants.changed() => {}
                    () = tokio::time::sleep(OFTEN) => {}
                }
            }
        })
    }
}

/// What running the server's bindings gives [`ClientJournal::new`].
pub type ServerKinds<S> = disks::server::Kinds<S, (), Arc<[u8]>, (), ()>;

/// The journal that the client's application attached there, for the server to use over the session. It can't be reached once the session is
/// over, and the application then attaches the one of the next.
///
/// The server calls it from threads of its own. A call waits for the other computer, and panics in async code.
pub struct ClientJournal<S: Session> {
    kinds: ServerKinds<S>,
    runtime: Handle,
}

fn lost(refusal: &Refusal) -> io::Error {
    io::Error::other(format!(
        "the session with the other computer is over: {refusal}"
    ))
}

fn ended_early<T>(_: End) -> io::Result<T> {
    Err(io::Error::other(
        "the session with the other computer ended",
    ))
}

impl<S: Session> ClientJournal<S> {
    /// The journal, from what running the server's bindings gave.
    ///
    /// # Panics
    ///
    /// It is made outside a Tokio runtime.
    #[must_use]
    pub fn new(kinds: ServerKinds<S>) -> Self {
        Self {
            kinds,
            runtime: Handle::current(),
        }
    }

    /// Asks the client, and waits for what it says, which async code can't. What is asked is a task of the runtime's, which is dropped with it, so that a
    /// program can end while it waits.
    fn ask<T: Send + 'static, F: Future<Output = io::Result<T>> + Send + 'static>(
        &self,
        asks: impl FnOnce(ServerKinds<S>) -> F,
    ) -> io::Result<T> {
        let (tell, told) = oneshot::channel();
        let asking = asks(self.kinds.clone());
        self.runtime.spawn(async move {
            let _ = tell.send(asking.await);
        });
        let ends = |_| {
            Err(io::Error::other(
                "the program stopped before the other computer answered",
            ))
        };
        told.blocking_recv().unwrap_or_else(ends)
    }

    async fn judged<R: contracts_behaviors::typed::Typed>(
        mut said: Awaited<R>,
        judge: impl Fn(R) -> io::Result<()>,
    ) -> io::Result<()> {
        match said.next().await {
            Next::Received(said) => judge(said),
            Next::End(end) => ended_early(end),
        }
    }
}

impl<S: Session> Journal for ClientJournal<S> {
    fn changes(&self) -> io::Result<Vec<Name>> {
        self.ask(|kinds| async move {
            let asked = kinds.which.open_awaited_when_room(disks::Which, ()).await;
            let (mut said, mut names) = (asked.map_err(|refusal| lost(&refusal))?, Vec::new());
            loop {
                match said.next().await {
                    Next::Received(which::Received::Name(it)) => names.push(Name(it.name)),
                    Next::Received(which::Received::Named) => return Ok(names),
                    Next::Received(which::Received::Unnamed(it)) => {
                        return Err(io::Error::other(it.reason));
                    }
                    Next::End(end) => return ended_early(end),
                }
            }
        })
    }

    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
        self.ask(|kinds| async move {
            let asked = kinds
                .recall
                .open_awaited_when_room(disks::Recall { name: change.0 }, ())
                .await;
            let mut said = asked.map_err(|refusal| lost(&refusal))?;
            let (mut records, mut record) = (Vec::new(), Vec::new());
            loop {
                match said.next().await {
                    Next::Received(recall::Received::Recorded(it)) => record.extend(it.piece),
                    Next::Received(recall::Received::RecordEnds) => {
                        records.push(std::mem::take(&mut record))
                    }
                    Next::Received(recall::Received::Recalled) => return Ok(records),
                    Next::Received(recall::Received::Lost(it)) => {
                        return Err(io::Error::other(it.reason));
                    }
                    Next::End(end) => return ended_early(end),
                }
            }
        })
    }

    fn add(&self, change: Name, record: &[u8]) -> io::Result<()> {
        let record = record.into();
        self.ask(|kinds| async move {
            let asked = kinds
                .keep
                .open_awaited_when_room(disks::Keep { name: change.0 }, record)
                .await;
            let judge = |said| match said {
                keep::Received::Safe => Ok(()),
                keep::Received::Unsafe(it) => Err(io::Error::other(it.reason)),
            };
            Self::judged(asked.map_err(|refusal| lost(&refusal))?, judge).await
        })
    }

    fn erase(&self, change: Name) -> io::Result<()> {
        self.ask(|kinds| async move {
            let asked = kinds
                .erase
                .open_awaited_when_room(disks::Erase { name: change.0 }, ())
                .await;
            let judge = |said| match said {
                erase::Received::Safe => Ok(()),
                erase::Received::Unsafe(it) => Err(io::Error::other(it.reason)),
            };
            Self::judged(asked.map_err(|refusal| lost(&refusal))?, judge).await
        })
    }
}

/// The channel that a disk image comes through.
pub(crate) fn channel() -> (mpsc::Sender<Fed>, mpsc::Receiver<Fed>) {
    mpsc::channel(4)
}
