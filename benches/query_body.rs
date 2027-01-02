//! What the reads inside a query cost when the handles it reads are plain ones that the query lets in (`proof`) and when they are kept with no
//! lifetime and attached (`kept`).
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
    + salsa::Has<Cells>
    + salsa::Has<nested_proof>
    + salsa::Has<root>
{
}

#[salsa::db(jars(Cell, Cells, nested_proof, nested_kept, root))]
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
struct Cells {
    #[returns(ref)]
    list: Vec<salsa::Detached<Cell, TestDb>>,
    #[returns(copy)]
    round: usize,
    /// The same cells, as handles with no lifetime: what a memo holds when its handles are not `'db`.
    #[returns(ref)]
    kept: Vec<salsa::Detached<Cell, TestDb>>,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    Ok(Cell::value_in(query.slotted(input), query) + 1)
}

/// The cells are plain handles, which the query lets in one by one. The fetch that runs it gives it the query and the key, so it is never
/// asked for the database and has no door of its own.
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn nested_proof<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cells: salsa::Branded<'db, 'b, Cells>,
) -> Result<usize, salsa::Stopped> {
    let cells = query.slotted(cells);
    let _ = Cells::round_in(cells, query);
    Cells::list_in(cells, query)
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

/// The handles kept with no lifetime: a field of a struct holds `Detached<Cell, TestDb>`, and this query is generic over its
/// database and reads it, because its trait says which database that is (`Identity<Is = TestDb>`).
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn nested_kept<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cells: salsa::Branded<'db, 'b, Cells>,
) -> Result<usize, salsa::Stopped> {
    let cells = query.slotted(cells);
    let _ = Cells::round_in(cells, query);
    Cells::kept_in(cells, query)
        .iter()
        .map(|&kept| {
            {
                let arg = query.attach::<Cell>(kept).unwrap();
                root::in_query(query, arg)
            }
            .map(|value| *value)
        })
        .sum::<Result<_, salsa::Stopped>>()
}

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

/// Each round makes the query run again, and fetch the memo of every cell from inside it: this is what is counted.
#[inline(never)]
fn rerun(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    cells: salsa::Detached<Cells, TestDb>,
    rounds: usize,
    mode: Mode,
) -> usize {
    let mut sum = 0;
    for r in 0..rounds {
        Cells::set_round(outside, cells, db).unwrap().to(r + 1);
        sum += outside
            .session(&*db, |session| {
                let cells = session.attach(cells).unwrap();
                match mode {
                    Mode::Proof => nested_proof::in_session(session, cells).unwrap(),
                    Mode::Kept => nested_kept::in_session(session, cells).unwrap(),
                }
            })
            .unwrap();
    }
    sum
}

#[derive(Clone, Copy)]
enum Mode {
    Proof,
    Kept,
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = match args.next().as_deref() {
        Some("kept") => Mode::Kept,
        _ => Mode::Proof,
    };
    let rounds: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(1);
    let count: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(ROOTS);
    let (mut db, mut outside) = TestDb::open();
    let list: Vec<salsa::Detached<Cell, TestDb>> = outside
        .session(&db, |session| {
            (0..count)
                .map(|value| {
                    let made = Cell::new_in(session, value).key();
                    session.detach(made)
                })
                .collect()
        })
        .unwrap();
    // Made once, so that every fetch that is counted is of a memo.
    let expected: usize = (0..count).map(|value| value + 1).sum();
    assert_eq!(warm(&mut outside, &db, &list), expected);
    let kept: Vec<salsa::Detached<Cell, TestDb>> = outside
        .session(&db, |session| {
            list.iter()
                .map(|&cell| {
                    let made = session.attach::<Cell>(cell).unwrap();
                    session.detach(made)
                })
                .collect()
        })
        .unwrap();
    let cells = outside
        .session(&db, |session| {
            let made = Cells::new_in(session, list, 0, kept).key();
            session.detach(made)
        })
        .unwrap();
    assert_eq!(
        black_box(rerun(&mut outside, &mut db, cells, rounds, mode)),
        expected * rounds
    );
}
