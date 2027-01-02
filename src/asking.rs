// SPDX-License-Identifier: BUSL-1.1
//! The client's side of changes, and the journal that it keeps for the server.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use contracts_behaviors::typed::{Answer, Awaited, End, Given, Next, Source};
use contracts_behaviors::{ConversationId, Failed, Refusal, Session};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc, oneshot, watch};

use crate::bytes::u64_at;
use crate::change::{Change, CutOff, Outcome, Target, Why};
use crate::client::{Client, ClientKinds, shown};
use crate::disk::Use;
use crate::disks::{self, change, changes, erase, image, keep, look, range, recall, settle, which};
use crate::journal::{Journal, Name};
use crate::later::{Later, cut};

/// The most bytes of a record that are taken. A server that sends without end would fill this computer's memory.
const RECORD: usize = 1 << 30;

/// The most bytes of a disk image in one message.
const PIECE: usize = 65536;

/// The most stretches of a disk image that a server can have. No disk is so large.
const STRETCHES: usize = 1 << 22;

/// The stretches of a disk image that the server has: where each ends, and its digest.
type Stretches = Arc<[(u64, [u8; 32])]>;

/// The journal that the application keeps here for the server, if it does.
pub(crate) type Kept = Option<Arc<dyn Journal>>;

/// A record as it comes.
pub struct Coming {
    name: Name,
    record: Mutex<Vec<u8>>,
}

/// What the client's kinds are bound to, but for the listing.
pub(crate) struct Kinds {
    pub(crate) erase: erase::Client<Name>,
    pub(crate) image: image::Client<Mutex<Option<mpsc::Receiver<image::Sending>>>>,
    pub(crate) keep: keep::Client<Coming>,
    pub(crate) recall: recall::Client<Name>,
    pub(crate) which: which::Client<()>,
}

fn with<T>(journal: &Kept, ask: impl FnOnce(&dyn Journal) -> io::Result<T>) -> Result<T, String> {
    let journal = journal.as_ref().ok_or("this computer keeps no journal")?;
    ask(&**journal).map_err(|error| cut(&error.to_string(), 1024))
}

pub(crate) fn kinds(journal: Kept) -> Kinds {
    let (keeping, erasing, recalling, naming) =
        (journal.clone(), journal.clone(), journal.clone(), journal);
    Kinds {
        erase: erase::Client::new(erase::ClientSources {
            context: |asked: &disks::Erase| Name(asked.name),
            judging: move |name: Arc<Name>, _| {
                let journal = erasing.clone();
                Later::of(move || {
                    vec![match with(&journal, |journal| journal.erase(*name)) {
                        Ok(()) => erase::Judging::Safe,
                        Err(reason) => disks::Unsafe { reason }.into(),
                    }]
                })
            },
        }),
        image: image::Client::new(image::ClientSources {
            context: Given::<Mutex<Option<mpsc::Receiver<image::Sending>>>>::new(),
            sending: |pieces: Arc<Mutex<Option<_>>>, _| {
                Pieces(pieces.lock().unwrap_or_else(PoisonError::into_inner).take())
            },
        }),
        keep: keep::Client::new(keep::ClientSources {
            context: |asked: &disks::Keep| Coming {
                name: Name(asked.name),
                record: Mutex::default(),
            },
            judging: move |coming: Arc<Coming>, _| {
                let journal = keeping.clone();
                Later::of(move || {
                    let record = coming.record.lock().unwrap_or_else(PoisonError::into_inner);
                    let went = if record.len() > RECORD {
                        Err("the record is too long".to_owned())
                    } else {
                        with(&journal, |journal| journal.add(coming.name, &record))
                    };
                    vec![match went {
                        Ok(()) => keep::Judging::Safe,
                        Err(reason) => disks::Unsafe { reason }.into(),
                    }]
                })
            },
        })
        .on_piece(|coming, said| {
            let mut record = coming.record.lock().unwrap_or_else(PoisonError::into_inner);
            // One piece past the most says that it was too long.
            if record.len() <= RECORD {
                record.extend(said.piece);
            }
            std::future::ready(())
        })
        .in_order(),
        recall: recall::Client::new(recall::ClientSources {
            context: |asked: &disks::Recall| Name(asked.name),
            recalling: move |name: Arc<Name>, _| {
                let journal = recalling.clone();
                Later::of(
                    move || match with(&journal, |journal| journal.records(*name)) {
                        Ok(records) => {
                            let mut said = Vec::new();
                            for record in records {
                                let pieces = record.chunks(PIECE);
                                said.extend(pieces.map(|piece| {
                                    disks::Recorded {
                                        piece: piece.to_vec(),
                                    }
                                    .into()
                                }));
                                said.push(recall::Recalling::RecordEnds);
                            }
                            said.push(recall::Recalling::Recalled);
                            said
                        }
                        Err(reason) => vec![disks::Lost { reason }.into()],
                    },
                )
            },
        }),
        which: which::Client::new(which::ClientSources {
            context: |_| (),
            naming: move |_, _| {
                let journal = naming.clone();
                Later::of(move || match with(&journal, |journal| journal.changes()) {
                    Ok(names) => {
                        let names = names
                            .into_iter()
                            .map(|name| disks::Name { name: name.0 }.into());
                        names.chain([which::Naming::Named]).collect()
                    }
                    Err(reason) => vec![disks::Unnamed { reason }.into()],
                })
            },
        }),
    }
}

