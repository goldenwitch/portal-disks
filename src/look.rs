// SPDX-License-Identifier: BUSL-1.1
//! Opens the files of a part without changing the disk. The disk is open to be read alone, and what its filesystem writes as it is opened,
//! such as what its log still has, is held back in memory.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

use crate::change::{Target, Why};
use crate::changer::{Changer, disk_failed};
use crate::disk::{Disk, Has, Holds, Use};
use crate::journal::Name;
use crate::server::{ReadOnly, listed};
use crate::view::{InUse, View};
use crate::{Format, holds};

/// How much of the start of a filesystem says where the rest of it is.
const START: u64 = 128 << 10;

/// What the system calls a filesystem, and how it is asked to open one. So a Btrfs has all its subvolumes, an XFS can be a copy of one that is
/// open, and a name can have any letter. An ext filesystem can ask for the whole computer to stop at an error, and isn't heeded.
fn known_as(kind: &str) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        "ntfs" => ("ntfs3", "iocharset=utf8"),
        "exfat" => ("exfat", "iocharset=utf8"),
        "fat" => ("vfat", "utf8=1"),
        "ext2" | "ext3" | "ext4" => ("ext4", "errors=continue"),
        "xfs" => ("xfs", "nouuid"),
        "btrfs" => ("btrfs", "subvolid=5"),
        "iso9660" => ("iso9660", "iocharset=utf8"),
        _ => return None,
    })
}

/// Files that are open.
struct Files {
    mounted: Box<dyn Send>,
    view: View,
    claimed: Box<dyn Send>,
}

impl Files {
    /// Closes them, also where a program still reads one.
    fn close(self) {
        drop(self.mounted);
        self.view.end();
        // Others can have the part only now that nothing reads it.
        drop(self.claimed);
    }
}

/// Where files are open.
pub(crate) struct Opened {
    pub(crate) folder: PathBuf,
    /// Whether the files that were saved last are there.
    pub(crate) is_current: bool,
}

/// One that a client asked for, until no one wants it.
pub(crate) struct Look {
    pub(crate) target: Target,
    /// The part's number, or 0 for the disk as a whole.
    number: u64,
    stop: AtomicBool,
    /// Where it starts on the disk, and how long it is, once that is known.
    place: Mutex<Option<(u64, u64)>>,
    /// Whoever opens or closes them has this until that is over.
    files: Mutex<Option<Files>>,
    /// Told as the server closes it.
    pub(crate) closed: Notify,
}

impl Look {
    pub(crate) fn new(target: Target, number: u64) -> Self {
        Self {
            target,
            number,
            stop: AtomicBool::new(false),
            place: Mutex::default(),
            files: Mutex::default(),
            closed: Notify::new(),
        }
    }

