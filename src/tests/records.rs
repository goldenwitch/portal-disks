// SPDX-License-Identifier: BUSL-1.1
//! What the records of a change say.

use crate::engine::{Far, Piece, Record, State, Step};

fn piece(at: u64) -> Piece {
    Piece {
        at,
        old: vec![1; 512],
        new: vec![2; 512],
    }
}

fn records() -> Vec<Record> {
    let step = |start: Option<Piece>, halves| Step {
        first_was_whole: start.is_some(),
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
        Record::NotDone(vec![15]),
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
    assert_eq!(Record::from_bytes(&[10]), None);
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
            why: vec![15]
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
    // One that comes late changes nothing.
    assert_eq!(of(&[begun, ready, done, ready]), of(&[begun, ready, done]));
    for nonsense in [
        &[ready][..],
        &[most],
        &[done],
        &[erasing, ready],
        &[begun, most],
    ] {
        assert_eq!(of(nonsense), None, "{nonsense:?}");
    }
}

/// A record of a session that was lost can reach the journal after newer ones.
#[test]
fn a_late_record_of_the_beginning_changes_nothing() {
    use crate::engine::{Record, State, Step};
    let asked = || b"asked".to_vec();
    let erasing = || Record::Erasing {
        asked: asked(),
        from: 0,
        length: 100,
    };
    let of = |records: &[Record]| {
        let records: Vec<_> = records.iter().map(Record::to_bytes).collect();
        State::of(&records)
    };
    let ready = [Record::Begun(asked()), Record::Ready(Step::default())];
    let far = [
        erasing(),
        Record::Most(20),
        Record::Safe(10, [1; 32]),
        Record::Belongs(vec![1]),
    ];
    for (records, late) in [(&ready[..], Record::Begun(asked())), (&far[..], erasing())] {
        let state = of(records);
        assert!(state.is_some());
        let late = [records, &[late]].concat();
        assert_eq!(of(&late), state);
    }
}