/// The pieces of a disk image, as the application gives them.
struct Pieces(Option<mpsc::Receiver<image::Sending>>);

impl Source<image::Sending> for Pieces {
    fn next(&mut self) -> Answer<'_, image::Sending> {
        Box::pin(async move {
            let pieces = self.0.as_mut().ok_or_else(Failed::default)?;
            pieces
                .recv()
                .await
                .ok_or_else(|| Failed::new("the disk image was given up"))
        })
    }
}

/// Why the server didn't answer as was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotAnswered {
    /// The server says why.
    Refused(Why),
    /// The server knows no change by that name, or none that it is at work on.
    NoChange,
    /// The session ended. A change can be going on. The application asks for it by its name in the next session.
    Lost,
    /// The two computers' libraries don't understand each other.
    Fault,
}

impl fmt::Display for NotAnswered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(why) => why.fmt(f),
            Self::NoChange => f.write_str("the other computer knows of no such change"),
            Self::Lost => f.write_str("the session with the other computer ended"),
            Self::Fault => f.write_str("the other computer answered with something else"),
        }
    }
}

impl std::error::Error for NotAnswered {}

fn refused(refusal: &Refusal) -> NotAnswered {
    match refusal {
        Refusal::SessionOver | Refusal::Closed => NotAnswered::Lost,
        _ => NotAnswered::Fault,
    }
}

fn over(end: &End) -> NotAnswered {
    match end {
        End::Lost => NotAnswered::Lost,
        _ => NotAnswered::Fault,
    }
}

fn why(code: u64, text: &str, at: u64) -> Result<Why, NotAnswered> {
    Why::of(code, shown(text), at).ok_or(NotAnswered::Fault)
}

/// A conversation that is cancelled as this is dropped. It is refused where it has ended, which is as well.
struct Asked<S: Session>(ClientKinds<S>, ConversationId);

impl<S: Session> Drop for Asked<S> {
    fn drop(&mut self) {
        let _ = self.0.cancel(self.1, "");
    }
}

/// The files of a part, which are open on the server. They are closed as this is dropped.
pub struct Files<S: Session> {
    folder: String,
    is_current: bool,
    said: Awaited<look::Received>,
    _asked: Asked<S>,
}

impl<S: Session> Files<S> {
    /// The folder on the server that they are in.
    #[must_use]
    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// Whether the files that were saved last are there. They can be missing from an NTFS whose Windows lost its power, where the server
    /// couldn't apply its log.
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.is_current
    }

    /// Returns once they are closed, though this is held: the server is to restart, or the session is over.
    pub async fn closed(&mut self) {
        let _ = self.said.next().await;
    }
}

