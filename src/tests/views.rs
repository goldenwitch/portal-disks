// SPDX-License-Identifier: BUSL-1.1
//! The filesystems' own tools, on views of a part of a disk that is a file.

use std::fs::File;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::MIB;
use crate::Format;
use crate::bytes::Bytes;
use crate::engine::{Device, Piece};
use crate::linux::Opened;
use crate::tools::{Refused, by_blocks, cluster, first_cluster, run};
use crate::view::{InUse, View};

static NEVER: AtomicBool = AtomicBool::new(false);

struct Disk {
    folder: tempfile::TempDir,
    disk: Arc<Opened>,
}

impl Disk {
    /// A disk of `mib`, whose bytes are all something.
    fn new(mib: u64) -> Self {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("disk");
        std::fs::write(&path, vec![0xA5; (mib * MIB) as usize]).expect("made");
        let disk = Arc::new(Opened::to_change(&path, mib * MIB).expect("opened"));
        Self { folder, disk }
    }

    fn view(&self, place: (u64, u64), in_use: InUse) -> View {
        View::of(
            self.disk.clone(),
            place,
            in_use,
            64 * MIB,
            self.folder.path(),
        )
        .expect("shown")
    }

    fn bytes(&self) -> Vec<u8> {
        let mut bytes = vec![0; self.disk.length() as usize];
        self.disk.read_at(&mut bytes, 0).expect("read");
        bytes
    }

    fn write(&self, pieces: &[Piece]) {
        pieces
            .iter()
            .for_each(|piece| self.disk.write_at(&piece.new, piece.at).expect("written"));
    }
}

/// Writes to a view, as a tool does. If this program did it itself and the view didn't answer, it could not even be killed.
fn tool_writes(view: &View, bytes: &[u8], at: u64) -> bool {
    let mut tool = Command::new("dd")
        .args([
            "bs=1M",
            "iflag=fullblock",
            "conv=notrunc",
            "oflag=seek_bytes",
            "status=none",
        ])
        .arg(format!("seek={at}"))
        .arg(format!("of={}", view.file().display()))
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("started");
    let mut stdin = tool.stdin.take().expect("piped");
    std::io::Write::write_all(&mut stdin, bytes).expect("taken");
    drop(stdin);
    tool.wait().expect("ended").success()
}

/// A file of 3 MiB in a filesystem, put there or read from there.
fn put(kind: Format, file: &Path, from: &Path) {
    let from = from.to_str().expect("text");
    let done = match kind {
        Format::Ntfs => Command::new("ntfscp")
            .args(["-f", "-q"])
            .arg(file)
            .args([from, "a"])
            .output(),
        _ => Command::new("debugfs")
            .args(["-w", "-R", &format!("write {from} a")])
            .arg(file)
            .output(),
    };
    assert!(done.expect("run").status.success());
}

fn get(kind: Format, file: &Path) -> Vec<u8> {
    match kind {
        Format::Ntfs => run("ntfscat", &["-f", "FILE", "a"], file, &NEVER).expect("read"),
        _ => run("debugfs", &["-R", "cat a"], file, &NEVER).expect("read"),
    }
}

/// A part of 40 MiB, from the tenth on, with a filesystem that has one file.
fn with_a_file(kind: Format) -> (Disk, Vec<u8>) {
    let disk = Disk::new(60);
    let view = disk.view((10 * MIB, 40 * MIB), InUse::none(40 * MIB));
    kind.make(&view.file(), "Größe", 10 * MIB, 512, &NEVER)
        .expect("made");
    let from = disk.folder.path().join("a");
    let bytes: Vec<u8> = (0..3 * MIB).map(|n| (n % 251) as u8).collect();
    std::fs::write(&from, &bytes).expect("written");
    put(kind, &view.file(), &from);
    assert!(view.written() > 3 * MIB);
    assert_eq!(view.held().expect("read"), []);
    drop(view);
    (disk, bytes)
}

