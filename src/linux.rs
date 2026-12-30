// SPDX-License-Identifier: BUSL-1.1
//! The disks of a Linux computer: which there are and what has them in use from `/sys` and `/proc`, and what is on them
//! from `/dev`.
//!
//! Every path is under a root, `/` on a computer, so that a test can make one up.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::bytes::Bytes;
use crate::disk::Use;
use crate::engine::Device;
use crate::server::{Computer, Known, KnownPart, words};
use crate::table::Table;
use crate::tools::run;

/// Linux's `O_EXCL`, which is the same on each kind of processor.
const EXCLUSIVE: i32 = 0o200;

/// What a sector counts in `/sys/block`, whatever the disk's own are.
const SECTOR: u64 = 512;

/// The most that is told of what uses one disk or part. A folder that is mounted again for each of many containers is in use
/// as many times.
const USES: usize = 16;

pub(crate) struct Linux {
    root: PathBuf,
    /// Whether files that are used as disks are listed too.
    loops: bool,
}

impl Linux {
    pub(crate) fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            loops: false,
        }
    }

    pub(crate) fn with_loops() -> Self {
        Self {
            root: "/".into(),
            loops: true,
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// Where a device is. The kernel has a slash in a name as an exclamation mark.
    fn device(&self, name: &str) -> PathBuf {
        self.path("dev").join(name.replace('!', "/"))
    }

    /// The text in a file, without the spaces around it; empty if it can't be read, as where a disk has none.
    fn read(&self, path: &str) -> String {
        let text = fs::read(self.path(path)).unwrap_or_default();
        String::from_utf8_lossy(&text).trim().to_owned()
    }

    fn number(&self, path: &str) -> u64 {
        self.read(path).parse().unwrap_or_default()
    }

    fn known(&self, name: &str, users: &[User]) -> Known {
        let of = |what: &str| format!("sys/block/{name}/{what}");
        let parts = names(&self.path(&of(""))).unwrap_or_default();
        let parts = parts
            .iter()
            .filter(|part| self.path(&of(part)).join("partition").exists());
        let parts = parts.map(|part| {
            let start = self.number(&of(&format!("{part}/start"))) * SECTOR;
            KnownPart {
                name: part.clone(),
                number: self.number(&of(&format!("{part}/partition"))),
                start,
                length: self.number(&of(&format!("{part}/size"))) * SECTOR,
                uses: self.uses(part, &of(part), users),
            }
        });
        Known {
            name: name.to_owned(),
            model: self.read(&of("device/model")),
            serial: self.serial(name),
            attached: self.attached(name),
            length: self.number(&of("size")) * SECTOR,
            sector: match self.number(&of("queue/logical_block_size")) {
                0 => SECTOR,
                sector => sector,
            },
            removable: self.number(&of("removable")) == 1,
            read_only: self.number(&of("ro")) == 1,
            uses: self.uses(name, &of(""), users),
            parts: parts.collect(),
        }
    }

    /// Whether the device whose files are in `at` is a disk, a part of it, or built on either.
    fn is_under(&self, at: &str, disk: &str) -> bool {
        let Ok(device) = fs::canonicalize(self.path(at)) else {
            return false;
        };
        let mut names = device
            .iter()
            .rev()
            .take(2)
            .map(|name| name.to_string_lossy());
        names.any(|name| name == disk)
            || self::names(&device.join("slaves"))
                .unwrap_or_default()
                .iter()
                .any(|below| self.is_under(&format!("sys/class/block/{below}"), disk))
    }

    /// The serial, from where each kind of disk has it.
    fn serial(&self, name: &str) -> String {
        let of = |what: &str| format!("sys/block/{name}/{what}");
        for file in ["serial", "device/serial"] {
            let serial = self.read(&of(file));
            if !serial.is_empty() {
                return serial;
            }
        }
        // A page of SCSI's has four bytes before it.
        let page = fs::read(self.path(&of("device/vpd_pg80"))).unwrap_or_default();
        let serial = String::from_utf8_lossy(page.get(4..).unwrap_or_default());
        let serial = serial.trim_matches(|c: char| c.is_whitespace() || c == '\0');
        if !serial.is_empty() {
            return serial.to_owned();
        }
        // The USB device that a disk is.
        let device = fs::canonicalize(self.path(&of("device"))).unwrap_or_default();
        let usb = device
            .ancestors()
            .find(|above| above.join("idVendor").exists());
        let serial = usb.and_then(|usb| fs::read(usb.join("serial")).ok());
        let serial = String::from_utf8_lossy(&serial.unwrap_or_default())
            .trim()
            .to_owned();
        if serial.is_empty() {
            self.read(&of("wwid"))
        } else {
            serial
        }
    }

    /// What it is attached by: the last of these on the way to it, as a USB port is itself on a PCI bus.
    fn attached(&self, name: &str) -> String {
        let device = fs::canonicalize(self.path(&format!("sys/block/{name}/device")));
        let device = device.unwrap_or_default();
        let ways = device.iter().rev().filter_map(|step| {
            let step = step.to_str()?;
            let ways = ["usb", "nvme", "ata", "virtio", "mmc"];
            let way = ways.iter().find(|way| {
                let number = step.strip_prefix(**way).unwrap_or_default();
                number.starts_with(|c: char| c.is_ascii_digit())
            });
            way.map(|way| (*way).to_owned())
        });
        ways.into_iter().next().unwrap_or_default()
    }

    /// What has a disk or a part in use, whose files are in `at`.
    fn uses(&self, name: &str, at: &str, users: &[User]) -> Vec<Use> {
        let numbers = self.read(&format!("{at}/dev"));
        let device = format!("/dev/{name}");
        let uses = users
            .iter()
            .filter(|user| user.device == device || user.device == numbers);
        let mut uses: Vec<_> = uses.map(|user| user.by.clone()).collect();
        for above in names(&self.path(&format!("{at}/holders"))).unwrap_or_default() {
            // A device of the kernel's device mapper has a name that a person knows it by.
            let called = self.read(&format!("sys/block/{above}/dm/name"));
            uses.push(Use::Under(if called.is_empty() { above } else { called }));
        }
        uses.truncate(USES);
        uses
    }

    /// Everything that has a device in use.
    fn users(&self) -> Vec<User> {
        let mut users = Vec::new();
        let add = |users: &mut Vec<User>, device: &str, by| {
            let user = User {
                device: unescaped(device),
                by,
            };
            if !users.contains(&user) {
                users.push(user);
            }
        };
        for line in self.read("proc/self/mountinfo").lines() {
            // Its number, the one above it, the device's numbers, the folder that is mounted, and where. After a dash come the
            // kind and the device.
            let (before, after) = line.split_once(" - ").unwrap_or((line, ""));
            let before: Vec<_> = before.split(' ').collect();
            let [_, _, numbers, _, at, ..] = before[..] else {
                continue;
            };
            let by = Use::Mounted(unescaped(at));
            // Btrfs has numbers that are no device's.
            if let Some(source) = after
                .split(' ')
                .nth(1)
                .filter(|_| numbers.starts_with("0:"))
            {
                add(&mut users, source, by);
            } else {
                add(&mut users, numbers, by);
            }
        }
        for line in self.read("proc/swaps").lines().skip(1) {
            add(
                &mut users,
                line.split([' ', '\t']).next().unwrap_or_default(),
                Use::Swap,
            );
        }
        // One filesystem of Btrfs can be on several devices, of which one is said to be mounted.
        for one in names(&self.path("sys/fs/btrfs")).unwrap_or_default() {
            let devices = names(&self.path(&format!("sys/fs/btrfs/{one}/devices")));
            let devices: Vec<_> = devices
                .unwrap_or_default()
                .iter()
                .map(|name| format!("/dev/{name}"))
                .collect();
            let mounts = users
                .iter()
                .filter(|user: &&User| devices.contains(&user.device));
            let mounts: Vec<_> = mounts.map(|user| user.by.clone()).collect();
            for device in &devices {
                for by in &mounts {
                    add(&mut users, device, by.clone());
                }
            }
        }
        let own = std::process::id().to_string();
        for process in names(&self.path("proc")).unwrap_or_default() {
            if process.parse::<u32>().is_err() || process == own {
                continue;
            }
            // A program can end meanwhile.
            for open in names(&self.path(&format!("proc/{process}/fd"))).unwrap_or_default() {
                let to = fs::read_link(self.path(&format!("proc/{process}/fd/{open}")));
                if let Some(to) = to.ok().and_then(|to| to.to_str().map(str::to_owned))
                    && to.starts_with("/dev/")
                {
                    add(
                        &mut users,
                        &to,
                        Use::Open(self.read(&format!("proc/{process}/comm"))),
                    );
                }
            }
        }
        users
    }
}

/// Something that has a device in use, which it knows by a path or by its numbers.
#[derive(PartialEq)]
struct User {
    device: String,
    by: Use,
}

/// The names in a folder, in order.
fn names(folder: &Path) -> io::Result<Vec<String>> {
    let names =
        fs::read_dir(folder)?.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()));
    let mut names = names.collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