/// What a change says as it goes on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Said {
    /// So many bytes are done, of so many if that is known.
    Far {
        done: u64,
        of: Option<u64>,
    },
    /// The server wants the disk image, from its start. It says so once, and the application gives it by [`Changing::feed`]. It isn't said
    /// where someone else gives it already.
    Wants,
    Over(Outcome),
}

/// What a change said that the application hasn't taken yet. It is taken in as it comes, so that one that is over makes room for another
/// whether or not anyone looks. Of how far it is, only the last word counts.
#[derive(Default)]
struct Heard {
    untaken: Mutex<Untaken>,
    more: Notify,
}

#[derive(Default)]
struct Untaken {
    wants: Option<Stretches>,
    far: Option<(u64, Option<u64>)>,
    over: Option<Result<Outcome, NotAnswered>>,
}

impl Heard {
    fn untaken(&self) -> MutexGuard<'_, Untaken> {
        self.untaken.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes in what is said, to its end, and gives whether the change is over by then. It can go on without being followed.
    async fn hear(&self, mut said: Awaited<change::Received>) -> bool {
        let mut there: Vec<(u64, [u8; 32])> = Vec::new();
        loop {
            let mut is_followed = true;
            let over = match said.next().await {
                Next::Received(change::Received::Far(it)) => {
                    self.untaken().far = Some((it.done, Some(it.of).filter(|&of| of > 0)));
                    None
                }
                Next::Received(change::Received::Has(it)) => {
                    if unpacked(&mut there, &it.stretches) {
                        continue;
                    }
                    is_followed = false;
                    Some(Err(NotAnswered::Fault))
                }
                Next::Received(change::Received::Wants) => {
                    self.untaken().wants = Some(there.as_slice().into());
                    None
                }
                Next::Received(last) => Some(outcome(last)),
                Next::End(end) => {
                    is_followed = false;
                    Some(Err(over(&end)))
                }
            };
            let is_last = over.is_some();
            self.untaken().over = over;
            self.more.notify_one();
            if is_last {
                return is_followed;
            }
        }
    }
}

/// Takes in stretches as `disks.contract` lays them out, and says whether they make sense after those before.
pub(crate) fn unpacked(there: &mut Vec<(u64, [u8; 32])>, stretches: &[u8]) -> bool {
    let mut last = there.last().map_or(0, |(end, _)| *end);
    let (stretches, rest) = stretches.as_chunks::<40>();
    for stretch in stretches {
        let end = u64_at(stretch, 0);
        if end <= last || there.len() == STRETCHES {
            return false;
        }
        there.push((end, std::array::from_fn(|n| stretch[8 + n])));
        last = end;
    }
    rest.is_empty()
}

fn outcome(last: change::Received) -> Result<Outcome, NotAnswered> {
    match last {
        change::Received::Done(it) => Ok(Outcome::Done {
            windows_checks: it.windows_checks,
            restart: it.restart,
        }),
        change::Received::NotKnown(it) => why(it.why, &it.text, it.at).map(Outcome::NotKnown),
        change::Received::NotDone(it) => match why(it.why, &it.text, it.at)? {
            // It says nothing of the change that has the name.
            Why::OtherChange => Err(NotAnswered::Refused(Why::OtherChange)),
            why => Ok(Outcome::NotDone(why)),
        },
        change::Received::CutOff(it) => why(it.why, &it.text, it.at).map(|why| {
            Outcome::CutOff(CutOff {
                why,
                reversible: it.reversible,
                written: it.written,
                most: it.most,
            })
        }),
        change::Received::NoChange => Err(NotAnswered::NoChange),
        // These aren't the last.
        change::Received::Far(_) | change::Received::Has(_) | change::Received::Wants => {
            Err(NotAnswered::Fault)
        }
    }
}

