//! A tracked function written for a `Query` is run with the proof: the fetch that runs it found the slot of its key, so the body is
//! given the query that is running and the key branded with it, and looks for neither.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Branded, Query, Setter};

trait Needs:
    salsa::Database + salsa::Has<Cell> + salsa::Has<double> + salsa::Has<many_doubles>
{
}

#[salsa::db(jars(Cell, double, many_doubles, answer))]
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

static DOUBLED: AtomicUsize = AtomicUsize::new(0);
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    cell: Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    DOUBLED.fetch_add(1, Ordering::SeqCst);
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

/// Reads `double` once, as the query that is running, and uses what it read a thousand times: it is never asked for the database.
#[salsa::tracked(returns(copy))]
fn many_doubles<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    cell: Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::SeqCst);
    let doubled = double::in_query(query, cell)?;
    Ok((0..1000).map(|_| *doubled).sum())
}

#[test]
fn a_function_written_for_a_query_is_called_as_any_is_and_is_run_with_the_proof() {
    let (mut db, mut outside) = TestDb::open();
    let cell = outside
        .session(&db, |session| {
            let made = Cell::new_in(session, 4).key();
            session.detach(made)
        })
        .unwrap();
    let many_doubles_of = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                many_doubles::in_session(session, session.attach(cell).unwrap()).unwrap()
            })
            .unwrap()
    };
    assert_eq!(many_doubles_of(&mut outside, &db), 8 * 1000);
    assert_eq!(many_doubles_of(&mut outside, &db), 8 * 1000);
    assert_eq!(RAN.load(Ordering::SeqCst), 1);

    // What it read is what it depends on.
    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(5);
    assert_eq!(many_doubles_of(&mut outside, &db), 10 * 1000);
    assert_eq!(RAN.load(Ordering::SeqCst), 2);
    assert_eq!(DOUBLED.load(Ordering::SeqCst), 2);
}

#[salsa::tracked(returns(copy))]
fn answer<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    let _ = query.running();
    Ok(42)
}

#[test]
fn a_function_written_for_a_query_may_have_no_key() {
    let (db, mut outside) = TestDb::open();
    assert_eq!(
        outside
            .session(&db, |session| answer::in_session(session).unwrap())
            .unwrap(),
        42
    );
}
