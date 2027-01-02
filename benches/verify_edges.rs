//! What verifying the edge from a query to a query costs, and nothing else.
//!
//! `top` read `MIDDLE` queries. Each round an input that none of them read is set (a new revision), and `top` is fetched: its
//! memo is verified, which asks each of the `MIDDLE` queries whether it changed (`maybe_changed_after` of the ingredient of
//! `middle`), and none did, so nothing runs again. A plain `main`, so that callgrind sees only `verify_rounds`; the difference
//! between two numbers of `ROUNDS` (the first argument, default 1), divided by the rounds and by `MIDDLE`, is the cost of one
//! edge, plus the one revision's `set_value` and the fetch of `top`, which are the same for every edge and count as
//! `1 / MIDDLE` of an edge each.

use std::hint::black_box;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Tick>
    + salsa::Has<Cells>
    + salsa::Has<middle>
    + salsa::Has<top>
{
}

#[salsa::db(jars(Cell, Tick, Cells, middle, top))]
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

const MIDDLE: usize = 256;

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct Tick {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct Cells {
    #[returns(ref)]
    list: Vec<salsa::Detached<Cell, TestDb>>,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn middle<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    Ok(Cell::value_in(query.slotted(cell), query) + 1)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn top<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cells: salsa::Branded<'db, 'b, Cells>,
) -> Result<usize, salsa::Stopped> {
    Cells::list_in(query.slotted(cells), query)
        .iter()
        .map(|&cell| {
            {
                let arg = query.attach(cell).unwrap();
                middle::in_query(query, arg)
            }
            .map(|value| *value)
        })
        .sum::<Result<_, salsa::Stopped>>()
}

#[inline(never)]
fn verify_rounds(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    tick: salsa::Detached<Tick, TestDb>,
    cells: salsa::Detached<Cells, TestDb>,
    rounds: usize,
) -> usize {
    let mut sum = 0;
    for round in 0..rounds {
        Tick::set_value(outside, tick, db).unwrap().to(round + 1);
        sum += outside
            .session(black_box(&*db), |session| {
                {
                    let arg = session.attach(black_box(cells)).unwrap();
                    top::in_session(session, arg)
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
    let (cells, tick) = outside
        .session(&db, |session| {
            let list = (0..MIDDLE)
                .map(|value| {
                    let made = Cell::new_in(session, value).key();
                    session.detach(made)
                })
                .collect();
            let made = Cells::new_in(session, list).key();
            let cells = session.detach(made);
            let made = Tick::new_in(session, 0).key();
            let tick = session.detach(made);
            (cells, tick)
        })
        .unwrap();
    let expected: usize = (0..MIDDLE).map(|value| value + 1).sum();
    // Made once, so that every fetch that is counted verifies a memo and runs nothing.
    assert_eq!(
        outside
            .session(&db, |session| {
                let arg = session.attach(cells).unwrap();
                top::in_session(session, arg)
            }
            .unwrap())
            .unwrap(),
        expected
    );
    assert_eq!(
        black_box(verify_rounds(&mut outside, &mut db, tick, cells, rounds)),
        expected * rounds
    );
}
