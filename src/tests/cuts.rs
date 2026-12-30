// SPDX-License-Identifier: BUSL-1.1
//! The engine on a disk that loses what it hasn't kept: the power fails or the program ends at any write, any keep and any record,
//! and the change is gone on with until it is over. After each cut, the disk has to be as `design/changes.md` says.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use super::MIB;
use crate::bytes::Bytes;
use crate::engine::{
    Device, Erasing, Piece, Record, SECTOR, State, Step, Stopped, Way, belong, noted, tell,
};
use crate::journal::{Journal, Name};

/// Numbers that are as good as random, and the same each time.
pub(super) struct Chance(u64);

impl Chance {
    pub(super) fn below(&mut self, most: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % most
    }
}

struct World {
    /// From where on the disk gives back something else than it was given.
    lies: Option<u64>,
    /// What a power failure leaves, and what was written since the disk last kept everything.
    kept: Vec<u8>,
    since: Vec<(usize, Vec<u8>)>,
    records: Vec<Vec<u8>>,
    /// How many more things are done before the cut. There is none after it.
    left: usize,
    chance: Chance,
}

/// The computer, its disk and the journal.
#[derive(Clone)]
struct Cut(Arc<Mutex<World>>);

fn cut() -> io::Error {
    io::Error::other("cut off")
}

impl Cut {
    fn world(&self) -> MutexGuard<'_, World> {
        self.0.lock().expect("unpoisoned")
    }

    /// Whether the next thing is still done.
    fn does(&self) -> io::Result<MutexGuard<'_, World>> {
        let mut world = self.world();
        world.left = world.left.checked_sub(1).ok_or_else(cut)?;
        Ok(world)
    }

    /// The power fails: of what the disk hadn't kept, each sector is there or not.
    fn fails(&self) -> Vec<u8> {
        let mut world = self.world();
        for (at, bytes) in std::mem::take(&mut world.since) {
            // All, none or some of a write, so that each is likely.
            let all = world.chance.below(3);
            for (n, sector) in bytes.chunks(SECTOR).enumerate() {
                if all == 0 || all == 1 && world.chance.below(2) == 0 {
                    world.kept[at + n * SECTOR..][..sector.len()].copy_from_slice(sector);
                }
            }
        }
        world.kept.clone()
    }

    fn state(&self) -> Option<State> {
        State::of(&self.world().records)
    }
}

impl Bytes for Cut {
    fn length(&self) -> u64 {
        self.world().kept.len() as u64
    }

    fn read_at(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        let world = self.world();
        let from = at as usize;
        into.copy_from_slice(&world.kept[from..from + into.len()]);
        for (start, bytes) in &world.since {
            let (first, last) = (
                from.max(*start),
                (from + into.len()).min(start + bytes.len()),
            );
            if first < last {
                into[first - from..last - from]
                    .copy_from_slice(&bytes[first - start..last - start]);
            }
        }
        Ok(())
    }
}

impl Device for Cut {
    fn write_at(&self, bytes: &[u8], at: u64) -> io::Result<()> {
        self.does()?.since.push((at as usize, bytes.to_vec()));
        Ok(())
    }

    fn keep(&self) -> io::Result<()> {
        let mut world = self.does()?;
        for (at, bytes) in std::mem::take(&mut world.since) {
            world.kept[at..at + bytes.len()].copy_from_slice(&bytes);
        }
        Ok(())
    }

    fn read_back(&self, into: &mut [u8], at: u64) -> io::Result<()> {
        // It is asked for only once everything is kept.
        let world = self.world();
        assert!(world.since.is_empty());
        into.copy_from_slice(&world.kept[at as usize..][..into.len()]);
        if world.lies.is_some_and(|from| at >= from) {
            into[0] ^= 1;
        }
        Ok(())
    }
}

impl Journal for Cut {
    fn changes(&self) -> io::Result<Vec<Name>> {
        unimplemented!()
    }

    fn records(&self, _: Name) -> io::Result<Vec<Vec<u8>>> {
        unimplemented!()
    }