#[test]
fn a_filesystem_is_made_where_nothing_was_and_touches_nothing_else() {
    for kind in [Format::Ntfs, Format::Ext4] {
        let (disk, bytes) = with_a_file(kind);
        let all = disk.bytes();
        let around = [&all[..10 * MIB as usize], &all[50 * MIB as usize..]].concat();
        assert!(around.iter().all(|&byte| byte == 0xA5));
        let view = disk.view((10 * MIB, 40 * MIB), InUse::all());
        assert!(get(kind, &view.file()) == bytes);
        assert_eq!((view.written(), view.held().expect("read").len()), (0, 0));
    }
}

#[test]
fn a_filesystem_is_as_it_was_until_what_is_held_back_is_written() {
    for kind in [Format::Ntfs, Format::Ext4] {
        let (disk, bytes) = with_a_file(kind);
        let place = (10 * MIB, 40 * MIB);
        let look = disk.view(place, InUse::all());
        kind.check(&look.file(), &NEVER).expect("whole");
        let least = kind.smallest(&look.file(), &NEVER).expect("a size");
        assert!((3 * MIB..30 * MIB).contains(&least), "{kind:?} {least}");
        let in_use = kind.in_use(&look.file(), place.1, &NEVER).expect("known");
        // The file, and what the filesystem has for itself.
        assert!(
            (3 * MIB..30 * MIB).contains(&in_use.bytes(0, place.1)),
            "{kind:?}"
        );
        drop(look);

        let before = disk.bytes();
        let view = disk.view(place, in_use.clone());
        if kind == Format::Ext4 {
            Format::mend(&view.file(), &NEVER).expect("mended");
        }
        kind.resize(&view.file(), 30 * MIB, &NEVER)
            .expect("resized");
        let pieces = view.held().expect("read");
        assert!(!pieces.is_empty());
        drop(view);
        // All that the old one had is there still.
        let after = disk.bytes();
        for block in 0..place.1 / 4096 {
            let at = (place.0 + block * 4096) as usize..(place.0 + (block + 1) * 4096) as usize;
            assert!(
                !in_use.has(block) || before[at.clone()] == after[at],
                "{kind:?} {block}"
            );
        }
        let old = disk.view(place, InUse::all());
        kind.check(&old.file(), &NEVER).expect("as it was");
        assert!(get(kind, &old.file()) == bytes);
        drop(old);

        disk.write(&pieces);
        let new = disk.view((place.0, 30 * MIB), InUse::all());
        assert!(get(kind, &new.file()) == bytes);
        assert!(
            disk.bytes()[50 * MIB as usize..]
                .iter()
                .all(|&byte| byte == 0xA5)
        );
        // Windows has to look at it before it is changed again.
        let again = kind.check(&new.file(), &NEVER);
        assert_eq!(
            again,
            if kind == Format::Ntfs {
                Err(Refused::Unchecked)
            } else {
                Ok(())
            }
        );
    }
}

#[test]
fn a_fat_filesystem_fits_the_disk_that_it_is_on() {
    let disk = Disk::new(20);
    let view = disk.view((8 * MIB, 12 * MIB), InUse::none(12 * MIB));
    Format::Fat
        .make(&view.file(), "stick", 8 * MIB, 4096, &NEVER)
        .expect("made");
    let first = &disk.bytes()[8 * MIB as usize..];
    assert_eq!(first[11..13], [0, 16]);
    assert_eq!(first[28..32], 2048_u32.to_le_bytes());
    assert!(first.windows(11).any(|bytes| bytes == b"STICK      "));
}

#[test]
fn a_view_that_fails_says_why() {
    let disk = Disk::new(20);
    let small = View::of(
        disk.disk.clone(),
        (0, 20 * MIB),
        InUse::all(),
        8192,
        disk.folder.path(),
    )
    .expect("shown");
    let made = Format::Ext4.make(&small.file(), "", 0, 512, &NEVER);
    assert!(matches!(made, Err(Refused::Failed(_))), "{made:?}");
    assert!(matches!(small.failed(), Some(crate::view::Failed::TooMuch)));
    assert_eq!(small.held().expect("read").len(), 2);
    assert!(disk.bytes().iter().all(|&byte| byte == 0xA5));
}