    fn files(&self) -> MutexGuard<'_, Option<Files>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn place(&self) -> MutexGuard<'_, Option<(u64, u64)>> {
        self.place.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether it has anything between these places on its disk. One that is still looked for can.
    pub(crate) fn touches(&self, from: u64, to: u64) -> bool {
        self.place()
            .is_none_or(|(start, length)| start < to && from < start.saturating_add(length))
    }

    /// Closes the files, or has them not opened. Nothing of it is left once this returns, whoever closed them.
    pub(crate) fn close(&self) {
        self.stop();
        let mut files = self.files();
        if let Some(files) = files.take() {
            files.close();
        }
        self.closed.notify_one();
    }

    /// Says that no one wants it any more. It is to be closed then.
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Opens the files.
    pub(crate) fn open(&self, changer: &Changer) -> Result<Opened, Why> {
        let mut open = self.files();
        let (disk, name) = self.find(changer)?;
        if changer.is_changing(&disk) {
            return Err(Why::Busy);
        }
        let (place, has, uses) = match (&disk.has, self.number) {
            (Has::Whole(has), 0) => ((0, disk.length), has, &[][..]),
            (_, number) => {
                let part = disk.part(number).ok_or(Why::NoPart)?;
                ((part.start, part.length), &part.holds, &part.uses[..])
            }
        };
        // A program that merely has it open is not in the way of a read.
        let holds = |by: &&Use| !matches!(by, Use::Open(_));
        if let Some(by) = uses.iter().chain(&disk.uses).find(holds) {
            return Err(Why::InUse(by.clone()));
        }
        let (kind, with) = match has {
            Holds::Filesystem { kind, .. } => known_as(kind),
            Holds::CutOff(_) => return Err(Why::Busy),
            Holds::Unread(said) => {
                let (at, said) = (place.0, said.clone());
                return Err(Why::Disk { at, said });
            }
            _ => None,
        }
        .ok_or(Why::NoFiles)?;
        *self.place() = Some(place);
        let computer = changer.computer();
        let claimed = computer.claim(&name, (self.number != 0).then_some(place.0));
        let claimed = claimed.map_err(|error| match error.kind() {
            std::io::ErrorKind::ResourceBusy => Why::InUse(Use::Held),
            _ => disk_failed(&error),
        })?;
        let read = computer.open(&name).map_err(|error| disk_failed(&error))?;
        let read = Arc::new(ReadOnly(Arc::from(read)));
        let shown = || changer.view_of(read.clone(), place, InUse::all());
        let view = shown()?;
        // The system would open the other disks itself, and write to them.
        let mut start = view.first(START)?;
        start.resize(START as usize, 0);
        if holds::is_spread(kind, &start) {
            return Err(Why::Spread);
        }
        // The system itself leaves the log of an NTFS that is only read, and applies those of the others.
        let applied = match kind {
            "ntfs3" => Format::apply_log(&view.file(), &self.stop),
            _ => Ok(()),
        };
        let (view, is_current) = match applied {
            Ok(()) => (view, true),
            // What was applied of it can make no sense without the rest.
            Err(_) => {
                view.end();
                let view = shown()?;
                // Where this fails too, the system says what is wrong.
                let _ = Format::empty_log(&view.file(), &self.stop);
                (view, false)
            }
        };
        if self.is_stopped() {
            return Err(Why::Stopped);
        }
        let folder = changer
            .among()
            .join(format!("portal-disks-{}", Name::new()))
            .join("files");
        let mounted = match computer.mount(&view.file(), kind, with, &folder) {
            Ok(mounted) => mounted,
            Err(why) => {
                let why = view.failed().map_or(why, Why::from);
                view.end();
                return Err(why);
            }
        };
        *open = Some(Files {
            mounted,
            view,
            claimed,
        });
        Ok(Opened { folder, is_current })
    }

    /// The disk as it is now, if it is as the client saw it, with the system's name for it. It is read, and never open to be written to.
    fn find(&self, changer: &Changer) -> Result<(Disk, String), Why> {
        let computer = changer.computer();
        let known = computer.disks().map_err(Why::Unlisted)?;
        let mut same = known.into_iter().filter(|known| known.is(&self.target));
        let known = same.next().ok_or(Why::Changed)?;
        if same.next().is_some() {
            return Err(Why::Twins);
        }
        let name = known.name.clone();
        let disk = listed(computer, known, changer.among(), &self.stop);
        if self.is_stopped() {
            return Err(Why::Stopped);
        }
        if disk.etag != self.target.etag {
            return Err(Why::Changed);
        }
        Ok((disk, name))
    }
}

/// Has a folder that is mounted until this is dropped.
#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use std::io::{self, ErrorKind};
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use rustix::mount::{MountFlags, UnmountFlags};

    use crate::change::Why;

    struct Mounted(PathBuf);

    impl Drop for Mounted {
        fn drop(&mut self) {
            // A program can have a file there open still, and keeps it until it lets go.
            let _ = rustix::mount::unmount(&self.0, UnmountFlags::DETACH);
            remove(&self.0);
        }
    }

