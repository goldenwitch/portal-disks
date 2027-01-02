// SPDX-License-Identifier: BUSL-1.1
//! The tools that know the filesystems: e2fsprogs, ntfs-3g and dosfstools. Each works on a view of a part.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::bytes::{u16_at, u32_at};
use crate::change::Format;
use crate::view::{BLOCK, InUse};

/// Why a tool didn't do it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Windows left its memory there.
    Asleep,
    /// Windows has to check it first.
    Unchecked,
    /// It is damaged, or the tool failed, and what it said.
    Failed(String),
    /// Of these the server doesn't have.
    Missing(String),
    Stopped,
}

/// Stands for the file among what a tool is given. Without it, the file comes last.
const THE_FILE: &str = "FILE";

/// Runs a tool, and gives what it wrote.
pub(crate) fn run(
    tool: &str,
    with: &[&str],
    file: &Path,
    stop: &AtomicBool,
) -> Result<Vec<u8>, (Option<i32>, Refused)> {
    let failed = |why: String| (None, Refused::Failed(why));
    let mut command = Command::new(tool);
    // They are in folders that aren't on everyone's path.
    let path = std::env::var("PATH").unwrap_or_default();
    command
        .env("PATH", format!("{path}:/usr/sbin:/sbin:/usr/bin:/bin"))
        .env("LC_ALL", "C");
    for with in with {
        if *with == THE_FILE {
            command.arg(file);
        } else {
            command.arg(with);
        }
    }
    if !with.contains(&THE_FILE) {
        command.arg(file);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => (None, Refused::Missing(tool.to_owned())),
        _ => failed(error.to_string()),
    })?;
    // Some ask whether to go on. One that doesn't can have ended already.
    let _ = child.stdin.take().map(|mut asked| asked.write_all(b"y\n"));
    let read = |from: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            from.map(|mut from| from.read_to_end(&mut bytes));
            bytes
        })
    };
    let said = read(child.stdout.take().map(|out| Box::new(out) as _));
    let errors = read(child.stderr.take().map(|out| Box::new(out) as _));
    let ended = loop {
        if let Some(ended) = child
            .try_wait()
            .map_err(|error| failed(error.to_string()))?
        {
            break ended;
        }
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err((None, Refused::Stopped));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (said, errors) = (
        said.join().unwrap_or_default(),
        errors.join().unwrap_or_default(),
    );
    if ended.success() {
        return Ok(said);
    }
    // The last lines say what it was.
    let all = [&said[..], &errors[..]].concat();
    let all = String::from_utf8_lossy(&all);
    let lines: Vec<_> = all
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let last = lines[lines.len().saturating_sub(3)..].join(" ");
    Err((ended.code(), Refused::Failed(format!("{tool}: {last}"))))
}

impl Format {
    /// The one that a listing calls `kind`, if it can be resized.
    pub(crate) fn resizable(kind: &str) -> Option<Self> {
        match kind {
            "ntfs" => Some(Self::Ntfs),
            "ext2" | "ext3" | "ext4" => Some(Self::Ext4),
            _ => None,
        }
    }

    /// Makes an empty one, on a part that starts at `start` of a disk with sectors of `sector` bytes.
    pub(crate) fn make(
        self,
        file: &Path,
        name: &str,
        start: u64,
        sector: u64,
        stop: &AtomicBool,
    ) -> Result<(), Refused> {
        self.run_to_make(file, name, (start, sector), false, stop)
    }

    fn run_to_make(
        self,
        file: &Path,
        name: &str,
        (start, sector): (u64, u64),
        trial: bool,
        stop: &AtomicBool,
    ) -> Result<(), Refused> {
        let (size, before) = (sector.to_string(), (start / sector).to_string());
        // What is past the most that the filesystem has room for is left out.
        let name = |most: usize| &name[..name.floor_char_boundary(most)];
        let made = match self {
            Self::Ext4 => run(
                "mke2fs",
                &[
                    if trial { "-n" } else { "-q" },
                    "-q",
                    "-F",
                    "-t",
                    "ext4",
                    "-b",
                    "4096",
                    "-L",
                    name(16),
                ],
                file,
                stop,
            ),
            Self::Ntfs => {
                let with = [
                    if trial { "-n" } else { "-Q" },
                    "-Q",
                    "-F",
                    "-q",
                    "-s",
                    &size,
                    "-p",
                    &before,
                    "-H",
                    "255",
                    "-S",
                    "63",
                    "-L",
                    name(32),
                ];
                run("mkntfs", &with, file, stop)
            }
            Self::Fat => {
                // It takes only these, and what it wouldn't take is a line below.
                let takes = |c: char| {
                    c.is_ascii_uppercase() || c.is_ascii_digit() || " !#$%&'()-@^_`{}~".contains(c)
                };
                let name: String = name(11)
                    .to_uppercase()
                    .chars()
                    .map(|c| if takes(c) { c } else { '_' })
                    .take(11)
                    .collect();
                let name = name.trim();
                let with = [
                    "-S",
                    &size,
                    "-h",
                    &before,
                    "-g",
                    "255/63",
                    "-n",
                    if name.is_empty() { "NO NAME" } else { name },
                ];
                run("mkfs.fat", &with, file, stop)
            }
        };
        made.map(drop).map_err(|(_, refused)| refused)
    }