/// A path as the kernel lists it, with a space, a tab, a line feed and a backslash as a backslash and three octal digits.
fn unescaped(path: &str) -> String {
    let mut pieces = path.split('\\');
    let mut whole = pieces.next().unwrap_or_default().as_bytes().to_vec();
    for piece in pieces {
        let digits = piece
            .get(..3)
            .and_then(|three| u8::from_str_radix(three, 8).ok());
        match digits {
            Some(byte) => {
                whole.push(byte);
                whole.extend_from_slice(&piece.as_bytes()[3..]);
            }
            None => whole.extend([b"\\", piece.as_bytes()].concat()),
        }
    }
    String::from_utf8_lossy(&whole).into_owned()
}

impl Linux {
    /// Tells the kernel of a disk's parts once, and says whether it has them as the table does.
    fn tells_the_system(&self, name: &str) -> bool {
        let disk = self.device(name);
        let known = || self.known(name, &[]);
        let table = self
            .open(name)
            .and_then(|disk| crate::table::read(&*disk, known().sector));
        let mut wanted: Vec<_> = match table {
            Ok(Table::Gpt(entries) | Table::Mbr(entries)) => entries
                .iter()
                .map(|entry| (entry.number, entry.start, entry.length))
                .collect(),
            Ok(_) => Vec::new(),
            Err(_) => return false,
        };
        let has = |part: &KnownPart| (part.number, part.start, part.length);
        // The kernel is told of each part by itself, which can be done though another is mounted. One that is gone goes first, as
        // another can be in its place.
        for part in known()
            .parts
            .iter()
            .filter(|part| !wanted.contains(&has(part)))
        {
            let number = part.number.to_string();
            tell_the_system("partx", &["--delete", "--nr", &number], &disk);
        }
        if !wanted.is_empty() {
            tell_the_system("partx", &["--update"], &disk);
        }
        // What it has read of a part before is from before.
        for part in known().parts {
            tell_the_system("blockdev", &["--flushbufs"], &self.device(&part.name));
        }
        // It has an extended part too, whose length it says is of two sectors at most.
        let mut now: Vec<_> = known()
            .parts
            .iter()
            .filter(|part| part.length > 1024)
            .map(has)
            .collect();
        now.sort_unstable();
        wanted.sort_unstable();
        now == wanted
    }
}

