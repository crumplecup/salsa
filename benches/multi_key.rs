//! What a query with several keys costs in its two forms: the `db` form reads its arguments with a lookup at each read, and the `Query`
//! form is given them `Branded` (one slot lookup each, when it starts to run).
//!
//! A plain `main`: the first argument is `db` or `query`, the second the number of pairs. `run_db` and `run_query` are the functions to
//! `--toggle-collect`; each runs every pair cold, which is an interning, an execution of the body, and a memo.

use std::hint::black_box;

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<sum_db> + salsa::Has<sum_query> {}

#[salsa::db(jars(Cell, sum_db, sum_query))]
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

#[salsa::tracked(returns(copy))]
fn sum_db(db: &impl Needs, a: Cell, b: Cell) -> usize {
    a.value(db) + b.value(db) + a.value(db) + b.value(db)
}

#[salsa::tracked(returns(copy))]
fn sum_query<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    a: salsa::Branded<'db, 'b, Cell>,
    b: salsa::Branded<'db, 'b, Cell>,
) -> usize {
    let (a, b) = (query.slotted(a), query.slotted(b));
    Cell::value_in(a, query)
        + Cell::value_in(b, query)
        + Cell::value_in(a, query)
        + Cell::value_in(b, query)
}

#[inline(never)]
fn run_db(db: &impl Needs, cells: &[Cell]) -> usize {
    cells
        .windows(2)
        .map(|pair| sum_db(db, black_box(pair[0]), pair[1]))
        .sum()
}

#[inline(never)]
fn run_query(db: &impl Needs, cells: &[Cell]) -> usize {
    salsa::with_session(db, |session| {
        cells
            .windows(2)
            .map(|pair| {
                let a = session.adopt(black_box(pair[0])).unwrap();
                let b = session.adopt(pair[1]).unwrap();
                sum_query::in_session(session, a, b)
            })
            .sum()
    })
    .unwrap()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "db".into());
    let pairs: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(1024);
    let db = TestDb::default();
    let cells: Vec<Cell> = (0..=pairs).map(|i| Cell::new(&db, i)).collect();
    black_box(match mode.as_str() {
        "db" => run_db(&db, &cells),
        _ => run_query(&db, &cells),
    });
}
