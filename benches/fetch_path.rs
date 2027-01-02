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
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Round>
    + salsa::Has<Cells>
    + salsa::Has<nested>
    + salsa::Has<root>
{
}

#[salsa::db(jars(Cell, Round, Cells, nested, root))]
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
fn nested<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    round: salsa::Branded<'db, 'b, Round>,
    cells: salsa::Branded<'db, 'b, Cells>,
) -> Result<usize, salsa::Stopped> {
    let _ = Round::value_in(query.slotted(round), query);
    Cells::list_in(query.slotted(cells), query)
        .iter()
        .map(|&cell| {
            {
                let arg = query.attach(cell).unwrap();
                root::in_query(query, arg)
            }
            .map(|value| *value)
        })
        .sum::<Result<_, salsa::Stopped>>()
}

#[salsa::input]
struct Cells {
    #[returns(ref)]
    list: Vec<salsa::Detached<Cell, TestDb>>,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    Ok(Cell::value_in(query.slotted(input), query) + 1)
}

/// The cell that holds `value`, as the plain handle that the benchmark keeps.
fn new_cell(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: usize,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

/// Makes the memos; kept out of `fetch_cached`, which is what is counted.
#[inline(never)]
fn warm(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    cells: &[salsa::Detached<Cell, TestDb>],
) -> usize {
    outside
        .session(db, |session| {
            cells
                .iter()
                .map(|&cell| {
                    {
                        let arg = session.attach(cell).unwrap();
                        root::in_session(session, arg)
                    }
                    .unwrap()
                })
                .sum()
        })
        .unwrap()
}

#[inline(never)]
fn fetch_cached(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    cells: &[salsa::Detached<Cell, TestDb>],
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        sum += outside
            .session(black_box(db), |session| {
                let mut sum = 0;
                for &cell in cells {
                    sum += {
                        let arg = session.attach(black_box(cell)).unwrap();
                        root::in_session(session, arg)
                    }
                    .unwrap();
                }
                sum
            })
            .unwrap();
    }
    sum
}

/// Each round makes `nested` run again, and fetch the memo of every cell from inside it.
#[inline(never)]
fn fetch_nested(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    round: salsa::Detached<Round, TestDb>,
    cells: salsa::Detached<Cells, TestDb>,
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for r in 0..rounds {
        Round::set_value(outside, round, db).unwrap().to(r + 1);
        sum += outside
            .session(&*db, |session| {
                {
                    let arg0 = session.attach(round).unwrap();
                    let arg1 = session.attach(cells).unwrap();
                    nested::in_session(session, arg0, arg1)
                }
                .unwrap()
            })
            .unwrap();
    }
    sum
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|it| it.parse().ok())
        .unwrap_or(1);
    let (mut db, mut outside) = TestDb::open();
    let cells: Vec<salsa::Detached<Cell, TestDb>> = (0..ROOTS)
        .map(|value| new_cell(&mut outside, &db, value))
        .collect();
    let expected: usize = (0..ROOTS).map(|value| value + 1).sum();
    // Made once, so that every fetch that is counted is of a memo.
    assert_eq!(warm(&mut outside, &db, &cells), expected);
    // `NESTED=<cells>` runs the nested variant instead, with that many cells.
    if let Some(count) = std::env::var("NESTED")
        .ok()
        .and_then(|it| it.parse::<usize>().ok())
    {
        let list: Vec<salsa::Detached<Cell, TestDb>> = (0..count)
            .map(|value| new_cell(&mut outside, &db, value))
            .collect();
        warm(&mut outside, &db, &list);
        let (round, cells) = outside
            .session(&db, |session| {
                let made = Round::new_in(session, 0).key();
                let round = session.detach(made);
                let list = list
                    .iter()
                    .map(|&cell| {
                        let made = session.attach::<Cell>(cell).unwrap();
                        session.detach(made)
                    })
                    .collect();
                let made = Cells::new_in(session, list).key();
                let cells = session.detach(made);
                (round, cells)
            })
            .unwrap();
        black_box(fetch_nested(&mut outside, &mut db, round, cells, rounds));
        return;
    }
    assert_eq!(
        black_box(fetch_cached(&mut outside, &db, &cells, rounds)),
        expected * rounds
    );
}