    /// Makes a folder in a new one that no other user of this computer gets into.
    fn create(folder: &Path) -> io::Result<()> {
        let parent = folder.parent().ok_or(ErrorKind::NotFound)?;
        std::fs::DirBuilder::new().mode(0o700).create(parent)?;
        std::fs::create_dir(folder)
    }

    fn remove(folder: &Path) {
        let _ = std::fs::remove_dir(folder);
        let _ = folder.parent().map(std::fs::remove_dir);
    }

    fn losetup(with: &[&std::ffi::OsStr]) -> Result<String, Why> {
        let path = std::env::var("PATH").unwrap_or_default();
        let ran = Command::new("losetup")
            .env("PATH", format!("{path}:/usr/sbin:/sbin:/usr/bin:/bin"))
            .env("LC_ALL", "C")
            .args(with)
            .output();
        let ran = ran.map_err(|error| match error.kind() {
            ErrorKind::NotFound => Why::Missing("losetup".to_owned()),
            _ => Why::Tool(format!("losetup: {error}")),
        })?;
        if !ran.status.success() {
            let said = String::from_utf8_lossy(&ran.stderr).trim().to_owned();
            return Err(Why::Tool(said));
        }
        Ok(String::from_utf8_lossy(&ran.stdout).trim().to_owned())
    }

    /// Whether the system keeps a Btrfs apart from every other that says that it is the same one, such as the disk that it is a view of,
    /// or a copy of that. Before Linux 6.7, it takes them for one filesystem, and writes to all.
    fn keeps_apart(release: &str) -> bool {
        let mut numbers = release
            .split(['.', '-'])
            .map(|part| part.parse().unwrap_or(0));
        let (major, minor): (u32, u32) = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
        (major, minor) >= (6, 7)
    }

    #[cfg(test)]
    #[test]
    fn a_btrfs_is_opened_only_where_it_is_kept_apart() {
        for (release, keeps) in [
            ("5.15.0-91-generic", false),
            ("6.6.0", false),
            ("6.7-rc1", true),
            ("6.8.0-163-generic", true),
            ("7.0.1", true),
            ("", false),
        ] {
            assert_eq!(keeps_apart(release), keeps, "{release}");
        }
    }

    /// Mounts the filesystem in `file` on the new folder `at`, to be read. Nothing there can be run, or stands for a device.
    pub(crate) fn mount(
        file: &Path,
        kind: &str,
        with: &str,
        at: &Path,
    ) -> Result<Box<dyn Send>, Why> {
        let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        if kind == "btrfs" && !keeps_apart(&release) {
            return Err(Why::Missing("Linux 6.7, which a Btrfs needs".to_owned()));
        }
        // The file takes what the filesystem writes, so the device isn't one to be read alone.
        let device = losetup(&["--find".as_ref(), "--show".as_ref(), file.as_os_str()])?;
        let device = PathBuf::from(device);
        // Once nothing has it, it goes by itself: at once if it can't be mounted.
        let lets_go = || losetup(&["--detach".as_ref(), device.as_os_str()]);
        let failed = |error: io::Error| match error.raw_os_error() {
            Some(code) if code == rustix::io::Errno::NODEV.raw_os_error() => {
                Why::Missing(format!("way to read {kind}"))
            }
            _ => Why::Tool(format!("its files can't be opened: {error}")),
        };
        let with = std::ffi::CString::new(with).expect("no zero");
        // A link there can lead out of it, to a file of this computer.
        let flags = MountFlags::RDONLY
            | MountFlags::NOSUID
            | MountFlags::NODEV
            | MountFlags::NOEXEC
            | MountFlags::NOSYMFOLLOW;
        let went = create(at).and_then(|()| {
            rustix::mount::mount(&device, at, kind, flags, Some(&*with)).map_err(io::Error::from)
        });
        let let_go = lets_go();
        if let Err(error) = went {
            remove(at);
            return Err(failed(error));
        }
        let mounted = Mounted(at.to_owned());
        let_go?;
        Ok(Box::new(mounted))
    }
}
