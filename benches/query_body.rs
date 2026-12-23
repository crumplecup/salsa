//! What the reads inside a query cost when the query body holds its proof (`with_query`) and when it calls with the plain database.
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
    + salsa::Has<nested_query>
    + salsa::Has<root>
{
}

#[salsa::db(jars(Cell, Round, Cells, nested, nested_query, root))]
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

/// The same, with the body in a `Query`: the proof is found once, each cell is let in once, and each read is of the query that is running.
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn nested_query(db: &impl Needs, round: Round, cells: Cells) -> usize {
    let _ = round.value(db);
    salsa::with_query(db, |query| {
        cells
            .list(db)
            .iter()
            .map(|&cell| *root::in_query(query, query.adopt(cell).unwrap()))
            .sum()
    })
    .unwrap()
}

#[inline(never)]
fn warm(db: &TestDb, cells: &[Cell]) -> usize {
    cells.iter().map(|&cell| root(db, cell)).sum()
}

/// Each round makes the query run again, and fetch the memo of every cell from inside it: this is what is counted.
#[inline(never)]
fn rerun(db: &mut TestDb, round: Round, cells: Cells, rounds: usize, in_query: bool) -> usize {
    let mut sum = 0;
    for r in 0..rounds {
        round.set_value(db).to(r + 1);
        sum += if in_query {
            nested_query(db, round, cells)
        } else {
            nested(db, round, cells)
        };
    }
    sum
}

fn main() {
    let mut args = std::env::args().skip(1);
    let in_query = args.next().is_some_and(|it| it == "query");
    let rounds: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(1);
    let count: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(ROOTS);
    let mut db = TestDb::default();
    let list: Vec<Cell> = (0..count).map(|value| Cell::new(&db, value)).collect();
    // Made once, so that every fetch that is counted is of a memo.
    let expected: usize = (0..count).map(|value| value + 1).sum();
    assert_eq!(warm(&db, &list), expected);
    let round = Round::new(&db, 0);
    let cells = Cells::new(&db, list);
    assert_eq!(
        black_box(rerun(&mut db, round, cells, rounds, in_query)),
        expected * rounds
    );
}