    /// Checks that a tool is there and would make one so, before anything is erased for it.
    pub(crate) fn would_make(
        self,
        among: &Path,
        length: u64,
        name: &str,
        place: (u64, u64),
        stop: &AtomicBool,
    ) -> Result<(), Refused> {
        let failed = |error: std::io::Error| Refused::Failed(error.to_string());
        let path = among.join(format!("portal-disks-{}.trial", crate::Name::new()));
        let file = std::fs::File::create_new(&path).map_err(failed)?;
        // A file with nothing in it takes no room. FAT's tool has no trial run, and would fill the tables of a large one.
        let length = if self == Self::Fat {
            length.min(1 << 30)
        } else {
            length
        };
        let made = file
            .set_len(length)
            .map_err(failed)
            .and_then(|()| self.run_to_make(&path, name, place, true, stop));
        let _ = std::fs::remove_file(&path);
        made
    }

    /// Whether it can be changed as it is.
    pub(crate) fn check(self, file: &Path, stop: &AtomicBool) -> Result<(), Refused> {
        if self != Self::Ntfs {
            return Ok(());
        }
        // `ntfsresize` would go on where Windows is asleep, or has changes that aren't written yet.
        run("ntfs-3g.probe", &["--readwrite"], file, stop).map_err(|refused| match refused {
            (Some(14), _) => Refused::Asleep,
            (Some(13 | 15), _) => Refused::Unchecked,
            (_, refused) => refused,
        })?;
        run("ntfsresize", &["--info", "--no-progress-bar"], file, stop)
            .map(drop)
            .map_err(|refused| match refused {
                (_, Refused::Failed(said))
                    if said.contains("consistency check") || said.contains("chkdsk") =>
                {
                    Refused::Unchecked
                }
                (_, refused) => refused,
            })
    }

    /// Mends an ext4 filesystem that wasn't closed properly, as Linux does at a start.
    pub(crate) fn mend(file: &Path, stop: &AtomicBool) -> Result<(), Refused> {
        match run("e2fsck", &["-f", "-p"], file, stop) {
            // It mended something.
            Ok(_) | Err((Some(1), _)) => Ok(()),
            Err((_, refused)) => Err(refused),
        }
    }

    /// Whether an ext4 filesystem was closed properly, and has no errors that it knows of.
    pub(crate) fn is_closed(file: &Path, stop: &AtomicBool) -> Result<bool, Refused> {
        ext_block(file)?;
        let said = run("dumpe2fs", &["-h"], file, stop).map_err(|(_, refused)| refused)?;
        let said = String::from_utf8_lossy(&said);
        let is_clean = |line: &str| {
            line.strip_prefix("Filesystem state:")
                .is_some_and(|state| state.trim() == "clean")
        };
        let is_open = |line: &str| {
            line.strip_prefix("Filesystem features:")
                .is_some_and(|features| features.contains("needs_recovery"))
        };
        Ok(said.lines().any(is_clean) && !said.lines().any(is_open))
    }

    /// Whether Windows is asleep on an NTFS filesystem.
    pub(crate) fn is_asleep(file: &Path, stop: &AtomicBool) -> Result<bool, Refused> {
        match run("ntfs-3g.probe", &["--readwrite"], file, stop) {
            Err((Some(14), _)) => Ok(true),
            // It isn't NTFS, is damaged, or wasn't closed properly.
            Ok(_) | Err((Some(12 | 13 | 15), _)) => Ok(false),
            // Without an answer, it can be.
            Err((_, refused)) => Err(refused),
        }
    }