    fn add(&self, _: Name, record: &[u8]) -> io::Result<()> {
        let mut world = self.world();
        if let Some(left) = world.left.checked_sub(1) {
            world.left = left;
            world.records.push(record.to_vec());
            return Ok(());
        }
        // It was sent as the cut came, and can be there though no one was told.
        if world.left == 0 && world.chance.below(2) == 0 {
            world.records.push(record.to_vec());
        }
        world.left = 0;
        Err(cut())
    }

    fn erase(&self, _: Name) -> io::Result<()> {
        unimplemented!()
    }
}

const NAME: Name = Name([9; 16]);
const ASKED: &[u8] = b"asked";

/// A disk of two parts of its own: the first MiB of each has nothing in common with the other.
fn disk(chance: &mut Chance, length: u64) -> Vec<u8> {
    (0..length / 512)
        .flat_map(|n| [n as u8 ^ chance.below(256) as u8 | 1; SECTOR])
        .collect()
}

fn piece(old: &[u8], new: &[u8], from: u64, length: u64) -> Piece {
    let place = from as usize..(from + length) as usize;
    Piece {
        at: from,
        old: old[place.clone()].to_vec(),
        new: new[place].to_vec(),
    }
}

/// Where the filesystem is, the blocks that change in it, the halves of the table, a mark, and where nothing was.
const START: u64 = MIB;
const BLOCKS: [(u64, u64); 2] = [(2 * MIB + 4096, 8192), (3 * MIB, 4096)];

/// How long the disk is, and where the rest is on it. One whose table alone changes is small, as each cut goes through all of it.
struct Places {
    length: u64,
    halves: [(u64, u64); 2],
    mark: (u64, u64),
    free: (u64, u64),
}

const WITH_A_NOTE: Places = Places {
    length: 4 * MIB,
    halves: [(512, 16896), (4 * MIB - 16896, 16896)],
    mark: (3 * MIB + 65536, 512),
    free: (2 * MIB + 65536, 4096),
};
const TABLE_ALONE: Places = Places {
    length: 65536,
    halves: [(512, 16896), (65536 - 16896, 16896)],
    mark: (32768, 512),
    free: (20480, 4096),
};

impl Places {
    fn of(noted: bool) -> &'static Self {
        if noted { &WITH_A_NOTE } else { &TABLE_ALONE }
    }

    fn free(&self) -> std::ops::Range<usize> {
        self.free.0 as usize..(self.free.0 + self.free.1) as usize
    }
}

fn step(old: &[u8], new: &[u8], noted: bool, first_was_whole: bool) -> Step {
    let piece = |(from, length)| piece(old, new, from, length);
    Step {
        start: noted.then(|| piece((START, MIB))),
        others: if noted {
            BLOCKS.map(piece).into()
        } else {
            Vec::new()
        },
        halves: Some(Places::of(noted).halves.map(piece)),
        first_was_whole,
        marks: vec![piece(Places::of(noted).mark)],
    }
}

/// The disk as it is to be: `step` and what is free is new, and all else is old.
fn wanted(old: &[u8], step: &Step, other: &[u8]) -> Vec<u8> {
    let mut wanted = old.to_vec();
    let pieces = step
        .start
        .iter()
        .chain(&step.others)
        .chain(step.halves.iter().flatten())
        .chain(&step.marks);
    for piece in pieces {
        wanted[piece.at as usize..][..piece.new.len()].copy_from_slice(&piece.new);
    }
    let free = Places::of(step.start.is_some()).free();
    wanted[free.clone()].copy_from_slice(&other[free]);
    wanted
}

fn same(one: &[u8], other: &[u8], (from, length): (u64, u64)) -> bool {
    let place = from as usize..(from + length) as usize;
    one[place.clone()] == other[place]
}

