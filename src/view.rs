// SPDX-License-Identifier: BUSL-1.1
//! A part of a disk shown as a file, for a tool to work on. What the tool writes where the old filesystem has something is held back, and
//! the rest goes to the disk at once. So the disk keeps the whole old filesystem until all that is held back is written.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::engine::{Device, Piece};

#[cfg(target_os = "linux")]
use crate::fuse::{Showing, show};

/// Only Linux shows a view.
#[cfg(not(target_os = "linux"))]
enum Showing {}
#[cfg(not(target_os = "linux"))]
fn show(_: Arc<Shown>, _: &Path) -> io::Result<Showing> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(crate) const BLOCK: u64 = 4096;

/// Which blocks of a filesystem have something, one bit each. Past its end, all do.
#[derive(Clone, Debug)]
pub(crate) struct InUse(Vec<u8>);

impl InUse {
    pub(crate) fn all() -> Self {
        Self(Vec::new())
    }

    pub(crate) fn none(length: u64) -> Self {
        Self(vec![0; length.div_ceil(BLOCK * 8) as usize])
    }

    pub(crate) fn of(bits: Vec<u8>) -> Self {
        Self(bits)
    }

    pub(crate) fn free(&mut self, block: u64) {
        if let Some(bits) = self.0.get_mut((block / 8) as usize) {
            *bits &= !(1 << (block % 8));
        }
    }

    pub(crate) fn take(&mut self, block: u64) {
        if let Some(bits) = self.0.get_mut((block / 8) as usize) {
            *bits |= 1 << (block % 8);
        }
    }

    pub(crate) fn has(&self, block: u64) -> bool {
        self.0
            .get((block / 8) as usize)
            .is_none_or(|bits| bits >> (block % 8) & 1 == 1)
    }

    /// Everything from `block` on is free, as in a part that is to grow.
    pub(crate) fn free_from(&mut self, block: u64, end: u64) {
        self.0
            .resize(self.0.len().max(end.div_ceil(8) as usize), 0xFF);
        (block..end).for_each(|block| self.free(block));
    }

    /// How many bytes are in use from `from` on, to `end`.
    pub(crate) fn bytes(&self, from: u64, end: u64) -> u64 {
        (from / BLOCK..end / BLOCK)
            .filter(|&block| self.has(block))
            .count() as u64
            * BLOCK
    }
}

#[derive(Default)]
struct State {
    held: BTreeMap<u64, Vec<u8>>,
    /// How much went to the disk.
    written: u64,
    size: u64,
    failed: Option<Failed>,
}

/// Why the tool could not go on.
#[derive(Debug)]
pub(crate) enum Failed {
    Disk {
        error: io::Error,
        at: u64,
    },
    /// More was held back than there is room for.
    TooMuch,
}

pub(crate) struct Shown {
    disk: Arc<dyn Device>,
    from: u64,
    length: u64,
    in_use: InUse,
    /// The most bytes to hold back.
    most: u64,
    /// How much at the start is shown as zeros until it is written, whatever is there.
    blank: u64,
    state: Mutex<State>,
    /// Nothing that is read from the disk is given any more. It is apart from the state, which a read that the disk doesn't answer keeps.
    ended: AtomicBool,
}

/// The view, for as long as it is held.
pub(crate) struct View {
    shown: Arc<Shown>,
    session: Option<Showing>,
    folder: PathBuf,
}

impl View {
    /// Shows `length` bytes of the disk from `from` on, as a file in a new folder in `among`.
    pub(crate) fn of(
        disk: Arc<dyn Device>,
        (from, length): (u64, u64),
        in_use: InUse,
        most: u64,
        among: &Path,
    ) -> io::Result<Self> {
        Self::show(disk, (from, length), in_use, most, 0, among)
    }

    /// The same, but the first MiB is shown as zeros, as something else is there. It has to be in use.
    pub(crate) fn blank(
        disk: Arc<dyn Device>,
        place: (u64, u64),
        in_use: InUse,
        most: u64,
        among: &Path,
    ) -> io::Result<Self> {
        Self::show(disk, place, in_use, most, 1 << 20, among)
    }

    fn show(
        disk: Arc<dyn Device>,
        (from, length): (u64, u64),
        in_use: InUse,
        most: u64,
        blank: u64,
        among: &Path,
    ) -> io::Result<Self> {
        let state = State {
            size: length,
            ..State::default()
        };
        let shown = Arc::new(Shown {
            disk,
            from,
            length,
            in_use,
            most,
            blank,
            state: Mutex::new(state),
            ended: AtomicBool::new(false),
        });
        let folder = among.join(format!("portal-disks-{}", crate::Name::new()));
        std::fs::create_dir(&folder)?;
        let session = show(shown.clone(), &folder);
        let session = session.inspect_err(|_| {
            let _ = std::fs::remove_dir(&folder);
        })?;
        Ok(Self {
            shown,
            session: Some(session),
            folder,
        })
    }

    pub(crate) fn file(&self) -> PathBuf {
        self.folder.join("part")
    }

    /// How many bytes went to the disk so far.
    pub(crate) fn written(&self) -> u64 {
        self.shown.state().written
    }

