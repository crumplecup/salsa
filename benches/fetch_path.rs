//! What a cached query fetch costs, and nothing else.
//!
//! A plain `main`, so that callgrind sees only the fetch: `fetch_cached` is the function to
//! `--toggle-collect`, and the difference between two numbers of `ROUNDS` (the first argument,
//! default 1) is the cost of the fetches in the difference. Each round fetches the memo of
//! `ROOTS` queries that was made before, in the same revision, which is the path through the
//! ingredient cache, the table lookup, the slot, and the memo.

use std::hint::black_box;

const ROOTS: usize = 256;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Has<Cell>
    + salsa::Has<Round>
    + salsa::Has<Cells>
    + salsa::Has<nested>
    + salsa::Has<root>
{
}

#[salsa::db(jars(Cell, Round, Cells, nested, root))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct Round {
    #[returns(copy)]
    value: usize,
}

/// Runs again each round: its cached fetches of `root` are nested, as a query's are.
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn nested(db: &impl Needs, round: Round, cells: Cells) -> usize {
    let _ = round.value(db);
    cells.list(db).iter().map(|&cell| root(db, cell)).sum()
}

#[salsa::input]
struct Cells {
    #[returns(ref)]
    list: Vec<Cell>,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn root(db: &impl Needs, input: Cell) -> usize {
    input.value(db) + 1
}

/// Makes the memos; kept out of `fetch_cached`, which is what is counted.
#[inline(never)]
fn warm(db: &TestDb, cells: &[Cell]) -> usize {
    cells.iter().map(|&cell| root(db, cell)).sum()
}

#[inline(never)]
fn fetch_cached(db: &TestDb, cells: &[Cell], rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for &cell in cells {
            sum += root(black_box(db), black_box(cell));
        }
    }
    sum
}

/// Each round makes `nested` run again, and fetch the memo of every cell from inside it.
#[inline(never)]
fn fetch_nested(db: &mut TestDb, round: Round, cells: Cells, rounds: usize) -> usize {
    let mut sum = 0;
    for r in 0..rounds {
        round.set_value(db).to(r + 1);
        sum += nested(db, round, cells);
    }
    sum
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|it| it.parse().ok())
        .unwrap_or(1);
    let mut db = TestDb::default();
    let cells: Vec<Cell> = (0..ROOTS).map(|value| Cell::new(&db, value)).collect();
    let expected: usize = (0..ROOTS).map(|value| value + 1).sum();
    // Made once, so that every fetch that is counted is of a memo.
    assert_eq!(warm(&db, &cells), expected);
    // `NESTED=<cells>` runs the nested variant instead, with that many cells.
    if let Some(count) = std::env::var("NESTED")
        .ok()
        .and_then(|it| it.parse::<usize>().ok())
    {
        let list: Vec<Cell> = (0..count).map(|value| Cell::new(&db, value)).collect();
        warm(&db, &list);
        let round = Round::new(&db, 0);
        let cells = Cells::new(&db, list);
        black_box(fetch_nested(&mut db, round, cells, rounds));
        return;
    }
    // `ATTACHED=1` makes the fetches from inside one attachment of the database, as the code of a
    // caller that attached once at its entry makes them.
    if std::env::var("ATTACHED").is_ok() {
        let sum = salsa::attach(&db, || fetch_cached(&db, &cells, rounds));
        assert_eq!(black_box(sum), expected * rounds);
        return;
    }
    assert_eq!(
        black_box(fetch_cached(&db, &cells, rounds)),
        expected * rounds
    );
}