/// Goes through one change that is prepared first, cut off over and over, and gives how it ended.
fn prepared(seed: u64, with_note: bool) -> State {
    let mut chance = Chance(seed);
    let places = Places::of(with_note);
    let (old, other) = (
        disk(&mut chance, places.length),
        disk(&mut chance, places.length),
    );
    // Some have a table of which only the second half is any good.
    let step = step(&old, &other, with_note, !seed.is_multiple_of(5));
    let new = wanted(&old, &step, &other);
    let free = &new[places.free()];
    // A change to the table alone has few steps, and more of them are cut off so.
    let (few, many) = if with_note { (30, 60) } else { (11, 22) };
    let left = chance.below(few);
    let world = World {
        lies: None,
        kept: old.clone(),
        since: Vec::new(),
        records: Vec::new(),
        left,
        chance,
    };
    let cut = Cut(Arc::new(Mutex::new(world)));
    let begin = || {
        tell(&cut, NAME, &Record::Begun(ASKED.to_vec()))?;
        cut.write_at(free, places.free.0)
            .and_then(|()| cut.keep())
            .map_err(|error| Stopped::Disk { error, at: 0 })?;
        tell(&cut, NAME, &Record::Ready(step.clone()))?;
        step.write(&cut, NAME, Way::Finish)?;
        tell(&cut, NAME, &Record::Done(Vec::new()))
    };
    let mut went = begin();
    for cuts in 0.. {
        let state = cut.state();
        let power = cut.world().chance.below(3) > 0;
        if went.is_ok() || power {
            let now = cut.fails();
            check_prepared(&now, &old, &new, &step, state.as_ref());
        }
        if let Some(over @ (State::Done { .. } | State::NotDone { .. })) = state {
            return over;
        }
        // Half of them are left alone in the end.
        let left = cut.world().chance.below(if cuts < 6 { few } else { many });
        cut.world().left = left;
        let way = if cut.world().chance.below(2) == 0 {
            Way::Finish
        } else {
            Way::Reverse
        };
        went = (|| match state {
            None => begin(),
            Some(State::Begun { .. }) => tell(&cut, NAME, &Record::NotDone("cut off".into())),
            Some(State::Ready { asked, step: kept }) => {
                assert_eq!((&asked[..], &kept), (ASKED, &step));
                kept.undisturbed(&cut, NAME)?;
                kept.write(&cut, NAME, way)?;
                let over = match way {
                    Way::Finish => Record::Done(Vec::new()),
                    Way::Reverse => Record::NotDone("reversed".into()),
                };
                tell(&cut, NAME, &over)
            }
            Some(other) => panic!("{other:?}"),
        })();
        if let Err(Stopped::Disturbed { at } | Stopped::Differs { at }) = went {
            panic!("seed {seed}: something else wrote at {at}");
        }
    }
    unreachable!()
}

fn check_prepared(now: &[u8], old: &[u8], new: &[u8], step: &Step, state: Option<&State>) {
    let places = Places::of(step.start.is_some());
    let but_free = |one: &[u8]| {
        let mut one = one.to_vec();
        one[places.free()].fill(0);
        one
    };
    match state {
        None | Some(State::Begun { .. } | State::NotDone { .. }) => {
            assert!(but_free(now) == but_free(old), "not as it was")
        }
        Some(State::Done { .. }) => assert!(now == new, "not done"),
        _ => {}
    }
    let half = |of: &[u8]| places.halves.map(|half| same(now, of, half));
    let (mut olds, news) = (half(old), half(new));
    olds[0] &= step.first_was_whole;
    assert!(
        olds[0] || news[0] || olds[1] || news[1],
        "neither half of the table is whole"
    );
    if step.start.is_none() {
        return;
    }
    // What looks whole by its first sector or by a later one has all else as it belongs to that.
    for (looks, halves) in [(old, olds), (new, news)] {
        for sector in [START, START + 1024] {
            let is_note = noted(&now[START as usize..]).is_some() && sector == START;
            if !is_note && same(now, looks, (sector, 512)) && !same(old, new, (sector, 512)) {
                assert!(
                    BLOCKS.iter().all(|&block| same(now, looks, block)),
                    "it looks whole"
                );
                let first = olds[0] || news[0];
                assert!(
                    if first { halves[0] } else { halves[1] },
                    "the table has another size"
                );
            }
        }
    }
}

