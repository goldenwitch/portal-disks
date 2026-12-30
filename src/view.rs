// SPDX-License-Identifier: BUSL-1.1
//! A part of a disk shown as a file, for a tool to work on. What the tool writes where the old filesystem has something is held back, and
//! the rest goes to the disk at once. So the disk keeps the whole old filesystem until all that is held back is written.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use fuser::{
    BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, Generation,
    INodeNo, LockOwner, MountOption, OpenFlags, ReplyAttr, ReplyData, ReplyEmpty, ReplyEntry,
    ReplyWrite, Request, SetAttr, WriteFlags,
};

use crate::engine::{Device, Piece};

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

struct Shown {
    disk: Arc<dyn Device>,
    from: u64,
    length: u64,
    in_use: InUse,
    /// The most bytes to hold back.
    most: u64,
    /// How much at the start is shown as zeros until it is written, whatever is there.
    blank: u64,
    state: Mutex<State>,
}

/// The view, for as long as it is held.
pub(crate) struct View {
    shown: Arc<Shown>,
    session: Option<BackgroundSession>,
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
        });
        let folder = among.join(format!("portal-disks-{}", crate::Name::new()));
        std::fs::create_dir(&folder)?;
        let mut config = Config::default();
        config.mount_options = vec![MountOption::FSName("portal-disks".to_owned())];
        let session = fuser::spawn_mount(Files(shown.clone()), &folder, &config);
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
        drop(self.session.take());
        let _ = std::fs::remove_dir(&self.folder);
    }
}

impl Shown {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self, at: u64, size: u64) -> Result<Vec<u8>, Failed> {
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
    fn answer<T>(&self, at: u64, does: impl FnOnce() -> Result<T, Failed>) -> Result<T, Errno> {
        let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(does));
        let went = went.unwrap_or_else(|_| {
            let error = io::Error::other("the view of the part failed");
            Err(Failed::Disk {
                error,
                at: self.from + at,
            })
        });
        went.map_err(|failed| self.fail(failed))
    }

    fn write(&self, at: u64, bytes: &[u8]) -> Result<(), Failed> {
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

    /// What the tool is told of a failure, which is kept to say more of it.
    fn fail(&self, failed: Failed) -> Errno {
        self.state().failed.get_or_insert(failed);
        Errno::EIO
    }
}

/// What the kernel asks for: a folder with one file in it.
struct Files(Arc<Shown>);

/// Nothing is kept by the kernel, since the size can change.
const NOT_KEPT: Duration = Duration::ZERO;
const FILE: INodeNo = INodeNo(2);

impl Files {
    fn about(&self, which: INodeNo) -> FileAttr {
        let size = self.0.state().size;
        let then = SystemTime::UNIX_EPOCH;
        FileAttr {
            ino: which,
            size,
            blocks: size / 512,
            atime: then,
            mtime: then,
            ctime: then,
            crtime: then,
            kind: if which == FILE {
                FileType::RegularFile
            } else {
                FileType::Directory
            },
            perm: 0o700,
            nlink: 1,
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
            rdev: 0,
            blksize: BLOCK as u32,
            flags: 0,
        }
    }
}

impl Filesystem for Files {
    fn lookup(&self, _: &Request, _: INodeNo, name: &OsStr, reply: ReplyEntry) {
        if name == "part" {
            reply.entry(&NOT_KEPT, &self.about(FILE), Generation(0));
        } else {
            reply.error(Errno::ENOENT);
        }
    }

    fn getattr(&self, _: &Request, which: INodeNo, _: Option<FileHandle>, reply: ReplyAttr) {
        reply.attr(&NOT_KEPT, &self.about(which));
    }

    fn setattr(
        &self,
        _: &Request,
        which: INodeNo,
        set: SetAttr,
        _: Option<FileHandle>,
        _: bool,
        reply: ReplyAttr,
    ) {
        // Some tools cut a file to the size of the filesystem. The part has what it had.
        if let Some(size) = set.size {
            self.0.state().size = size;
        }
        reply.attr(&NOT_KEPT, &self.about(which));
    }

    fn fsync(&self, _: &Request, _: INodeNo, _: FileHandle, _: bool, reply: ReplyEmpty) {
        // The engine has the disk keep it all once the tool is done.
        reply.ok();
    }

    fn read(
        &self,
        _: &Request,
        _: INodeNo,
        _: FileHandle,
        at: u64,
        size: u32,
        _: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyData,
    ) {
        match self.0.answer(at, || self.0.read(at, u64::from(size))) {
            Ok(bytes) => reply.data(&bytes),
            Err(error) => reply.error(error),
        }
    }

    fn write(
        &self,
        _: &Request,
        _: INodeNo,
        _: FileHandle,
        at: u64,
        bytes: &[u8],
        _: WriteFlags,
        _: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        match self.0.answer(at, || self.0.write(at, bytes)) {
            Ok(()) => reply.written(bytes.len() as u32),
            Err(error) => reply.error(error),
        }
    }
}
