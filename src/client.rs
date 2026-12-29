// SPDX-License-Identifier: BUSL-1.1
//! The computer that the person is at.

use std::fmt;

use contracts_behaviors::typed::{Awaited, End, Next};
use contracts_behaviors::{ConversationId, Refusal, Session};

use crate::disk::{Disk, Etag, Has, Holds, Part, Space, Table, Use};
use crate::disks::{self, List, list};

/// The client's bindings for one session, which the application passes with its own.
pub type ClientBindings = disks::client::Bindings<()>;

/// What running the client's bindings gives [`Client::new`].
pub type ClientKinds<S> = disks::client::Kinds<S, ()>;

/// The most messages about one disk, and the most disks. No server of this library's comes near them, and one that sends without end
/// is stopped at them.
const ABOUT_ONE: usize = 20_000;
const DISKS: usize = 1_000;

/// Sees the other computer's disks, in one session.
pub struct Client<S: Session>(ClientKinds<S>);

impl<S: Session> Clone for Client<S> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<S: Session> Client<S> {
    /// The bindings, which the application passes with its own as it starts its side.
    #[must_use]
    pub fn bindings() -> ClientBindings {
        disks::client::Bindings {
            list: list::Client::new(),
        }
    }

    /// The client, from what running its bindings gave.
    #[must_use]
    pub fn new(kinds: ClientKinds<S>) -> Self {
        Self(kinds)
    }

    /// Asks for the server's disks, which it then reads. They come from [`Listing::next`]. Four listings can go on at once, and the
    /// next waits for one of them to be done with.
    ///
    /// # Errors
    ///
    /// They can't be asked for.
    pub async fn list(&self) -> Result<Listing<S>, NotListed> {
        let said = self.0.list.open_awaited_when_room(List, ()).await;
        let said = said.map_err(|refusal| match refusal {
            Refusal::SessionOver | Refusal::Closed => NotListed::Lost,
            _ => NotListed::Fault,
        })?;
        Ok(Listing {
            kinds: self.0.clone(),
            id: said.id(),
            said,
            disk: None,
            about: 0,
            disks: 0,
            ended: None,
        })
    }
}

/// The server's disks, as they come. Dropping it ends the listing.
pub struct Listing<S: Session> {
    kinds: ClientKinds<S>,
    id: ConversationId,
    said: Awaited<list::Received>,
    /// The disk that is coming.
    disk: Option<Coming>,
    /// How many messages came of it, and how many disks came.
    about: usize,
    disks: usize,
    /// How it ended, once it has.
    ended: Option<Result<(), NotListed>>,
}

/// A disk of which not all has come.
struct Coming {
    disk: Disk,
    /// Whether it was said what the disk, or the last part, has.
    told: bool,
}

impl<S: Session> Listing<S> {
    /// The next disk that the server has read, in no order; none if there are no more. If this is dropped as it waits, nothing is
    /// lost.
    ///
    /// # Errors
    ///
    /// Why no more come, though there can be more. Those before are good.
    pub async fn next(&mut self) -> Result<Option<Disk>, NotListed> {
        loop {
            if let Some(ended) = &self.ended {
                return ended.clone().map(|()| None);
            }
            match self.take().await {
                Ok(Some(disk)) => return Ok(Some(disk)),
                Ok(None) => {}
                Err(why) => {
                    self.ended = Some(Err(why));
                    self.stop();
                }
            }
        }
    }

    /// All the disks that [`next`](Self::next) hasn't given, in the order of their names.
    ///
    /// # Errors
    ///
    /// Why they can't all be had.
    pub async fn whole(mut self) -> Result<Vec<Disk>, NotListed> {
        let mut disks = Vec::new();
        while let Some(disk) = self.next().await? {
            disks.push(disk);
        }
        // A longer name is a later one: sdaa comes after sdz.
        disks.sort_by(|a, b| (a.name.len(), &a.name).cmp(&(b.name.len(), &b.name)));
        Ok(disks)
    }

    /// Takes one message, and gives a disk that it was the last of.
    async fn take(&mut self) -> Result<Option<Disk>, NotListed> {
        use list::Received as Said;
        let said = match self.said.next().await {
            Next::Received(said) => said,
            Next::End(End::Lost) => return Err(NotListed::Lost),
            Next::End(_) => return Err(NotListed::Fault),
        };
        self.about += 1;
        if self.about > ABOUT_ONE {
            return Err(NotListed::Fault);
        }
        let said = match said {
            Said::Unlisted(it) => return Err(NotListed::Unlisted(shown(&it.reason))),
            Said::Listed if self.disk.is_none() => {
                self.ended = Some(Ok(()));
                return Ok(None);
            }
            Said::Disk(it) if self.disk.is_none() && self.disks < DISKS => {
                (self.about, self.disks) = (0, self.disks + 1);
                let disk = Disk {
                    name: shown(&it.name),
                    model: shown(&it.model),
                    serial: shown(&it.serial),
                    attached: shown(&it.attached),
                    length: it.length,
                    sector: it.sector,
                    removable: it.removable,
                    read_only: it.read_only,
                    has: Has::Whole(Holds::Unknown),
                    uses: Vec::new(),
                    etag: Etag(it.etag),
                };
                self.disk = Some(Coming { disk, told: false });
                return Ok(None);
            }
            Said::Read => {
                let whole = self.disk.take().filter(|coming| coming.told);
                return whole
                    .map(|coming| Some(coming.disk))
                    .ok_or(NotListed::Fault);
            }
            said => said,
        };
        let coming = self.disk.as_mut().ok_or(NotListed::Fault)?;
        coming.hear(said).ok_or(NotListed::Fault)?;
        Ok(None)
    }

