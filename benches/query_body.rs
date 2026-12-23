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
    + salsa::Identity<Is = TestDb>
    + salsa::Has<nested_kept>
    + salsa::Has<Cell>
    + salsa::Has<Round>
    + salsa::Has<Cells>
    + salsa::Has<nested>
    + salsa::Has<nested_query>
    + salsa::Has<nested_proof>
    + salsa::Has<root>
{
}

#[salsa::db(jars(
    Cell,
    Round,
    Cells,
    nested,
    nested_query,
    nested_proof,
    nested_kept,
    root
))]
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
    #[returns(copy)]
    round: usize,
    /// The same cells, as handles with no lifetime: what a memo holds when its handles are not `'db`.
    #[returns(ref)]
    kept: Vec<salsa::Detached<Cell, TestDb>>,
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

/// The same, written for the proof: the fetch that runs it gives it the query and the key, so it is never asked for the database and
/// has no door of its own.
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn nested_proof<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cells: salsa::Branded<'db, 'b, Cells>,
) -> usize {
    let cells = query.slotted(cells);
    let _ = Cells::round_in(cells, query);
    Cells::list_in(cells, query)
        .iter()
        .map(|&cell| *root::in_query(query, query.adopt(cell).unwrap()))
        .sum()
}

/// The same, with the handles kept with no lifetime: a field of a struct holds `Detached<Cell, TestDb>`, and this query is generic over its
/// database and reads it, because its trait says which database that is (`Identity<Is = TestDb>`).
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn nested_kept<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cells: salsa::Branded<'db, 'b, Cells>,
) -> usize {
    let cells = query.slotted(cells);
    let _ = Cells::round_in(cells, query);
    Cells::kept_in(cells, query)
        .iter()
        .map(|&kept| *root::in_query(query, query.attach::<Cell>(kept).unwrap()))
        .sum()
}

#[inline(never)]
fn warm(db: &TestDb, cells: &[Cell]) -> usize {
    cells.iter().map(|&cell| root(db, cell)).sum()
}

/// Each round makes the query run again, and fetch the memo of every cell from inside it: this is what is counted.
#[inline(never)]
fn rerun(db: &mut TestDb, round: Round, cells: Cells, rounds: usize, mode: Mode) -> usize {
    let mut sum = 0;
    for r in 0..rounds {
        sum += match mode {
            Mode::Plain => {
                round.set_value(db).to(r + 1);
                nested(db, round, cells)
            }
            Mode::Query => {
                round.set_value(db).to(r + 1);
                nested_query(db, round, cells)
            }
            Mode::Proof => {
                cells.set_round(db).to(r + 1);
                nested_proof(db, cells)
            }
            Mode::Kept => {
                cells.set_round(db).to(r + 1);
                nested_kept(db, cells)
            }
        };
    }
    sum
}

#[derive(Clone, Copy)]
enum Mode {
    Plain,
    Query,
    Proof,
    Kept,
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = match args.next().as_deref() {
        Some("query") => Mode::Query,
        Some("proof") => Mode::Proof,
        Some("kept") => Mode::Kept,
        _ => Mode::Plain,
    };
    let rounds: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(1);
    let count: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(ROOTS);
    let mut db = TestDb::default();
    let list: Vec<Cell> = (0..count).map(|value| Cell::new(&db, value)).collect();
    // Made once, so that every fetch that is counted is of a memo.
    let expected: usize = (0..count).map(|value| value + 1).sum();
    assert_eq!(warm(&db, &list), expected);
    let round = Round::new(&db, 0);
    let kept: Vec<salsa::Detached<Cell, TestDb>> = salsa::with_session(&db, |session| {
        list.iter()
            .map(|&cell| session.detach(session.adopt(cell).unwrap()))
            .collect()
    })
    .unwrap();
    let cells = Cells::new(&db, list, 0, kept);
    assert_eq!(
        black_box(rerun(&mut db, round, cells, rounds, mode)),
        expected * rounds
    );
}