/// Waits until a change is over. That isn't known of one that is no longer followed.
async fn is_over(over: &mut watch::Receiver<bool>) {
    if over.wait_for(|over| *over).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// A change that the server is at work on. Dropping this doesn't stop it.
pub struct Changing<S: Session> {
    kinds: ClientKinds<S>,
    name: Name,
    heard: Arc<Heard>,
    following: Arc<dyn Followed>,
    over: watch::Receiver<bool>,
    /// What is there of the disk image.
    there: Stretches,
}

/// The conversation in which a change is followed, which ends once no one follows it.
trait Followed: Send + Sync {}

impl<S: Session> Followed for Following<S> {}

struct Following<S: Session>(ClientKinds<S>, ConversationId);

impl<S: Session> Drop for Following<S> {
    fn drop(&mut self) {
        // It is refused where the conversation has ended, which is as well.
        let _ = self.0.cancel(self.1, "");
    }
}

/// One that the server knows of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    pub name: Name,
    pub target: Target,
    pub change: Change,
    pub is: Is,
}

/// Where a change is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Is {
    UnderWay,
    /// It is done or not done. The journal has it until the application forgets it.
    Over,
    CutOff(CutOff),
}

impl<S: Session> Client<S> {
    /// How small and how large a part can be, in bytes. The server reads the filesystem for that, which can take minutes.
    ///
    /// # Errors
    ///
    /// What is in the way of a resize, or why there is no answer.
    pub async fn range(&self, target: &Target, number: u64) -> Result<(u64, u64), NotAnswered> {
        let asked = disks::Range {
            target: target.to_bytes(),
            number,
        };
        let said = self.kinds().range.open_awaited_when_room(asked, ()).await;
        let mut said = said.map_err(|refusal| refused(&refusal))?;
        // If this is dropped as it waits, another can be asked for at once.
        let _asked = Asked(self.kinds().clone(), said.id());
        match said.next().await {
            Next::Received(range::Received::Between(it)) => Ok((it.least, it.most)),
            Next::Received(range::Received::NoRange(it)) => {
                Err(NotAnswered::Refused(why(it.why, &it.text, it.at)?))
            }
            Next::End(end) => Err(over(&end)),
        }
    }

    /// Opens the files of part `number` of the disk that is `target`, or of the disk as a whole, where that has a filesystem and no parts.
    /// Nothing on the disk changes. They can be read for as long as what this gives is held, and no one can change that part meanwhile.
    ///
    /// # Errors
    ///
    /// Why they can't be opened, such as [`Why::NoFiles`].
    pub async fn files(
        &self,
        target: &Target,
        number: Option<u64>,
    ) -> Result<Files<S>, NotAnswered> {
        // 0 stands for the disk as a whole.
        if number == Some(0) {
            return Err(NotAnswered::Refused(Why::NoPart));
        }
        let asked = disks::Look {
            target: target.to_bytes(),
            number: number.unwrap_or(0),
        };
        let said = self.kinds().look.open_awaited_when_room(asked, ()).await;
        let said = said.map_err(|refusal| refused(&refusal))?;
        let asked = Asked(self.kinds().clone(), said.id());
        let mut files = Files {
            folder: String::new(),
            is_current: false,
            said,
            _asked: asked,
        };
        match files.said.next().await {
            Next::Received(look::Received::Seen(it)) => {
                files.folder = it.folder;
                files.is_current = it.current;
                Ok(files)
            }
            Next::Received(look::Received::NotSeen(it)) => {
                Err(NotAnswered::Refused(why(it.why, &it.text, it.at)?))
            }
            Next::Received(look::Received::Closed) => Err(NotAnswered::Fault),
            Next::End(end) => Err(over(&end)),
        }
    }

    /// Asks for a change to the disk that is `target`. `name` is a new one, which the application keeps to ask for the change by it
    /// later. Asked for twice by one name, it is made once.
    ///
    /// # Errors
    ///
    /// It can't be asked for.
    pub async fn make(
        &self,
        name: Name,
        target: &Target,
        change: &Change,
    ) -> Result<Changing<S>, NotAnswered> {
        change.is_short().map_err(NotAnswered::Refused)?;
        let (target, change) = (target.to_bytes(), change.to_bytes());
        self.changing(
            name,
            disks::Make {
                name: name.0,
                target,
                change,
            },
        )
        .await
    }