impl Computer for Linux {
    fn disks(&self) -> Result<Vec<Known>, String> {
        let all = names(&self.path("sys/block")).map_err(|error| words(&error))?;
        let users = self.users();
        let disks = all.iter().filter(|name| {
            let of = |what: &str| format!("sys/block/{name}/{what}");
            // One with no device is made of others, or of memory or a file. A hidden one is a way to a disk that is listed too.
            (self.path(&of("device")).exists()
                || self.loops && self.path(&of("loop/backing_file")).exists())
                && self.number(&of("size")) > 0
                && self.number(&of("hidden")) == 0
        });
        Ok(disks.map(|name| self.known(name, &users)).collect())
    }

    fn is_held(&self, name: &str) -> bool {
        // The kernel lets no one else have a device for themselves while a filesystem or another device has it. This gives it back at once.
        let alone = File::options()
            .read(true)
            .custom_flags(EXCLUSIVE)
            .open(self.device(name));
        alone.is_err_and(|error| error.kind() == io::ErrorKind::ResourceBusy)
    }

    fn open(&self, name: &str) -> io::Result<Box<dyn Bytes>> {
        let path = self.device(name);
        let file = File::open(&path)?;
        let length = self.number(&format!("sys/block/{name}/size")) * SECTOR;
        let opened = Opened {
            path,
            file,
            direct: None,
            length,
        };
        // Without the tool for it, what the system remembers has to do for a listing.
        let _ = opened.forget();
        Ok(Box::new(opened))
    }

    fn to_change(&self, name: &str) -> io::Result<Arc<dyn Device>> {
        let length = self.number(&format!("sys/block/{name}/size")) * SECTOR;
        Ok(Arc::new(Opened::to_change(&self.device(name), length)?))
    }