#[test]
fn a_tool_that_is_stopped_or_missing_says_so() {
    let file = tempfile::NamedTempFile::new().expect("a file");
    let stop = AtomicBool::new(true);
    assert_eq!(
        run("tail", &["-f"], file.path(), &stop)
            .expect_err("stopped")
            .1,
        Refused::Stopped
    );
    let missing = run("no-such-tool", &[], file.path(), &NEVER)
        .expect_err("missing")
        .1;
    assert_eq!(missing, Refused::Missing("no-such-tool".to_owned()));
}

#[test]
fn what_is_read_back_is_what_was_written() {
    // On a filesystem that can be read past the system's memory, where there is one.
    let folder = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
    let path = folder.path().join("disk");
    File::create(&path)
        .expect("made")
        .set_len(17 * MIB)
        .expect("made");
    let disk = Opened::to_change(&path, 17 * MIB).expect("opened");
    let bytes: Vec<u8> = (0..9000).map(|n| (n % 241) as u8).collect();
    for at in [0, 512, 4096, 5000, 16 * MIB + 4096, 17 * MIB - 9000] {
        disk.write_at(&bytes, at)
            .and_then(|()| disk.keep())
            .expect("written");
        let mut back = vec![0; 9000];
        disk.read_back(&mut back, at).expect("read");
        assert!(back == bytes, "{at}");
    }
    assert!(disk.read_back(&mut [0; 512], 17 * MIB).is_err());
}

#[test]
fn a_view_leaves_nothing_behind() {
    let disk = Disk::new(4);
    let view = disk.view((0, 4 * MIB), InUse::all());
    let folder = view.file().parent().expect("a folder").to_owned();
    let is_mounted = || {
        std::fs::read_to_string("/proc/self/mountinfo")
            .expect("read")
            .contains(folder.to_str().expect("text"))
    };
    assert!(is_mounted());
    drop(view);
    assert!(!is_mounted() && !folder.exists());
}

#[test]
fn a_view_of_what_is_to_be_erased_shows_none_of_what_is_there() {
    let disk = Disk::new(4);
    let view = View::blank(
        disk.disk.clone(),
        (MIB, 3 * MIB),
        InUse::all(),
        64 * MIB,
        disk.folder.path(),
    )
    .expect("shown");
    // A few bytes, around which a tool counts on zeros.
    assert!(tool_writes(&view, b"tool", 100));
    let first = view.first(MIB).expect("read");
    assert_eq!(&first[100..104], b"tool");
    assert!(first.iter().filter(|&&byte| byte != 0).count() == 4);
    let shown = run("cat", &[], &view.file(), &NEVER).expect("read");
    assert!(
        shown[..MIB as usize] == first && shown[MIB as usize..].iter().all(|&byte| byte == 0xA5)
    );
}

#[test]
fn what_an_ext4_filesystem_has_in_use_is_what_it_says() {
    let (disk, _) = with_a_file(Format::Ext4);
    let view = disk.view((10 * MIB, 40 * MIB), InUse::all());
    let said = run("dumpe2fs", &["-h"], &view.file(), &NEVER).expect("read");
    let said = String::from_utf8(said).expect("text");
    let count = |what: &str| -> u64 {
        let line = said
            .lines()
            .find_map(|line| line.strip_prefix(what))
            .expect("said");
        line.trim().parse().expect("a number")
    };
    let in_use = Format::Ext4
        .in_use(&view.file(), 40 * MIB, &NEVER)
        .expect("known");
    let used = count("Block count:") - count("Free blocks:");
    assert_eq!(in_use.bytes(0, 40 * MIB), used * 4096);
}

#[test]
fn one_write_over_blocks_of_both_kinds_holds_back_those_in_use() {
    let disk = Disk::new(4);
    let mut in_use = InUse::none(3 * MIB);
    in_use.take(2);
    in_use.take(3);
    let view = disk.view((MIB, 3 * MIB), in_use);
    assert!(tool_writes(&view, &[7; 6 * 4096], 0));
    let blocks = disk.bytes()[MIB as usize..][..7 * 4096]
        .chunks(4096)
        .map(|block| block[0])
        .collect::<Vec<_>>();
    assert_eq!(blocks, [7, 7, 0xA5, 0xA5, 7, 7, 0xA5]);
    assert_eq!(view.written(), 4 * 4096);
    let held: Vec<_> = view
        .held()
        .expect("read")
        .iter()
        .map(|piece| (piece.at, piece.new.len()))
        .collect();
    assert_eq!(
        held.iter().map(|(_, length)| length).sum::<usize>(),
        2 * 4096
    );
    assert_eq!(held[0].0, MIB + 2 * 4096);
}