#[test]
fn a_change_that_is_prepared_first_is_done_or_as_it_was_wherever_it_is_cut_off() {
    let (mut done, mut not) = (0, 0);
    // Some faults show only where the power fails twice in the same place.
    for seed in 0..1200 {
        match prepared(seed, seed % 6 == 0) {
            State::Done { .. } => done += 1,
            _ => not += 1,
        }
    }
    assert!(done > 50 && not > 50, "{done} {not}");
}

/// Goes through a disk image that is written over a disk, or a format, cut off over and over, and gives how it ended.
fn erased(seed: u64, is_format: bool) -> State {
    let mut chance = Chance(seed);
    let length = 4 * MIB;
    let (old, image) = (disk(&mut chance, length), disk(&mut chance, length));
    // Some are shorter than the disk, and some than the first MiB.
    let lengths = [length, 3 * MIB + 512, 4096];
    let image = &image[..lengths[if is_format { 0 } else { chance.below(3) }] as usize];
    let stretch = 700 * 1024;
    let clear = [(length - 4096, 4096)];
    let left = chance.below(40);
    let world = World {
        lies: None,
        kept: old.clone(),
        since: Vec::new(),
        records: Vec::new(),
        left,
        chance,
    };
    let cut = Cut(Arc::new(Mutex::new(world)));
    let start = &image[..image.len().min(MIB as usize)];
    let go_on = |mut erasing: Erasing, safe: u64| {
        if is_format {
            // A tool writes as it likes, and keeps nothing.
            erasing.allow(length)?;
            for (n, bytes) in image.chunks(MIB as usize).enumerate().skip(1) {
                cut.write_at(bytes, n as u64 * MIB)
                    .map_err(|error| Stopped::Disk { error, at: 0 })?;
            }
            erasing.end(start)?;
            return tell(&cut, NAME, &Record::Done(Vec::new()));
        }
        for bytes in image[safe as usize..].chunks(stretch) {
            erasing.stretch(bytes)?;
        }
        erasing.end(start)?;
        tell(&cut, NAME, &Record::Done(Vec::new()))
    };
    let begin = || {
        go_on(
            Erasing::begin(&cut, &cut, NAME, (0, length), ASKED.to_vec(), &clear)?,
            0,
        )
    };
    let mut went = begin();
    for cuts in 0.. {
        let state = cut.state();
        if went.is_ok() || cut.world().chance.below(3) > 0 {
            check_erased(&cut.fails(), &old, image, state.as_ref());
        }
        if let Some(over @ (State::Done { .. } | State::NotDone { .. })) = state {
            return over;
        }
        let left = cut.world().chance.below(if cuts < 4 { 40 } else { 80 });
        cut.world().left = left;
        went = (|| match state {
            None => begin(),
            Some(State::Erasing {
                from,
                length,
                far,
                belongs,
                ..
            }) => {
                let safe = far.safe;
                if let Some(belongs) = belongs {
                    belong(&cut, from, &belongs)?;
                    return tell(&cut, NAME, &Record::Done(Vec::new()));
                }
                match Erasing::again(&cut, &cut, NAME, (from, length), far, &clear)? {
                    Some(erasing) => go_on(erasing, safe),
                    None => tell(&cut, NAME, &Record::NotDone("nothing was erased".into())),
                }
            }
            Some(other) => panic!("{other:?}"),
        })();
        if let Err(Stopped::Disturbed { at } | Stopped::Differs { at }) = went {
            panic!("seed {seed}: something else wrote at {at}");
        }
    }
    unreachable!()
}

