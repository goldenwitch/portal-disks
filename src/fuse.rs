// SPDX-License-Identifier: BUSL-1.1
//! A view shown as a file, by FUSE.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use fuser::{
    BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, Generation,
    INodeNo, LockOwner, MountOption, OpenFlags, ReplyAttr, ReplyData, ReplyEmpty, ReplyEntry,
    ReplyWrite, Request, SetAttr, WriteFlags,
};

use crate::view::{BLOCK, Shown};

/// It is shown for as long as this is held.
pub(crate) type Showing = BackgroundSession;

/// Shows a view as the file `part` in a folder.
pub(crate) fn show(shown: Arc<Shown>, folder: &Path) -> io::Result<Showing> {
    let mut config = Config::default();
    config.mount_options = vec![MountOption::FSName("portal-disks".to_owned())];
    fuser::spawn_mount(Files(shown), folder, &config)
}

/// What the kernel asks for: a folder with one file in it.
struct Files(Arc<Shown>);

/// Nothing is kept by the kernel, since the size can change.
const NOT_KEPT: Duration = Duration::ZERO;
const FILE: INodeNo = INodeNo(2);

impl Files {
    fn about(&self, which: INodeNo) -> FileAttr {
        let size = self.0.size();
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
            self.0.cut_to(size);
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
            Err(_) => reply.error(Errno::EIO),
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
            Err(_) => reply.error(Errno::EIO),
        }
    }
}