#[test]
fn a_tool_that_writes_past_the_end_is_refused_and_where_is_known() {
    let disk = Disk::new(4);
    let view = disk.view((MIB, 2 * MIB), InUse::none(2 * MIB));
    assert!(!tool_writes(&view, &[7; 8192], 2 * MIB - 4096));
    let Some(crate::view::Failed::Disk { at, .. }) = view.failed() else {
        panic!("it isn't known")
    };
    assert_eq!(at, 3 * MIB);
    assert!(disk.bytes().iter().all(|&byte| byte == 0xA5));
}

#[test]
fn a_block_is_in_use_if_any_cluster_in_it_is() {
    let blocks = |clusters: &[u8], cluster: u64, length: u64| {
        let in_use = by_blocks(clusters, cluster, length);
        (0..8)
            .filter(|&block| in_use.has(block))
            .collect::<Vec<_>>()
    };
    assert_eq!(blocks(&[0b0010_0010], 4096, 8 * 4096), [1, 5]);
    // Eight clusters in a block: the last of the first one, and the first of the third.
    assert_eq!(
        blocks(&[0b1000_0000, 0, 1, 0, 0, 0, 0, 0], 512, 8 * 4096),
        [0, 2]
    );
    // Two blocks in a cluster.
    assert_eq!(blocks(&[0b0010], 8192, 8 * 4096), [2, 3]);
    // What is past the last whole block.
    assert_eq!(blocks(&[0], 4096, 6 * 4096), [6, 7]);
}

#[test]
fn the_first_cluster_is_found_under_the_line_that_names_all_three() {
    let said = "Dumping attribute $DATA (0x80)\n\tVCN of the last: 9\n\t7\t8\t9\n\tLCN Length\n\t5 6 7\n\tVCN\t\tLCN\t\tLength\n\t0x0\t\t0x1f\t\t0x4\n";
    assert_eq!(first_cluster(said), Some(31));
}

#[test]
fn a_tool_has_an_answer_even_if_the_view_goes_wrong() {
    /// A disk that nothing can be asked of.
    struct Broken;
    impl Bytes for Broken {
        fn length(&self) -> u64 {
            4 * MIB
        }
        fn read_at(&self, _: &mut [u8], _: u64) -> std::io::Result<()> {
            panic!("no one thought of this")
        }
    }
    impl Device for Broken {
        fn write_at(&self, _: &[u8], _: u64) -> std::io::Result<()> {
            panic!("no one thought of this")
        }
        fn keep(&self) -> std::io::Result<()> {
            Ok(())
        }
        fn forget(&self) -> std::io::Result<()> {
            Ok(())
        }
        fn read_back(&self, _: &mut [u8], _: u64) -> std::io::Result<()> {
            Ok(())
        }
    }
    let folder = tempfile::tempdir().expect("a folder");
    let place = (MIB, 2 * MIB);
    let view = View::of(
        Arc::new(Broken),
        place,
        InUse::none(2 * MIB),
        MIB,
        folder.path(),
    )
    .expect("shown");
    let read = run("cat", &[], &view.file(), &NEVER);
    assert!(
        matches!(read, Err((Some(1), Refused::Failed(_)))),
        "{read:?}"
    );
    assert!(matches!(
        view.failed(),
        Some(crate::view::Failed::Disk { at: MIB, .. })
    ));
    assert!(!tool_writes(&view, &[7; 4096], 8192));
    let Some(crate::view::Failed::Disk { at, .. }) = view.failed() else {
        panic!("it isn't known")
    };
    assert_eq!(at, MIB + 8192);
}

#[test]
fn a_tool_can_cut_the_file_to_the_size_it_wants() {
    let disk = Disk::new(4);
    let view = disk.view((MIB, 2 * MIB), InUse::none(2 * MIB));
    let sizes = || {
        let said = run("stat", &["-c", "%s %b"], &view.file(), &NEVER).expect("read");
        String::from_utf8(said).expect("text").trim().to_owned()
    };
    assert_eq!(sizes(), "2097152 4096");
    run("truncate", &["-s", "8192"], &view.file(), &NEVER).expect("cut");
    assert_eq!(sizes(), "8192 16");
}