fn check_erased(now: &[u8], old: &[u8], image: &[u8], state: Option<&State>) {
    match state {
        None | Some(State::NotDone { .. }) => assert!(now == old, "it was erased"),
        Some(State::Done { .. }) => assert!(now[..image.len()] == *image, "not done"),
        Some(State::Erasing { far, belongs, .. }) => {
            let first = noted(now).is_some();
            assert!(
                first || now == old || belongs.is_some(),
                "it doesn't say that it was erased"
            );
            let held = image.len().min(MIB as usize);
            let safe = far.safe as usize;
            assert!(
                safe <= held || now[held..safe] == image[held..safe],
                "less is there than the journal says"
            );
            // Past the first MiB, what the journal doesn't say is untouched, but for the mark at the end.
            let most = (far.most as usize).max(MIB as usize);
            let end = old.len() - 4096;
            assert!(
                most >= end || now[most..end] == old[most..end],
                "more was written over than the journal says"
            );
            if !first && belongs.is_some() {
                assert!(now[..image.len()] == *image, "it looks whole");
            }
        }
        Some(other) => panic!("{other:?}"),
    }
}

#[test]
fn a_disk_image_goes_on_until_all_of_it_is_there_wherever_it_is_cut_off() {
    let (mut done, mut not) = (0, 0);
    for seed in 0..150 {
        match erased(seed, seed % 3 == 0) {
            State::Done { .. } => done += 1,
            _ => not += 1,
        }
    }
    // Few are cut off just as they begin.
    assert!(done > 50 && not > 1, "{done} {not}");
}

#[test]
fn what_something_else_wrote_since_is_not_written_over() {
    let mut chance = Chance(1);
    let (old, other) = (disk(&mut chance, 4 * MIB), disk(&mut chance, 4 * MIB));
    let step = step(&old, &other, true, true);
    let on = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut kept = old.clone();
        change(&mut kept);
        let world = World {
            lies: None,
            kept,
            since: Vec::new(),
            records: Vec::new(),
            left: 0,
            chance: Chance(1),
        };
        step.undisturbed(&Cut(Arc::new(Mutex::new(world))), NAME)
    };
    assert!(on(&|_| {}).is_ok());
    // The new, and the note, are its own.
    assert!(on(&|kept| kept.copy_from_slice(&wanted(&old, &step, &other))).is_ok());
    let note = [&crate::engine::NOTE[..], &NAME.0].concat();
    let noting = |name: u8| {
        let mut note = note.clone();
        note[47] = name;
        note
    };
    let put = |kept: &mut Vec<u8>, name: u8| {
        kept[START as usize..][..MIB as usize].fill(0);
        kept[START as usize..][..48].copy_from_slice(&noting(name));
    };
    assert!(on(&|kept| put(kept, 9)).is_ok());
    let at = |went: Result<(), Stopped>| match went {
        Err(Stopped::Disturbed { at }) => at,
        other => panic!("{other:?}"),
    };
    assert_eq!(at(on(&|kept| put(kept, 8))), START);
    for place in [
        START + 512,
        BLOCKS[0].0 + 4096,
        BLOCKS[1].0,
        WITH_A_NOTE.halves[0].0,
        WITH_A_NOTE.halves[1].0 + 512,
        WITH_A_NOTE.mark.0,
    ] {
        assert_eq!(at(on(&|kept| kept[place as usize + 9] ^= 1)), place);
    }
    // What it doesn't write is no matter.
    assert!(on(&|kept| kept[WITH_A_NOTE.free.0 as usize] ^= 1).is_ok());
}

