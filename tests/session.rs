
//! A session adopts a salsa struct once, and the queries run for it are the same queries.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Setter};

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> + salsa::Has<label> + salsa::Has<offset> {}

#[salsa::db(jars(Cell, double, label, offset))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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
fn double(db: &impl Needs, cell: Cell) -> u32 {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    cell.value(db) * 2
}

#[salsa::tracked(returns(ref))]
fn label(db: &impl Needs, cell: Cell) -> String {
    format!("cell {}", cell.value(db))
}

#[test]
fn a_query_run_in_a_session_is_the_same_query() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 10, "ten".to_string());
    EXECUTED.store(0, Ordering::SeqCst);

    // The same memo is read through both paths, so the query runs once.
    assert_eq!(double(&db, cell), 20);
    salsa::with_session(&db as &impl Needs, |session| {
        let cell = session.adopt(cell).unwrap();
        assert_eq!(double::in_session(session, cell), 20);
        assert_eq!(double::in_session(session, cell), 20);
        assert_eq!(label::in_session(session, cell), "cell 10");
    })
    .unwrap();
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 1);

    // After a write the session finds the query stale, as a plain call does.
    cell.set_value(&mut db).to(11);
    salsa::with_session(&db as &impl Needs, |session| {
        let cell = session.adopt(cell).unwrap();
        assert_eq!(double::in_session(session, cell), 22);
    })
    .unwrap();
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 2);
    assert_eq!(double(&db, cell), 22);
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 2);
}

#[test]
fn sessions_are_for_threads_that_run_a_job() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 3, "three".to_string());
    std::thread::scope(|threads| {
        for _ in 0..2 {
            let db = db.clone();
            threads.spawn(move || {
                salsa::with_session(&db as &impl Needs, |session| {
                    let cell = session.adopt(cell).unwrap();
                    assert_eq!(double::in_session(session, cell), 6);
                })
                .unwrap();
            });
        }
    });
}

#[test]
fn an_input_adopted_in_a_session_is_read_from_its_slot() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 10, "ten".to_string());

    salsa::with_session(&db as &impl Needs, |session| {
        let slot = session.adopt_slot(cell).unwrap();
        assert_eq!(slot.field(session, 0).0, 10);
        // The getter that is named for the field gives what the plain getter gives, in its return mode.
        assert_eq!(*Cell::value_in(slot, session), *cell.value(&db));
        assert_eq!(Cell::label_in(slot, session), "ten");
        assert_eq!(Cell::label_in(slot, session), cell.label(&db));
        // The same key, for the queries that take one.
        assert_eq!(double::in_session(session, slot.key()), 20);
    })
    .unwrap();

    // A write is seen by the next session, as it is by a plain read.
    cell.set_value(&mut db).to(11);
    salsa::with_session(&db as &impl Needs, |session| {
        let slot = session.adopt_slot(cell).unwrap();
        assert_eq!(slot.field(session, 0).0, 11);
        assert_eq!(double::in_session(session, slot.key()), 22);
    })
    .unwrap();
}

#[test]
fn an_input_made_in_a_session_is_of_it_and_is_not_adopted() {
    let mut db = TestDb::default();
    let made = salsa::with_session(&db as &impl Needs, |session| {
        let slot = Cell::builder(7, "seven".to_string()).new_in(session);
        assert_eq!(slot.field(session, 0).0, 7);
        assert_eq!(double::in_session(session, slot.key()), 14);
        slot.field(session, 0).0
    })
    .unwrap();
    assert_eq!(made, 7);

    // What was made in a session is an input like any other, which is written and read.
    let cell = Cell::new(&db, 1, "one".to_string());
    cell.set_value(&mut db).to(2);
    assert_eq!(*cell.value(&db), 2);
}

#[salsa::tracked(returns(copy))]
fn offset(db: &impl Needs, cell: Cell, by: u32) -> u32 {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    cell.value(db) + by
}

#[test]
fn a_query_of_several_arguments_is_interned_in_the_session_and_is_the_same_query() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 10, "ten".to_string());
    EXECUTED.store(0, Ordering::SeqCst);

    assert_eq!(offset(&db, cell, 1), 11);
    salsa::with_session(&db as &impl Needs, |session| {
        // The arguments intern to the key the plain call made, so the memo is the same.
        assert_eq!(offset::in_session(session, cell, 1), 11);
        assert_eq!(offset::in_session(session, cell, 2), 12);
    })
    .unwrap();
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 2);

    cell.set_value(&mut db).to(20);
    salsa::with_session(&db as &impl Needs, |session| {
        assert_eq!(offset::in_session(session, cell, 1), 21);
    })
    .unwrap();
    assert_eq!(offset(&db, cell, 2), 22);
}