    /// Applies the log of an NTFS filesystem, as Windows does at a start. A Windows that is asleep there then can't go on from its sleep.
    pub(crate) fn apply_log(file: &Path, stop: &AtomicBool) -> Result<(), Refused> {
        match run("ntfsrecover", &["--kill-fast-restart"], file, stop) {
            // There is nothing in it to apply.
            Err((_, Refused::Failed(said))) if said.contains("wiped out") => Ok(()),
            went => went.map(drop).map_err(|(_, refused)| refused),
        }
    }

    /// Empties the log of an NTFS filesystem that can't be applied, as the system doesn't open one whose log it can't read.
    pub(crate) fn empty_log(file: &Path, stop: &AtomicBool) -> Result<(), Refused> {
        run("ntfsfix", &[], file, stop)
            .map(drop)
            .map_err(|(_, refused)| refused)
    }

    /// Has a Windows that is asleep start anew: applies the filesystem's log, and clears the start of the file that has
    /// Windows' memory, by which Windows knows it.
    pub(crate) fn discard(file: &Path, stop: &AtomicBool) -> Result<(), Refused> {
        let gone = |(_, refused)| refused;
        Self::apply_log(file, stop)?;
        let cluster = cluster(file)?;
        let about =
            run("ntfsinfo", &["-f", "-v", "-F", "hiberfil.sys"], file, stop).map_err(gone)?;
        let first =
            first_cluster(&String::from_utf8_lossy(&about)).ok_or_else(|| odd("ntfsinfo"))?;
        let clear = |file: &Path| {
            let mut file = std::fs::File::options().write(true).open(file)?;
            file.seek(SeekFrom::Start(first * cluster))?;
            file.write_all(&[0; BLOCK as usize])
        };
        clear(file).map_err(|error| Refused::Failed(error.to_string()))?;
        run("ntfs-3g.probe", &["--readwrite"], file, stop).map_err(gone)?;
        run(
            "ntfsresize",
            &["--force", "--info", "--no-progress-bar"],
            file,
            stop,
        )
        .map(drop)
        .map_err(gone)
    }

    /// The blocks of a part that the filesystem has something in.
    pub(crate) fn in_use(
        self,
        file: &Path,
        length: u64,
        stop: &AtomicBool,
    ) -> Result<InUse, Refused> {
        let gone = |(_, refused)| refused;
        if self == Self::Ntfs {
            run("ntfsresize", &["--info", "--no-progress-bar"], file, stop).map_err(gone)?;
            let cluster = cluster(file)?;
            let bits = run("ntfscat", &[THE_FILE, "$Bitmap"], file, stop).map_err(gone)?;
            return Ok(by_blocks(&bits, cluster, length));
        }
        let size = ext_block(file)?;
        let said = run("dumpe2fs", &[], file, stop).map_err(gone)?;
        let mut in_use = InUse::all();
        let blocks = length / BLOCK;
        in_use.free_from(0, blocks);
        (0..blocks).for_each(|block| in_use.take(block));
        for line in String::from_utf8_lossy(&said).lines() {
            let Some(ranges) = line.strip_prefix("  Free blocks: ") else {
                continue;
            };
            for range in ranges.split(", ").filter(|range| !range.is_empty()) {
                let (first, last) = range.split_once('-').unwrap_or((range, range));
                let (Ok(first), Ok(last)) = (first.parse::<u64>(), last.parse::<u64>()) else {
                    return Err(odd("dumpe2fs"));
                };
                // Those that are free as a whole.
                let (from, to) = ((first * size).div_ceil(BLOCK), (last + 1) * size / BLOCK);
                (from..to).for_each(|block| in_use.free(block));
            }
        }
        Ok(in_use)
    }

    /// The smallest that the filesystem can be, in bytes.
    pub(crate) fn smallest(self, file: &Path, stop: &AtomicBool) -> Result<u64, Refused> {
        let gone = |(_, refused)| refused;
        if self == Self::Ntfs {
            let info =
                run("ntfsresize", &["--info", "--no-progress-bar"], file, stop).map_err(gone)?;
            return number_after(&info, "You might resize at").ok_or_else(|| odd("ntfsresize"));
        }
        let size = ext_block(file)?;
        let least = run("resize2fs", &["-P"], file, stop).map_err(gone)?;
        number_after(&least, "Estimated minimum size of the filesystem")
            .map(|blocks| blocks * size)
            .ok_or_else(|| odd("resize2fs"))
    }