    /// Has a change that was cut off finished. A disk image is then wanted from its start again. What the disk has of it isn't sent, and is
    /// compared: with another one, it is cut off again, as [`Why::OtherImage`].
    ///
    /// # Errors
    ///
    /// It can't be asked for.
    pub async fn finish(&self, name: Name) -> Result<Changing<S>, NotAnswered> {
        self.changing(
            name,
            disks::Resume {
                name: name.0,
                finish: true,
            },
        )
        .await
    }

    /// Has a change that was cut off reversed, so that the disk has what it had.
    ///
    /// # Errors
    ///
    /// It can't be asked for.
    pub async fn reverse(&self, name: Name) -> Result<Changing<S>, NotAnswered> {
        self.changing(
            name,
            disks::Resume {
                name: name.0,
                finish: false,
            },
        )
        .await
    }

    /// Asks what becomes, or became, of a change.
    ///
    /// # Errors
    ///
    /// It can't be asked for.
    pub async fn follow(&self, name: Name) -> Result<Changing<S>, NotAnswered> {
        self.changing(name, disks::Await { name: name.0 }).await
    }

    async fn changing(
        &self,
        name: Name,
        asked: impl Into<change::Change>,
    ) -> Result<Changing<S>, NotAnswered> {
        let said = self.kinds().change.open_awaited_when_room(asked, ()).await;
        let said = said.map_err(|refusal| refused(&refusal))?;
        let (kinds, id, heard) = (self.kinds().clone(), said.id(), Arc::<Heard>::default());
        let (is_over, over) = watch::channel(false);
        let hearing = heard.clone();
        tokio::spawn(async move {
            is_over.send_replace(hearing.hear(said).await);
        });
        Ok(Changing {
            following: Arc::new(Following(kinds.clone(), id)),
            kinds,
            name,
            heard,
            over,
            there: Arc::default(),
        })
    }

    /// Stops a change. One in its last step is finished all the same.
    ///
    /// # Errors
    ///
    /// The server is at work on none by that name, which [`NotAnswered::NoChange`] says.
    pub async fn stop(&self, name: Name) -> Result<(), NotAnswered> {
        match self.settle(disks::Stop { name: name.0 }).await {
            Err(NotAnswered::Refused(Why::NoPart)) => Err(NotAnswered::NoChange),
            went => went,
        }
    }

    /// Has the journal erase its record of a change that is over, once the application needs its outcome no more, or of one that was cut
    /// off and is given up.
    ///
    /// # Errors
    ///
    /// It is under way, or the journal can't be reached.
    pub async fn forget(&self, name: Name) -> Result<(), NotAnswered> {
        self.settle(disks::Forget { name: name.0 }).await
    }

    async fn settle(&self, asked: impl Into<settle::Settle>) -> Result<(), NotAnswered> {
        let said = self.kinds().settle.open_awaited_when_room(asked, ()).await;
        match said.map_err(|refusal| refused(&refusal))?.next().await {
            Next::Received(settle::Received::Ended) => Ok(()),
            Next::Received(settle::Received::NotEnded(it)) => {
                Err(NotAnswered::Refused(why(it.why, &it.text, it.at)?))
            }
            Next::End(end) => Err(over(&end)),
        }
    }