#[test]
fn a_disk_that_does_not_keep_what_it_was_given_is_found_out() {
    // A part that starts at the first MiB, written in two stretches of one and a half. The disk is wrong in neither, or from one on.
    let second = MIB + (3 << 19);
    for (lies, differs) in [
        (None, None),
        (Some(2 * MIB), Some(MIB)),
        (Some(second), Some(second)),
    ] {
        let mut chance = Chance(3);
        let (old, image) = (disk(&mut chance, 4 * MIB), disk(&mut chance, 3 * MIB));
        let world = World {
            lies,
            kept: old,
            since: Vec::new(),
            records: Vec::new(),
            left: 100,
            chance,
        };
        let cut = Cut(Arc::new(Mutex::new(world)));
        let mut erasing =
            Erasing::begin(&cut, &cut, NAME, (MIB, 3 * MIB), ASKED.to_vec(), &[]).expect("begun");
        for stretch in image.chunks(3 << 19) {
            erasing.stretch(stretch).expect("written");
        }
        // The first MiB is compared with what the application gave, and what is on the disk with its digests.
        let went = match erasing.end(&image[..MIB as usize]) {
            Ok(()) => None,
            Err(Stopped::Differs { at }) => Some(at),
            Err(other) => panic!("{other:?}"),
        };
        assert_eq!(went, differs);
        let is_belongs =
            |record: &Vec<u8>| matches!(Record::from_bytes(record), Some(Record::Belongs(_)));
        assert_eq!(
            cut.world().records.iter().any(is_belongs),
            differs.is_none()
        );
        // It is gone on with from the stretch that differs, and is then right.
        if let Some(differs) = differs {
            cut.world().lies = None;
            let Some(State::Erasing { far, .. }) = cut.state() else {
                panic!("it is erased")
            };
            let safe = far.safe;
            assert_eq!(safe, differs - MIB);
            let again = Erasing::again(&cut, &cut, NAME, (MIB, 3 * MIB), far, &[]);
            let mut again = again.expect("read").expect("begun");
            for stretch in image[safe as usize..].chunks(3 << 19) {
                again.stretch(stretch).expect("written");
            }
            again.end(&image[..MIB as usize]).expect("the same");
            assert!(cut.world().kept[MIB as usize..] == image);
        }
    }
}

#[test]
fn a_last_step_that_leaves_the_table_as_it_was_is_complete_once_all_else_is_there() {
    let mut chance = Chance(5);
    let (old, other) = (disk(&mut chance, 4 * MIB), disk(&mut chance, 4 * MIB));
    let mut step = step(&old, &other, true, true);
    for half in step.halves.iter_mut().flatten() {
        half.new = half.old.clone();
    }
    let on = |kept: Vec<u8>| {
        let world = World {
            lies: None,
            kept,
            since: Vec::new(),
            records: Vec::new(),
            left: 0,
            chance: Chance(1),
        };
        step.is_complete(&Cut(Arc::new(Mutex::new(world))), NAME)
    };
    assert!(!on(old.clone()));
    let mut new = wanted(&old, &step, &other);
    assert!(on(new.clone()));
    // One of its other blocks isn't there.
    new[BLOCKS[1].0 as usize] ^= 1;
    assert!(!on(new));
}

#[test]
fn a_change_is_shown_by_the_half_of_the_table_that_a_system_goes_by() {
    let mut chance = Chance(7);
    let length = TABLE_ALONE.length;
    let (old, other) = (disk(&mut chance, length), disk(&mut chance, length));
    // What the first half has now, whether it was whole before, whether the second has the new, and whether the change is shown.
    for (first, was_whole, second_is_new, is_shown) in [
        ("old", true, false, false),
        ("old", true, true, false),
        ("old", false, false, false),
        ("old", false, true, true),
        ("torn", true, false, false),
        ("torn", true, true, true),
        ("new", true, false, true),
        ("new", false, false, true),
    ] {
        let step = step(&old, &other, false, was_whole);
        let [one, two] = step.halves.as_ref().expect("a table");
        let mut kept = old.clone();
        let mut put =
            |at: u64, bytes: &[u8]| kept[at as usize..][..bytes.len()].copy_from_slice(bytes);
        match first {
            "torn" => put(one.at, &one.new[..SECTOR]),
            "new" => put(one.at, &one.new),
            _ => {}
        }
        if second_is_new {
            put(two.at, &two.new);
        }
        let world = World {
            lies: None,
            kept,
            since: Vec::new(),
            records: Vec::new(),
            left: 0,
            chance: Chance(1),
        };
        let shown = step.is_shown(&Cut(Arc::new(Mutex::new(world))));
        assert_eq!(shown, is_shown, "{first} {was_whole} {second_is_new}");
    }
}