    fn claim(&self, name: &str, part: Option<u64>) -> io::Result<Box<dyn Send>> {
        let device = match part {
            None => self.device(name),
            Some(start) => match self
                .known(name, &[])
                .parts
                .iter()
                .find(|part| part.start == start)
            {
                Some(part) => self.device(&part.name),
                // What the system doesn't have, nothing there can have in use.
                None => return Ok(Box::new(())),
            },
        };
        let claimed = File::options()
            .read(true)
            .write(true)
            .custom_flags(EXCLUSIVE)
            .open(device)?;
        Ok(Box::new(claimed))
    }

    fn has(&self, name: &str, folder: &Path) -> bool {
        let of = |folder: &Path| fs::metadata(folder).ok().map(|about| about.dev());
        let Some(device) = of(folder) else {
            return false;
        };
        // Some filesystems have numbers that are no device's, and are known by where they are mounted.
        let known = self.known(name, &self.users());
        let mut uses = known
            .uses
            .iter()
            .chain(known.parts.iter().flat_map(|part| &part.uses));
        let is_mounted = |by: &Use| matches!(by, Use::Mounted(at) if of(&self.path(at.trim_start_matches('/'))) == Some(device));
        let numbers = format!(
            "{}:{}",
            rustix::fs::major(device),
            rustix::fs::minor(device)
        );
        uses.any(is_mounted) || self.is_under(&format!("sys/dev/block/{numbers}"), name)
    }

    fn take_up(&self, name: &str) -> bool {
        // A computer that is made up has no parts of its own.
        if self.root != Path::new("/") {
            return true;
        }
        // Other programs look at a disk that has changed too, and can be in the way for a moment.
        for again in 0..30 {
            if again > 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
            if self.tells_the_system(name) {
                return true;
            }
        }
        false
    }
}

/// A disk that is open. One that is open to be changed can be written to.
pub(crate) struct Opened {
    path: PathBuf,
    file: File,
    /// The same disk, past the system's memory, which not every filesystem has for a file.
    direct: Option<File>,
    length: u64,
}

/// Linux's `O_DIRECT`, which reads from the disk itself.
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const DIRECT: i32 = 0o200_000;
#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
const DIRECT: i32 = 0o40_000;

/// What a place in memory has to be a multiple of, to be read into directly.
const ALIGNED: usize = 4096;

impl Opened {
    /// Opens the disk or the file at `path`, to change it.
    pub(crate) fn to_change(path: &Path, length: u64) -> io::Result<Self> {
        let file = File::options().read(true).write(true).open(path)?;
        let direct = File::options()
            .read(true)
            .custom_flags(DIRECT)
            .open(path)
            .ok();
        let opened = Self {
            path: path.to_owned(),
            file,
            direct,
            length,
        };
        opened.forget()?;
        Ok(opened)
    }
}

/// Runs one of util-linux's tools on a device.
fn tell_the_system(tool: &str, with: &[&str], device: &Path) {
    // Whether it did what it was told is looked at afterwards.
    let _ = run(tool, with, device, &AtomicBool::new(false));
}

impl Bytes for Opened {
    fn length(&self) -> u64 {
        self.length
    }

    fn read_at(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        self.file.read_exact_at(into, at)
    }
}

impl Device for Opened {
    fn write_at(&self, bytes: &[u8], at: u64) -> io::Result<()> {
        self.file.write_all_at(bytes, at)
    }

    fn keep(&self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn forget(&self) -> io::Result<()> {
        // A disk and each of its parts are remembered apart, so what was written to a part, as by a filesystem that was mounted, isn't
        // seen by one that reads the disk.
        if !self.file.metadata()?.file_type().is_block_device() {
            return Ok(());
        }
        let forgot = run(
            "blockdev",
            &["--flushbufs"],
            &self.path,
            &AtomicBool::new(false),
        );
        forgot
            .map(drop)
            .map_err(|(_, refused)| io::Error::other(format!("blockdev: {refused:?}")))
    }

    fn read_back(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        let Some(direct) = &self.direct else {
            return self.read_at(into, at);
        };
        // The place on the disk, the length and the place in memory each have to be such a multiple.
        let from = at / ALIGNED as u64 * ALIGNED as u64;
        let skipped = (at - from) as usize;
        let length = (skipped + into.len()).next_multiple_of(ALIGNED);
        let mut room = vec![0; length + ALIGNED];
        let start = room.as_ptr().align_offset(ALIGNED);
        let room = &mut room[start..start + length];
        let mut read = 0;
        while read < skipped + into.len() {
            match direct.read_at(&mut room[read..], from + read as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                more => read += more,
            }
        }
        into.copy_from_slice(&room[skipped..skipped + into.len()]);
        Ok(())
    }
}
