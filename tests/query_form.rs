//! A tracked function written for a `Query` is run with the proof: the fetch that runs it found the slot of its key, so the body is
//! given the query that is running and the key branded with it, and looks for neither.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Branded, Query, Setter};

trait Needs:
    salsa::Database + salsa::Has<Cell> + salsa::Has<double> + salsa::Has<many_doubles>
{
}

#[salsa::db(jars(Cell, double, many_doubles, answer))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

static DOUBLED: AtomicUsize = AtomicUsize::new(0);
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &impl Needs, cell: Cell) -> u32 {
    DOUBLED.fetch_add(1, Ordering::SeqCst);
    *cell.value(db) * 2
}

/// Reads `double` once, as the query that is running, and uses what it read a thousand times: it is never asked for the database.
#[salsa::tracked(returns(copy))]
fn many_doubles<'db, 'b>(query: &Query<'db, 'b, impl Needs>, cell: Branded<'db, 'b, Cell>) -> u32 {
    RAN.fetch_add(1, Ordering::SeqCst);
    let doubled = double::in_query(query, cell);
    (0..1000).map(|_| *doubled).sum()
}

#[test]
fn a_function_written_for_a_query_is_called_as_any_is_and_is_run_with_the_proof() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 4);
    assert_eq!(many_doubles(&db, cell), 8 * 1000);
    assert_eq!(many_doubles(&db, cell), 8 * 1000);
    assert_eq!(RAN.load(Ordering::SeqCst), 1);

    // What it read is what it depends on.
    cell.set_value(&mut db).to(5);
    assert_eq!(many_doubles(&db, cell), 10 * 1000);
    assert_eq!(RAN.load(Ordering::SeqCst), 2);
    assert_eq!(DOUBLED.load(Ordering::SeqCst), 2);
}

#[salsa::tracked(returns(copy))]
fn answer<'db, 'b>(query: &Query<'db, 'b, impl Needs>) -> u32 {
    let _ = query.running();
    42
}

#[test]
fn a_function_written_for_a_query_may_have_no_key() {
    let db = TestDb::default();
    assert_eq!(answer(&db), 42);
}