#[test]
fn the_size_of_a_cluster_is_read_from_the_filesystem() {
    let size = |name: &[u8; 4], sector: u16, sectors: u8| {
        let file = tempfile::NamedTempFile::new().expect("a file");
        let mut start = [0; 4096];
        start[3..7].copy_from_slice(name);
        start[11..13].copy_from_slice(&sector.to_le_bytes());
        start[13] = sectors;
        std::fs::write(file.path(), start).expect("written");
        cluster(file.path()).ok()
    };
    assert_eq!(size(b"NTFS", 512, 8), Some(4096));
    assert_eq!(size(b"NTFS", 512, 128), Some(65536));
    // Above that, it is a power of two.
    assert_eq!(size(b"NTFS", 512, 244), Some(2 * MIB));
    for (name, sector, sectors) in [
        (b"NTFX", 512, 8),
        (b"NTFS", 512, 3),
        (b"NTFS", 128, 1),
        (b"NTFS", 512, 243),
        (b"NTFS", 0, 8),
    ] {
        assert_eq!(size(name, sector, sectors), None, "{sector} {sectors}");
    }
}

#[test]
fn a_disk_that_is_only_looked_at_can_be_read_and_not_written() {
    let disk = Disk::new(1);
    let looked = crate::server::ReadOnly(disk.disk.clone());
    assert_eq!(looked.length(), MIB);
    let mut bytes = [0; 4];
    looked.read_back(&mut bytes, 512).expect("read");
    assert_eq!(bytes, [0xA5; 4]);
    looked.write_at(&[1; 512], 0).expect_err("only looked at");
    assert!(disk.bytes().iter().all(|&byte| byte == 0xA5));
}

#[test]
fn a_view_that_is_over_waits_for_no_one_and_reads_nothing_more() {
    let disk = Disk::new(8);
    let view = disk.view((MIB, 4 * MIB), InUse::all());
    // It has the file open, and reads on once it is told to.
    let mut reader = Command::new("sh")
        .args([
            "-c",
            "exec 3<\"$0\"; echo open; read -r _; dd bs=1M skip=2 count=1 of=/dev/null <&3",
        ])
        .arg(view.file())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run");
    let mut said = [0; 5];
    let out = reader.stdout.as_mut().expect("piped");
    std::io::Read::read_exact(out, &mut said).expect("open");
    let (over, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        view.end();
        over.send(()).expect("waited for");
    });
    ended
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("it waits for no one");
    let told = reader.stdin.take().expect("piped");
    std::io::Write::write_all(&mut &told, b"\n").expect("told");
    drop(told);
    assert!(!reader.wait().expect("run").success(), "it read on");
}

/// A disk that answers no read until it is let to.
struct Silent(std::sync::Mutex<()>);

impl Bytes for Silent {
    fn length(&self) -> u64 {
        MIB
    }
    fn read_at(&self, _: &mut [u8], _: u64) -> std::io::Result<()> {
        drop(self.0.lock().expect("unpoisoned"));
        Ok(())
    }
}

#[test]
fn a_view_of_a_disk_that_does_not_answer_is_over_all_the_same() {
    let silent = Arc::new(Silent(std::sync::Mutex::new(())));
    let waits = silent.0.lock().expect("unpoisoned");
    let folder = tempfile::tempdir().expect("a folder");
    let disk = Arc::new(crate::server::ReadOnly(silent.clone()));
    let place = (0, MIB);
    let view = View::of(disk, place, InUse::all(), MIB, folder.path()).expect("shown");
    let mut reader = Command::new("dd")
        .arg(format!("if={}", view.file().display()))
        .args(["of=/dev/null", "count=1"])
        .spawn()
        .expect("run");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let (over, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        view.end();
        over.send(()).expect("waited for");
    });
    let went = ended.recv_timeout(std::time::Duration::from_secs(5));
    drop(waits);
    went.expect("it waits for no disk");
    // By now it can be something else's.
    assert!(!reader.wait().expect("run").success(), "it was given");
}
