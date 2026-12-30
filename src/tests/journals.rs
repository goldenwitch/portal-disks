// SPDX-License-Identifier: BUSL-1.1
//! The journal in a folder.

use std::fs;

use crate::{FolderJournal, Journal, Name};

fn journal() -> (tempfile::TempDir, FolderJournal) {
    // Not in the system's folder for such, which can be in memory.
    let folder = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("a folder");
    let journal = FolderJournal::at(folder.path().join("journal")).expect("a journal");
    (folder, journal)
}

#[test]
fn records_are_kept_in_order_until_their_change_is_erased() {
    let (folder, journal) = journal();
    let (one, other) = (Name::new(), Name::new());
    assert_ne!(one, other);
    assert_eq!(format!("{one:?}"), format!("Name({one})"));
    assert_eq!(Name::from_bytes(one.to_bytes()), one);
    assert_eq!(journal.changes().expect("read"), []);
    for record in [&b"a"[..], b"", b"bc"] {
        journal.add(one, record).expect("added");
    }
    journal.add(other, b"d").expect("added");
    // Opened again, as after a restart, beside files that aren't the journal's.
    let at = folder.path().join("journal");
    fs::write(at.join("notes.txt"), "x").expect("written");
    fs::write(at.join("0.change"), "x").expect("written");
    let journal = FolderJournal::at(at).expect("a journal");
    let mut both = [one, other];
    both.sort();
    assert_eq!(journal.changes().expect("read"), both);
    assert_eq!(journal.records(one).expect("read"), [&b"a"[..], b"", b"bc"]);
    journal.erase(one).expect("erased");
    journal.erase(one).expect("erased already");
    assert_eq!(journal.records(one).expect("read"), [b""; 0]);
    assert_eq!(journal.changes().expect("read"), [other]);
}

#[test]
fn a_record_that_was_cut_off_is_none_and_hides_none_after_it() {
    let (folder, journal) = journal();
    let name = Name::new();
    journal.add(name, b"first").expect("added");
    journal.add(name, b"second").expect("added");
    let file = folder.path().join("journal").join(format!("{name}.change"));
    let whole = fs::read(&file).expect("read");
    for length in 13..whole.len() {
        fs::write(&file, &whole[..length]).expect("written");
        assert_eq!(journal.records(name).expect("read"), [b"first"], "{length}");
        journal.add(name, b"third").expect("added");
        assert_eq!(
            journal.records(name).expect("read"),
            [&b"first"[..], b"third"],
            "{length}"
        );
    }
    let mut torn = whole.clone();
    torn[whole.len() - 1] ^= 1;
    fs::write(&file, &torn).expect("written");
    assert_eq!(journal.records(name).expect("read"), [b"first"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_folder_in_memory_is_no_place_for_a_journal() {
    let error = FolderJournal::at("/dev/shm/portal-disks-test").expect_err("in memory");
    fs::remove_dir("/dev/shm/portal-disks-test").expect("empty");
    assert!(error.to_string().contains("in memory"), "{error}");
}

#[test]
fn records_that_come_at_once_are_all_kept() {
    let (folder, journal) = journal();
    let name = Name::new();
    // One of a session that was lost, and one of the next, which know nothing of each other.
    let other = FolderJournal::at(folder.path().join("journal")).expect("a journal");
    std::thread::scope(|threads| {
        for journal in [&journal, &other] {
            threads.spawn(|| (0..40_u8).for_each(|n| journal.add(name, &[n; 100]).expect("added")));
        }
    });
    assert_eq!(journal.records(name).expect("read").len(), 80);
}

#[test]
fn what_can_not_be_read_or_erased_is_not_taken_for_nothing() {
    let (folder, journal) = journal();
    let name = Name::new();
    let file = folder.path().join("journal").join(format!("{name}.change"));
    fs::create_dir(&file).expect("made");
    journal.records(name).expect_err("no file");
    journal.erase(name).expect_err("no file");
    fs::remove_dir(&file).expect("removed");
    assert_eq!(journal.records(name).expect("read").len(), 0);
    journal.erase(name).expect("nothing to erase");
}

/// A name that leads nowhere is told apart from one that isn't there.
#[cfg(target_os = "linux")]
#[test]
fn a_file_that_leads_in_a_circle_is_an_error() {
    let (folder, journal) = journal();
    let name = Name::new();
    let file = folder.path().join("journal").join(format!("{name}.change"));
    std::os::unix::fs::symlink(&file, &file).expect("linked");
    journal.records(name).expect_err("it goes in a circle");
}