    fn stop(&self) {
        // It is refused where the conversation has ended, which is as well.
        let _ = self.kinds.cancel(self.id, "");
    }
}

impl<S: Session> Drop for Listing<S> {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Coming {
    /// Adds what was said to the disk; none if it says nothing of a disk that has come so far.
    fn hear(&mut self, said: list::Received) -> Option<()> {
        use list::Received as Said;
        let holds = match said {
            Said::Gpt => return self.has(Has::Parts(Table::Gpt, Vec::new())),
            Said::Mbr => return self.has(Has::Parts(Table::Mbr, Vec::new())),
            Said::Missized(it) => return self.has(Has::Missized(it.sector)),
            Said::Free(it) => {
                let (start, length) = (it.start, it.length);
                return self.space(Space::Free { start, length });
            }
            Said::Part(it) => {
                self.space(Space::Part(Part {
                    number: it.number,
                    name: shown(&it.name),
                    start: it.start,
                    length: it.length,
                    holds: Holds::Unknown,
                    uses: Vec::new(),
                }))?;
                self.told = false;
                return Some(());
            }
            Said::Mounted(it) => return self.used(Use::Mounted(shown(&it.at))),
            Said::Swapping => return self.used(Use::Swap),
            Said::Under(it) => return self.used(Use::Under(shown(&it.device))),
            Said::Open(it) => return self.used(Use::Open(shown(&it.program))),
            Said::Filesystem(it) => Holds::Filesystem {
                kind: shown(&it.kind),
                name: shown(&it.name),
                used: it.counted.then_some(it.used),
            },
            Said::Swap(it) => Holds::Swap { asleep: it.asleep },
            Said::Encrypted(it) => Holds::Encrypted(shown(&it.kind)),
            Said::Member(it) => Holds::Member(shown(&it.kind)),
            Said::Empty => Holds::Empty,
            Said::Unknown => Holds::Unknown,
            Said::Unread(it) => Holds::Unread(shown(&it.reason)),
            Said::Disk(_) | Said::Read | Said::Listed | Said::Unlisted(_) => return None,
        };
        if self.told {
            return None;
        }
        match self.last() {
            None => self.disk.has = Has::Whole(holds),
            Some(part) => part.holds = holds,
        }
        self.told = true;
        Some(())
    }

    fn has(&mut self, has: Has) -> Option<()> {
        if self.told {
            return None;
        }
        (self.disk.has, self.told) = (has, true);
        Some(())
    }

    fn space(&mut self, space: Space) -> Option<()> {
        match &mut self.disk.has {
            Has::Parts(_, spaces) if self.told => spaces.push(space),
            _ => return None,
        }
        Some(())
    }

    fn used(&mut self, by: Use) -> Option<()> {
        if !self.told {
            return None;
        }
        match self.last() {
            Some(part) => part.uses.push(by),
            None => self.disk.uses.push(by),
        }
        Some(())
    }

    /// The part that came last, which is what is spoken of; none before the first.
    fn last(&mut self) -> Option<&mut Part> {
        let Has::Parts(_, spaces) = &mut self.disk.has else {
            return None;
        };
        spaces.iter_mut().rev().find_map(|space| match space {
            Space::Part(part) => Some(part),
            Space::Free { .. } => None,
        })
    }
}

/// `text` from the other computer, with what would change how the text around it is shown replaced.
fn shown(text: &str) -> String {
    let changes = |c: char| {
        c.is_control()
            || matches!(c, '\u{61c}' | '\u{2028}' | '\u{2029}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let keep = |c| if changes(c) { '\u{fffd}' } else { c };
    text.chars().map(keep).collect()
}

/// Why the disks are not listed, or not all of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotListed {
    /// The server can't tell which disks it has, and why, for a person to read.
    Unlisted(String),
    /// The session ended.
    Lost,
    /// The two computers' libraries don't understand each other.
    Fault,
}

impl fmt::Display for NotListed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unlisted(why) => {
                write!(f, "the other computer can't tell which disks it has: {why}")
            }
            Self::Lost => f.write_str("the session with the other computer ended"),
            Self::Fault => f.write_str("the other computer answered with something else"),
        }
    }
}

impl std::error::Error for NotListed {}
