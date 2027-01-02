//! A session adopts a salsa struct once, and the queries run for it are the same queries.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<double>
    + salsa::Has<label>
    + salsa::Has<offset>
{
}

#[salsa::db(jars(Cell, double, label, offset))]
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

static EXECUTED: AtomicUsize = AtomicUsize::new(0);

#[salsa::input]
struct Cell {
    value: u32,
    #[returns(ref)]
    label: String,
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

#[salsa::tracked(returns(ref))]
fn label<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<String, salsa::Stopped> {
    Ok(format!(
        "cell {}",
        Cell::value_in(query.slotted(cell), query)
    ))
}

/// A cell of the database, as a handle that is kept.
fn new_cell(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
    label: &str,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value, label.to_string()).key();
            session.detach(made)
        })
        .unwrap()
}

#[test]
fn a_memo_is_shared_by_the_sessions_of_a_database() {
    let (mut db, mut outside) = TestDb::open();
    let cell = new_cell(&mut outside, &db, 10, "ten");
    EXECUTED.store(0, Ordering::SeqCst);

    // The same memo is read by every session, so the query runs once.
    for _ in 0..2 {
        outside
            .session(&db, |session| {
                let cell = session.attach(cell).unwrap();
                assert_eq!(double::in_session(session, cell).unwrap(), 20);
                assert_eq!(double::in_session(session, cell).unwrap(), 20);
                assert_eq!(label::in_session(session, cell).unwrap(), "cell 10");
            })
            .unwrap();
    }
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 1);

    // After a write the next session finds the query stale.
    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(11);
    for _ in 0..2 {
        outside
            .session(&db, |session| {
                let cell = session.attach(cell).unwrap();
                assert_eq!(double::in_session(session, cell).unwrap(), 22);
            })
            .unwrap();
    }
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 2);
}

#[test]
fn sessions_are_for_threads_that_run_a_job() {
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&mut outside, &db, 3, "three");

    std::thread::scope(|threads| {
        for _ in 0..2 {
            let db = db.clone();
            let mut outside = outside.another();
            threads.spawn(move || {
                outside
                    .session(&db, |session| {
                        let cell = session.attach(cell).unwrap();
                        assert_eq!(double::in_session(session, cell).unwrap(), 6);
                    })
                    .unwrap();
            });
        }
    });
}

#[test]
fn an_input_adopted_in_a_session_is_read_from_its_slot() {
    let (mut db, mut outside) = TestDb::open();
    let cell = new_cell(&mut outside, &db, 10, "ten");

    outside
        .session(&db, |session| {
            let slot = session.attach_slot::<Cell>(cell).unwrap();
            assert_eq!(slot.field(session, 0).0, 10);

            // The getter that is named for the field gives the field, in its return mode.
            assert_eq!(*Cell::value_in(slot, session), 10);
            assert_eq!(Cell::label_in(slot, session), "ten");

            // The same key, for the queries that take one.
            assert_eq!(double::in_session(session, slot.key()).unwrap(), 20);
        })
        .unwrap();

    // A write is seen by the next session.
    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(11);
    outside
        .session(&db, |session| {
            let slot = session.attach_slot::<Cell>(cell).unwrap();
            assert_eq!(slot.field(session, 0).0, 11);
            assert_eq!(double::in_session(session, slot.key()).unwrap(), 22);
        })
        .unwrap();
}

#[test]
fn an_input_made_in_a_session_is_of_it_and_is_not_adopted() {
    let (mut db, mut outside) = TestDb::open();

    let made = outside
        .session(&db, |session| {
            let slot = Cell::builder(7, "seven".to_string()).new_in(session);
            assert_eq!(slot.field(session, 0).0, 7);
            assert_eq!(double::in_session(session, slot.key()).unwrap(), 14);
            slot.field(session, 0).0
        })
        .unwrap();
    assert_eq!(made, 7);

    // What was made in a session is an input like any other, which is written and read.
    let cell = new_cell(&mut outside, &db, 1, "one");
    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(2);
    let value = outside
        .session(&db, |session| {
            *Cell::value_in(session.attach_slot::<Cell>(cell).unwrap(), session)
        })
        .unwrap();
    assert_eq!(value, 2);
}

#[salsa::tracked(returns(copy))]
fn offset<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
    by: u32,
) -> Result<u32, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(*Cell::value_in(query.slotted(cell), query) + by)
}

#[test]
fn a_query_of_several_arguments_is_interned_in_the_session_and_is_the_same_query() {
    let (mut db, mut outside) = TestDb::open();
    let cell = new_cell(&mut outside, &db, 10, "ten");
    EXECUTED.store(0, Ordering::SeqCst);

    // The arguments intern to the same key in every session, so the memo is the same.
    for _ in 0..2 {
        outside
            .session(&db, |session| {
                let cell = session.attach(cell).unwrap();
                assert_eq!(offset::in_session(session, cell, 1).unwrap(), 11);
                assert_eq!(offset::in_session(session, cell, 2).unwrap(), 12);
            })
            .unwrap();
    }
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 2);

    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(20);
    outside
        .session(&db, |session| {
            let cell = session.attach(cell).unwrap();
            assert_eq!(offset::in_session(session, cell, 1).unwrap(), 21);
            assert_eq!(offset::in_session(session, cell, 2).unwrap(), 22);
        })
        .unwrap();
}