    /// The changes that the server knows of.
    ///
    /// # Errors
    ///
    /// Why they can't be told, such as a journal that can't be reached.
    pub async fn changes(&self) -> Result<Vec<Known>, NotAnswered> {
        let said = self
            .kinds()
            .changes
            .open_awaited_when_room(disks::Changes, ())
            .await;
        let (mut said, mut known) = (said.map_err(|refusal| refused(&refusal))?, Vec::new());
        let read = |name, target: &[u8], change: &[u8], is| {
            let (target, change) = (Target::from_bytes(target), Change::from_bytes(change));
            let (target, change) = target.zip(change).ok_or(NotAnswered::Fault)?;
            Ok(Known {
                name: Name(name),
                target,
                change,
                is,
            })
        };
        // No server has so many disks.
        for _ in 0..10_000 {
            known.push(match said.next().await {
                Next::Received(changes::Received::UnderWay(it)) => {
                    read(it.name, &it.target, &it.change, Is::UnderWay)?
                }
                Next::Received(changes::Received::Over(it)) => {
                    read(it.name, &it.target, &it.change, Is::Over)?
                }
                Next::Received(changes::Received::WasCutOff(it)) => {
                    let why = why(it.why, &it.text, it.at)?;
                    let is = Is::CutOff(CutOff {
                        why,
                        reversible: it.reversible,
                        written: it.written,
                        most: it.most,
                    });
                    read(it.name, &it.target, &it.change, is)?
                }
                Next::Received(changes::Received::Told) => return Ok(known),
                Next::Received(changes::Received::Untold(it)) => {
                    return Err(NotAnswered::Refused(why(it.why, &it.text, it.at)?));
                }
                Next::End(end) => return Err(over(&end)),
            });
        }
        Err(NotAnswered::Fault)
    }
}

impl<S: Session> Changing<S> {
    /// What the change's name is.
    #[must_use]
    pub fn name(&self) -> Name {
        self.name
    }

    /// What the change says next. The last is [`Said::Over`]. If this is dropped as it waits, nothing is lost.
    ///
    /// # Errors
    ///
    /// Why no more is said. The change can be going on.
    pub async fn next(&mut self) -> Result<Said, NotAnswered> {
        loop {
            {
                let mut untaken = self.heard.untaken();
                if let Some(there) = untaken.wants.take() {
                    self.there = there;
                    return Ok(Said::Wants);
                }
                if let Some((done, of)) = untaken.far.take() {
                    return Ok(Said::Far { done, of });
                }
                if let Some(over) = &untaken.over {
                    return over.clone().map(Said::Over);
                }
            }
            self.heard.more.notified().await;
        }
    }

    /// Waits for the outcome, and passes over all else. That is not for a disk image, which has to be given before there is one.
    ///
    /// # Errors
    ///
    /// Why there is none.
    pub async fn outcome(&mut self) -> Result<Outcome, NotAnswered> {
        loop {
            if let Said::Over(outcome) = self.next().await? {
                return Ok(outcome);
            }
        }
    }

    /// Begins to give the disk image that the server wants, from its start.
    ///
    /// # Errors
    ///
    /// It can't be begun, or the change was over before there was room. [`Changing::next`] says how it ended.
    pub async fn feed(&self) -> Result<Feeding, NotAnswered> {
        let (pieces, taken) = mpsc::channel(1);
        let asked = disks::Image {
            name: self.name.0,
            from: self.there.last().map_or(0, |(end, _)| *end),
        };
        let mut over = self.over.clone();
        let said = tokio::select! {
            said = self.kinds.image.open_awaited_when_room(asked, Mutex::new(Some(taken))) => said,
            // It can be over before there is room.
            () = is_over(&mut over) => return Err(NotAnswered::Lost),
        };
        let mut said = said.map_err(|refusal| refused(&refusal))?;
        let (enough, all) = oneshot::channel();
        let (kinds, id, ending) = (
            self.kinds.clone(),
            said.id(),
            Arc::new(AtomicBool::new(false)),
        );
        let all_given = ending.clone();
        tokio::spawn(async move {
            let is_unwanted = async {
                is_over(&mut over).await;
                // The server answers once it was told that this was all.
                if all_given.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
            };
            // Until it has ended, since dropping it would leave what comes of it unknown.
            let took = tokio::select! {
                said = said.next() => matches!(said, Next::Received(image::Received::Enough)),
                () = is_unwanted => {
                    // No one wants the rest, and another change can have its disk image given.
                    let _ = kinds.cancel(id, "");
                    let _ = said.next().await;
                    false
                }
            };
            let _ = enough.send(took);
        });
        Ok(Feeding {
            pieces,
            all,
            ending,
            over: self.over.clone(),
            there: self.there.iter().copied().collect(),
            sum: Sha256::new(),
            at: 0,
            is_other: false,
            _following: self.following.clone(),
        })
    }
}

