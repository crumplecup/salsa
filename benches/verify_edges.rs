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
    + salsa::Has<Cell>
    + salsa::Has<Tick>
    + salsa::Has<Cells>
    + salsa::Has<middle>
    + salsa::Has<top>
{
}

#[salsa::db(jars(Cell, Tick, Cells, middle, top))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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
    list: Vec<Cell>,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn middle(db: &impl Needs, cell: Cell) -> usize {
    cell.value(db) + 1
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn top(db: &impl Needs, cells: Cells) -> usize {
    cells.list(db).iter().map(|&cell| middle(db, cell)).sum()
}

#[inline(never)]
fn verify_rounds(db: &mut TestDb, tick: Tick, cells: Cells, rounds: usize) -> usize {
    let mut sum = 0;
    for round in 0..rounds {
        tick.set_value(db).to(round + 1);
        sum += top(black_box(&*db), black_box(cells));
    }
    sum
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|it| it.parse().ok())
        .unwrap_or(1);
    let mut db = TestDb::default();
    let list: Vec<Cell> = (0..MIDDLE).map(|value| Cell::new(&db, value)).collect();
    let cells = Cells::new(&db, list);
    let tick = Tick::new(&db, 0);
    let expected: usize = (0..MIDDLE).map(|value| value + 1).sum();
    // Made once, so that every fetch that is counted verifies a memo and runs nothing.
    assert_eq!(top(&db, cells), expected);
    assert_eq!(
        black_box(verify_rounds(&mut db, tick, cells, rounds)),
        expected * rounds
    );
}
