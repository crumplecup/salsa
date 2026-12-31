//! What it costs to have the slot of a struct that was adopted: `adopt` and then `slotted`, which looks the slot up again by its id,
//! against `adopt_slot`, which looks it up once.
//!
//! A plain `main`, for callgrind: the mode is the first argument (`input_adopt_then_slotted`, `input_adopt_slot`,
//! `interned_adopt_then_slotted`, `interned_adopt_slot`) and the number of rounds is the second (default 1). `run_*` are the functions to
//! `--toggle-collect`; the difference between two numbers of rounds is the cost of the rounds in the difference.

use std::hint::black_box;

const COUNT: usize = 256;

#[salsa::db(jars(Cell, Name<'static>))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::interned]
struct Name<'db> {
    #[returns(copy)]
    value: usize,
}

fn main() {
    let mut args = std::env::args()
        .skip(1)
        .filter(|arg| !arg.starts_with("--"));
    let mode = args.next().unwrap_or_else(|| "input_adopt_slot".into());
    let rounds: usize = args.next().map_or(1, |rounds| rounds.parse().unwrap());
    let (db, mut outside) = TestDb::open();
    let (cells, names) = outside
        .session(&db, |session| {
            let cells: Vec<salsa::Detached<Cell, TestDb>> = (0..COUNT)
                .map(|value| {
                    let made = Cell::new_in(session, value).key();
                    session.detach(made)
                })
                .collect();
            let names: Vec<salsa::Detached<Name<'static>, TestDb>> = (0..COUNT)
                .map(|value| {
                    let made = Name::new_in(session, value).key();
                    session.detach(made)
                })
                .collect();
            (cells, names)
        })
        .unwrap();
    let expected = COUNT * (COUNT - 1) / 2 * rounds;
    let sum: usize = match mode.as_str() {
        "input_adopt_then_slotted" => (0..rounds)
            .map(|_| run_input_adopt_then_slotted(&mut outside, &db, &cells))
            .sum(),
        "input_adopt_slot" => (0..rounds)
            .map(|_| run_input_adopt_slot(&mut outside, &db, &cells))
            .sum(),
        "interned_adopt_then_slotted" => (0..rounds)
            .map(|_| run_interned_adopt_then_slotted(&mut outside, &db, &names))
            .sum(),
        "interned_adopt_slot" => (0..rounds)
            .map(|_| run_interned_adopt_slot(&mut outside, &db, &names))
            .sum(),
        other => panic!("no mode `{other}`"),
    };
    assert_eq!(black_box(sum), expected);
}

#[inline(never)]
fn run_input_adopt_then_slotted(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    cells: &[salsa::Detached<Cell, TestDb>],
) -> usize {
    outside
        .session(black_box(db), |session| {
            let mut sum = 0;
            for &cell in cells {
                let key = session.attach(black_box(cell)).unwrap();
                sum += Cell::value_in(session.slotted(key), session);
            }
            sum
        })
        .unwrap()
}

#[inline(never)]
fn run_input_adopt_slot(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    cells: &[salsa::Detached<Cell, TestDb>],
) -> usize {
    outside
        .session(black_box(db), |session| {
            let mut sum = 0;
            for &cell in cells {
                sum += Cell::value_in(session.attach_slot(black_box(cell)).unwrap(), session);
            }
            sum
        })
        .unwrap()
}

#[inline(never)]
fn run_interned_adopt_then_slotted(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    names: &[salsa::Detached<Name<'static>, TestDb>],
) -> usize {
    outside
        .session(black_box(db), |session| {
            let mut sum = 0;
            for &name in names {
                let key = session.attach::<Name>(black_box(name)).unwrap();
                sum += Name::value_in(session.slotted(key), session);
            }
            sum
        })
        .unwrap()
}

#[inline(never)]
fn run_interned_adopt_slot(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    names: &[salsa::Detached<Name<'static>, TestDb>],
) -> usize {
    outside
        .session(black_box(db), |session| {
            let mut sum = 0;
            for &name in names {
                let plain = black_box(name);
                sum += Name::value_in(session.attach_slot(plain).unwrap(), session);
            }
            sum
        })
        .unwrap()
}
