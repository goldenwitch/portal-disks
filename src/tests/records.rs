// SPDX-License-Identifier: BUSL-1.1
//! The journal in a folder, and what its records say.

use std::fs;

use crate::engine::{Far, Piece, Record, State, Step};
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

fn piece(at: u64) -> Piece {
    Piece {
        at,
        old: vec![1; 512],
        new: vec![2; 512],
    }
}

fn records() -> Vec<Record> {
    let step = |start: Option<Piece>, halves| Step {
        start,
        others: vec![piece(5), piece(6)],
        halves,
        marks: vec![piece(7)],
    };
    vec![
        Record::Begun(b"x".to_vec()),
        Record::Ready(step(Some(piece(1)), Some([piece(2), piece(3)]))),
        Record::Ready(step(None, None)),
        Record::Erasing {
            asked: b"y".to_vec(),
            from: 8,
            length: 9,
        },
        Record::Most(10),
        Record::Safe(11, [12; 32]),
        Record::Belongs(vec![13]),
        Record::Done(vec![14]),
        Record::NotDone("é".to_owned()),
    ]
}

#[test]
fn a_record_is_read_as_it_was_written_and_nothing_else_is() {
    for record in records() {
        let bytes = record.to_bytes();
        assert_eq!(Record::from_bytes(&bytes).as_ref(), Some(&record));
        assert_eq!(
            Record::from_bytes(&bytes[..bytes.len() - 1]),
            None,
            "{record:?}"
        );
        assert_eq!(
            Record::from_bytes(&[&bytes[..], &[0]].concat()),
            None,
            "{record:?}"
        );
    }
    assert_eq!(Record::from_bytes(&[]), None);
    assert_eq!(Record::from_bytes(&[9]), None);
    // A piece has whole sectors, and as many old as new.
    for (old, new) in [(511, 511), (512, 1024)] {
        let odd = Piece {
            at: 0,
            old: vec![0; old],
            new: vec![0; new],
        };
        let step = Step {
            marks: vec![odd],
            ..Step::default()
        };
        assert_eq!(Record::from_bytes(&Record::Ready(step).to_bytes()), None);
    }
}

fn state(records: &[Record]) -> Option<State> {
    State::of(&records.iter().map(Record::to_bytes).collect::<Vec<_>>())
}

#[test]
fn the_records_together_say_where_a_change_is() {
    let all = records();
    let [begun, ready, _, erasing, most, safe, belongs, done, not] = &all[..] else {
        panic!()
    };
    let of = |records: &[&Record]| {
        state(
            &records
                .iter()
                .map(|&record| record.clone())
                .collect::<Vec<_>>(),
        )
    };
    let (x, y) = (b"x".to_vec(), b"y".to_vec());
    assert_eq!(of(&[]), None);
    // Each can be there twice, where the journal's answer was lost.
    assert_eq!(of(&[begun, begun]), Some(State::Begun { asked: x.clone() }));
    let Record::Ready(step) = ready else { panic!() };
    let is_ready = Some(State::Ready {
        asked: x.clone(),
        step: step.clone(),
    });
    assert_eq!(of(&[begun, ready, ready]), is_ready);
    assert_eq!(
        of(&[begun, ready, done, done]),
        Some(State::Done {
            asked: x.clone(),
            said: vec![14]
        })
    );
    assert_eq!(
        of(&[begun, not]),
        Some(State::NotDone {
            asked: x,
            why: "é".to_owned()
        })
    );
    let is_erasing = |far, belongs| {
        Some(State::Erasing {
            asked: y.clone(),
            from: 8,
            length: 9,
            far,
            belongs,
        })
    };
    assert_eq!(of(&[erasing, erasing]), is_erasing(Far::default(), None));
    let far = Far {
        most: 10,
        safe: 11,
        stretches: vec![(11, [12; 32])],
    };
    assert_eq!(
        of(&[erasing, most, &Record::Most(3), safe, safe]),
        is_erasing(far.clone(), None)
    );
    assert_eq!(
        of(&[erasing, most, safe, belongs]),
        is_erasing(far, Some(vec![13]))
    );
    // Gone on with from an earlier place, the later stretches are to be written again.
    let again = [
        erasing,
        &Record::Safe(4, [4; 32]),
        &Record::Safe(8, [8; 32]),
        safe,
        &Record::Safe(8, [7; 32]),
    ];
    let far = Far {
        most: 0,
        safe: 8,
        stretches: vec![(4, [4; 32]), (8, [7; 32])],
    };
    assert_eq!(of(&again), is_erasing(far, None));
    for nonsense in [
        &[ready][..],
        &[most],
        &[done],
        &[erasing, begun],
        &[erasing, ready],
        &[begun, most],
        &[begun, erasing],
    ] {
        assert_eq!(of(nonsense), None, "{nonsense:?}");
    }
}