/// A disk image on its way. Dropping it before [`Feeding::end`] says that no more of it can be had, and the change is cut off.
pub struct Feeding {
    pieces: mpsc::Sender<image::Sending>,
    all: oneshot::Receiver<bool>,
    /// Whether it was said that this was all.
    ending: Arc<AtomicBool>,
    over: watch::Receiver<bool>,
    /// What the server has of it already, which is compared and not sent, and the digest of the first of that as far as this place.
    there: VecDeque<(u64, [u8; 32])>,
    sum: Sha256,
    at: u64,
    /// Whether it turned out to be another one.
    is_other: bool,
    /// The change is followed for as long as its disk image is given, to know when it is over.
    _following: Arc<dyn Followed>,
}

impl Feeding {
    /// Gives the next bytes, once the server has taken most of those before. What the server has of the disk image already is only compared.
    ///
    /// # Errors
    ///
    /// The server takes no more, and the change says why. Or it isn't the disk image that the server has the start of, which is
    /// [`Why::OtherImage`].
    pub async fn give(&mut self, bytes: &[u8]) -> Result<(), NotAnswered> {
        for piece in bytes.chunks(PIECE) {
            if *self.over.borrow() {
                return Err(NotAnswered::Lost);
            }
            let piece = self.compared(piece).await?;
            if piece.is_empty() {
                continue;
            }
            let piece = disks::Bytes {
                bytes: piece.to_vec(),
            }
            .into();
            self.pieces
                .send(piece)
                .await
                .map_err(|_| NotAnswered::Lost)?;
        }
        Ok(())
    }

    /// Compares what of `bytes` the server has, and gives the rest.
    async fn compared<'a>(&mut self, mut bytes: &'a [u8]) -> Result<&'a [u8], NotAnswered> {
        if self.is_other {
            return Err(NotAnswered::Refused(Why::OtherImage));
        }
        while let Some(&(end, digest)) = self.there.front().filter(|_| !bytes.is_empty()) {
            let (known, rest) = bytes.split_at(bytes.len().min((end - self.at) as usize));
            self.sum.update(known);
            (self.at, bytes) = (self.at + known.len() as u64, rest);
            if self.at == end {
                if <[u8; 32]>::from(self.sum.finalize_reset()) != digest {
                    return Err(self.other().await);
                }
                self.there.pop_front();
            }
            // Nothing here waits for anything, and others have to have their turn.
            tokio::task::yield_now().await;
        }
        Ok(bytes)
    }

    /// Tells the server that it has the start of another one.
    async fn other(&mut self) -> NotAnswered {
        self.is_other = true;
        self.ending.store(true, Ordering::SeqCst);
        let _ = self.pieces.send(image::Sending::Other).await;
        NotAnswered::Refused(Why::OtherImage)
    }

    /// Says that this was all of it. The change goes on until it has checked it.
    ///
    /// # Errors
    ///
    /// As for [`Feeding::give`]. One that ends before what the server has of it is another one too.
    pub async fn end(mut self) -> Result<(), NotAnswered> {
        if self.is_other || !self.there.is_empty() {
            return Err(self.other().await);
        }
        self.ending.store(true, Ordering::SeqCst);
        let sent = self.pieces.send(image::Sending::All).await;
        sent.map_err(|_| NotAnswered::Lost)?;
        if self.all.await == Ok(true) {
            Ok(())
        } else {
            Err(NotAnswered::Lost)
        }
    }
}

/// What a person can be told of what has a disk in use.
impl fmt::Display for Use {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Why::InUse(self.clone()).fmt(f)
    }
}