    /// Lets go of the disk, though a program can still have the file open, which then can't read on. What is left of it goes once no program has,
    /// which is waited for, but not for long.
    pub(crate) fn end(self) {
        self.shown.ended.store(true, Ordering::SeqCst);
        let (goes, gone) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(self);
            let _ = goes.send(());
        });
        let _ = gone.recv_timeout(Duration::from_secs(1));
    }

    /// Why the tool could not go on, if it was the view.
    pub(crate) fn failed(&self) -> Option<Failed> {
        self.shown.state().failed.take()
    }

    /// The first bytes as the tool left them.
    pub(crate) fn first(&self, length: u64) -> Result<Vec<u8>, Failed> {
        self.shown.read(0, length)
    }

    /// What was held back and isn't as it was, with what is on the disk in its place.
    pub(crate) fn held(&self) -> Result<Vec<Piece>, Failed> {
        let shown = &self.shown;
        let held = shown.state().held.clone();
        let mut pieces = Vec::new();
        for (block, new) in held {
            let at = shown.from + block * BLOCK;
            let mut old = vec![0; new.len()];
            shown
                .disk
                .read_at(&mut old, at)
                .map_err(|error| Failed::Disk { error, at })?;
            if old != new {
                pieces.push(Piece { at, old, new });
            }
        }
        Ok(pieces)
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // It is unmounted as the session goes.
        self.session = None;
        let _ = std::fs::remove_dir(&self.folder);
    }
}

impl Shown {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn read(&self, at: u64, size: u64) -> Result<Vec<u8>, Failed> {
        let state = self.state();
        let end = (at + size).min(state.size).max(at);
        // A tool can make the file longer or shorter. What is past the part is zeros.
        let mut bytes = vec![0; (end - at) as usize];
        let there = end.min(self.length);
        if at < there {
            let place = self.from + at;
            let failed = |error| Failed::Disk { error, at: place };
            self.disk
                .read_at(&mut bytes[..(there - at) as usize], place)
                .map_err(failed)?;
            let blank = self.blank.clamp(at, there) - at;
            bytes[..blank as usize].fill(0);
        }
        for (block, held) in state.held.range(at / BLOCK..end.div_ceil(BLOCK)) {
            let start = block * BLOCK;
            let (first, last) = (start.max(at), (start + held.len() as u64).min(end));
            if first < last {
                let from = (first - start) as usize..(last - start) as usize;
                bytes[(first - at) as usize..(last - at) as usize].copy_from_slice(&held[from]);
            }
        }
        Ok(bytes)
    }

    /// What the tool is told. It waits for as long as it has no answer, so it has one even if this goes wrong in a way that no one thought of.
    pub(crate) fn answer<T>(
        &self,
        at: u64,
        does: impl FnOnce() -> Result<T, Failed>,
    ) -> io::Result<T> {
        let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(does));
        let went = went.unwrap_or_else(|_| {
            let error = io::Error::other("the view of the part failed");
            Err(Failed::Disk {
                error,
                at: self.from + at,
            })
        });
        // A change can have begun there while it was read.
        if self.ended.load(Ordering::SeqCst) {
            return Err(io::Error::other("the view of the part is over"));
        }
        went.map_err(|failed| self.fail(failed))
    }

    pub(crate) fn write(&self, at: u64, bytes: &[u8]) -> Result<(), Failed> {
        let mut state = self.state();
        let end = at + bytes.len() as u64;
        if end > self.length {
            let error = io::Error::other("the tool wrote past the end of the part");
            return Err(Failed::Disk {
                error,
                at: self.from + self.length,
            });
        }
        let mut now = at;
        while now < end {
            let block = now / BLOCK;
            // As many blocks at once as are free, or one that is held back.
            let (held, last) = (self.in_use.has(block), end.div_ceil(BLOCK));
            let next = if held {
                block + 1
            } else {
                (block..last)
                    .find(|&next| self.in_use.has(next))
                    .unwrap_or(last)
            };
            let until = (next * BLOCK).min(end);
            let piece = &bytes[(now - at) as usize..(until - at) as usize];
            let start = block * BLOCK;
            if held {
                if !state.held.contains_key(&block) {
                    if (state.held.len() as u64 + 1) * BLOCK > self.most {
                        return Err(Failed::TooMuch);
                    }
                    let mut old = vec![0; BLOCK.min(self.length - start) as usize];
                    let place = self.from + start;
                    if start >= self.blank {
                        self.disk
                            .read_at(&mut old, place)
                            .map_err(|error| Failed::Disk { error, at: place })?;
                    }
                    state.held.insert(block, old);
                }
                if let Some(held) = state.held.get_mut(&block) {
                    held[(now - start) as usize..(until - start) as usize].copy_from_slice(piece);
                }
            } else {
                let place = self.from + now;
                self.disk
                    .write_at(piece, place)
                    .map_err(|error| Failed::Disk { error, at: place })?;
                state.written += until - now;
            }
            now = until;
        }
        state.size = state.size.max(end);
        Ok(())
    }

    /// How long the file is.
    pub(crate) fn size(&self) -> u64 {
        self.state().size
    }

    pub(crate) fn cut_to(&self, size: u64) {
        self.state().size = size;
    }

    /// What the tool is told of a failure, which is kept to say more of it.
    fn fail(&self, failed: Failed) -> io::Error {
        self.state().failed.get_or_insert(failed);
        io::Error::other("the view of the part failed")
    }
}