    /// Fits the filesystem to `length` bytes, and checks it.
    pub(crate) fn resize(self, file: &Path, length: u64, stop: &AtomicBool) -> Result<(), Refused> {
        let gone = |(_, refused)| refused;
        if self == Self::Ntfs {
            let size = length.to_string();
            run(
                "ntfsresize",
                &["--force", "--force", "--no-progress-bar", "--size", &size],
                file,
                stop,
            )
            .map_err(gone)?;
            // It has marked it for Windows to check, which is why it has to be forced here.
            return run(
                "ntfsresize",
                &["--force", "--info", "--no-progress-bar"],
                file,
                stop,
            )
            .map(drop)
            .map_err(gone);
        }
        let size = format!("{}K", length / 1024);
        run("resize2fs", &[THE_FILE, &size], file, stop).map_err(gone)?;
        run("e2fsck", &["-f", "-n"], file, stop)
            .map(drop)
            .map_err(gone)
    }
}

fn odd(tool: &str) -> Refused {
    Refused::Failed(format!("{tool} said something that isn't understood"))
}

/// The first number in the line that starts with `what`, of what a tool said.
fn number_after(said: &[u8], what: &str) -> Option<u64> {
    let said = String::from_utf8_lossy(said);
    let rest = said.lines().find_map(|line| line.strip_prefix(what))?;
    let digits: String = rest
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// The start of a filesystem. Its sizes are read from there: a tool says them among names that whoever made it chose.
fn start_of(file: &Path) -> Result<[u8; 2048], Refused> {
    let mut start = [0; 2048];
    std::fs::File::open(file)
        .and_then(|mut file| file.read_exact(&mut start))
        .map_err(|error| Refused::Failed(error.to_string()))?;
    Ok(start)
}

/// How large an ext filesystem's blocks are. What its tools say of it is read line by line, so one with a name that would make lines of its
/// own is refused.
fn ext_block(file: &Path) -> Result<u64, Refused> {
    let start = start_of(file)?;
    let block = &start[1024..];
    let size = 1024_u64
        .checked_shl(u32_at(block, 24))
        .filter(|size| *size <= 65536);
    // Its name, where it was mounted, where its first and last errors were, and how it is mounted.
    let names = [
        (0x78, 16),
        (0x88, 64),
        (0x1A8, 32),
        (0x1E0, 32),
        (0x200, 64),
    ];
    let is_text = |&(at, length): &(usize, usize)| {
        let mut name = block[at..at + length].iter().take_while(|&&byte| byte != 0);
        name.all(|byte| !byte.is_ascii_control())
    };
    match size {
        Some(size) if u16_at(block, 0x38) == 0xEF53 && names.iter().all(is_text) => Ok(size),
        _ => Err(odd("the filesystem")),
    }
}

/// How large the clusters of an NTFS filesystem are.
pub(crate) fn cluster(file: &Path) -> Result<u64, Refused> {
    let start = start_of(file)?;
    let sectors = match start[13] {
        few @ 0..=128 => u64::from(few),
        // A power of two, as what is left to 256.
        many => 1_u64.checked_shl(256 - u32::from(many)).unwrap_or_default(),
    };
    let size = u64::from(u16_at(&start, 11)) * sectors;
    if &start[3..7] == b"NTFS" && size.is_power_of_two() && (256..=2 << 20).contains(&size) {
        Ok(size)
    } else {
        Err(odd("the filesystem"))
    }
}

/// A bit for each cluster as a bit for each block. What the clusters don't reach is in use, as the last sector is.
pub(crate) fn by_blocks(clusters: &[u8], cluster: u64, length: u64) -> InUse {
    let clusters = InUse::of(clusters.to_vec());
    let blocks = length / BLOCK;
    let mut in_use = InUse::none(length);
    for block in 0..blocks.next_multiple_of(8) {
        let (first, last) = (
            block * BLOCK / cluster,
            (block * BLOCK + BLOCK - 1) / cluster,
        );
        if block >= blocks || (first..=last).any(|cluster| clusters.has(cluster)) {
            in_use.take(block);
        }
    }
    in_use
}

/// Where the contents of a file begin, which `ntfsinfo` lists as a table of stretches under a line with these names.
pub(crate) fn first_cluster(said: &str) -> Option<u64> {
    let contents = &said[said.find("$DATA (0x80)")?..];
    let mut lines = contents.lines().skip_while(|line| {
        !(line.contains("VCN") && line.contains("LCN") && line.contains("Length"))
    });
    let mut numbers = lines.nth(1)?.split_whitespace();
    let mut number = || {
        let number = numbers.next()?;
        number.strip_prefix("0x").map_or_else(
            || number.parse().ok(),
            |digits| u64::from_str_radix(digits, 16).ok(),
        )
    };
    let (place, first): (u64, u64) = (number()?, number()?);
    (place == 0).then_some(first)
}
