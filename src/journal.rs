// SPDX-License-Identifier: BUSL-1.1
//! The record of the changes that aren't over, by which one that was cut off is finished or reversed.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// What both computers know a change by.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name(pub(crate) [u8; 16]);

impl Name {
    /// One that no other change has.
    ///
    /// # Panics
    ///
    /// The system gives no random bytes.
    #[must_use]
    pub fn new() -> Self {
        let mut name = [0; 16];
        getrandom::fill(&mut name).expect("the system gives random bytes");
        Self(name)
    }

    /// The name as bytes, for an application to keep.
    #[must_use]
    pub fn to_bytes(self) -> [u8; 16] {
        self.0
    }

    #[must_use]
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl Default for Name {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Name({self})")
    }
}

/// Stores the records of each change that isn't over. An application can write its own. The library makes the records, and
/// they mean nothing to anything else.
///
/// Its calls can block. One that fails is made again, for as long as the change waits.
pub trait Journal: Send + Sync {
    /// The changes that it has records of.
    ///
    /// # Errors
    ///
    /// It can't tell now.
    fn changes(&self) -> io::Result<Vec<Name>>;

    /// The records of a change, in the order that they were added; none if it has none.
    ///
    /// # Errors
    ///
    /// They can't be had now.
    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>>;

    /// Adds a record to a change's. Once this returns, the record MUST be there after a power failure. One that failed to be added
    /// can be there or not, and is added again.
    ///
    /// # Errors
    ///
    /// It isn't safe yet.
    fn add(&self, change: Name, record: &[u8]) -> io::Result<()>;

    /// The folder of the server's own computer that it is in, if it is in one. No change is made to the disk that has it.
    fn folder(&self) -> Option<PathBuf> {
        None
    }

    /// Erases the records of a change, if it has any.
    ///
    /// # Errors
    ///
    /// They can be there still.
    fn erase(&self, change: Name) -> io::Result<()>;
}

/// A journal in a folder, with a file for each change.
#[derive(Clone, Debug)]
pub struct FolderJournal {
    folder: PathBuf,
}

const ENDING: &str = "change";

impl FolderJournal {
    /// The journal in `folder`, which is made if it isn't there.
    ///
    /// # Errors
    ///
    /// It can't be made or read, or is in memory, where it wouldn't outlast a power failure.
    pub fn at(folder: impl Into<PathBuf>) -> io::Result<Self> {
        let folder = folder.into();
        fs::create_dir_all(&folder)?;
        fs::read_dir(&folder)?;
        #[cfg(target_os = "linux")]
        if in_memory(&folder)? {
            return Err(io::Error::other(
                "the journal's folder is in memory, and would be lost",
            ));
        }
        Ok(Self { folder })
    }

    fn file(&self, change: Name) -> PathBuf {
        self.folder.join(format!("{change}.{ENDING}"))
    }

    /// Waits until no one else changes the journal, for as long as this is held. Another session's can still be at it.
    fn alone(&self) -> io::Result<File> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.folder.join("lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    /// Has the disk keep which files there are.
    fn keep(&self) -> io::Result<()> {
        // Windows has no such thing for a folder, and keeps the name with the file.
        #[cfg(unix)]
        File::open(&self.folder)?.sync_all()?;
        Ok(())
    }
}

/// Whether a folder is on a filesystem that is in memory. One that is laid over another, as a live system has, is mostly so.
#[cfg(target_os = "linux")]
fn in_memory(folder: &Path) -> io::Result<bool> {
    const KINDS: [i64; 3] = [0x0102_1994, 0x8584_58F6, 0x794C_7630];
    let kind = rustix::fs::statfs(folder)?.f_type;
    #[allow(clippy::unnecessary_cast, reason = "it is narrower on some processors")]
    Ok(KINDS.contains(&(kind as i64)))
}

/// The records that are whole in a file, and how far they go. What comes after was cut off as it was written.
fn whole(bytes: &[u8]) -> (Vec<Vec<u8>>, usize) {
    let (mut records, mut at) = (Vec::new(), 0);
    while let Some((head, rest)) = bytes[at..].split_first_chunk::<8>() {
        let [length, sum] =
            [0, 4].map(|from| u32::from_le_bytes(std::array::from_fn(|n| head[from + n])));
        let Some(record) = rest
            .get(..length as usize)
            .filter(|record| crc32fast::hash(record) == sum)
        else {
            break;
        };
        records.push(record.to_vec());
        at += 8 + record.len();
    }
    (records, at)
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    match File::open(path) {
        Ok(mut file) => file.read_to_end(&mut bytes).map(|_| bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(bytes),
        Err(error) => Err(error),
    }
}

impl Journal for FolderJournal {
    fn folder(&self) -> Option<PathBuf> {
        Some(self.folder.clone())
    }

    fn changes(&self) -> io::Result<Vec<Name>> {
        let mut changes = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let name = entry?.file_name();
            let name = name
                .to_str()
                .and_then(|name| name.strip_suffix(ENDING)?.strip_suffix('.'));
            let name = name.filter(|name| name.len() == 32 && name.is_ascii());
            let digits = name.and_then(|name| u128::from_str_radix(name, 16).ok());
            changes.extend(digits.map(|digits| Name(digits.to_be_bytes())));
        }
        changes.sort_unstable();
        Ok(changes)
    }

    fn records(&self, change: Name) -> io::Result<Vec<Vec<u8>>> {
        Ok(whole(&read(&self.file(change))?).0)
    }

    fn add(&self, change: Name, record: &[u8]) -> io::Result<()> {
        let _alone = self.alone()?;
        let path = self.file(change);
        let (_, end) = whole(&read(&path)?);
        let mut file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)?;
        // One that was cut off would hide those after it.
        file.set_len(end as u64)?;
        file.seek(SeekFrom::Start(end as u64))?;
        let length = u32::try_from(record.len()).map_err(io::Error::other)?;
        let head = [length, crc32fast::hash(record)].map(u32::to_le_bytes);
        file.write_all(&[head.as_flattened(), record].concat())?;
        file.sync_all()?;
        self.keep()
    }

    fn erase(&self, change: Name) -> io::Result<()> {
        let _alone = self.alone()?;
        match fs::remove_file(self.file(change)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => self.keep(),
        }
    }
}
