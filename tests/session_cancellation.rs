//! A session says whether it was cancelled: `Ok` means no cancellation was raised while the job ran,
//! even if the job caught an unwind of its own and went on.

use std::panic::{self, AssertUnwindSafe};

use salsa::{Cancelled, Database};

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<double> {}

#[salsa::db(jars(Cell, double))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Failed> {
    Ok(Cell::value_in(query.slotted(cell), query) * 2)
}

/// A new cell, as the database holds it.
fn new_cell(db: &TestDb, value: u32) -> Cell {
    salsa::with_session(db, |session| {
        session.detach(Cell::new_in(session, value).key()).to_db(db)
    })
    .unwrap()
}

/// A database whose handle was asked to cancel, so that the next query it runs unwinds.
fn cancelled_db() -> (TestDb, Cell) {
    let db = TestDb::default();
    let cell = new_cell(&db, 4);
    db.cancellation_token().cancel();
    (db, cell)
}

#[test]
fn a_job_that_is_not_cancelled_is_ok() {
    let db = TestDb::default();
    let cell = new_cell(&db, 4);
    let got = salsa::with_session(&db, |session| {
        double::in_session(session, session.adopt(cell).unwrap()).unwrap()
    });
    assert_eq!(got.unwrap(), 8);
}

#[test]
fn a_cancellation_that_ends_the_job_is_given_back() {
    let (db, cell) = cancelled_db();
    let got = salsa::with_session(&db, |session| {
        double::in_session(session, session.adopt(cell).unwrap()).unwrap()
    });
    assert!(matches!(got, Err(Cancelled::Local)), "{got:?}");
}

#[test]
fn a_cancellation_the_job_swallowed_is_given_back_all_the_same() {
    let (db, cell) = cancelled_db();
    let got = salsa::with_session(&db, |session| {
        let key = session.adopt(cell).unwrap();
        // The job catches the unwind and goes on, as code that is careless of unwinding may.
        let swallowed = Cancelled::catch(AssertUnwindSafe(|| {
            double::in_session(session, key).unwrap()
        }));
        assert!(swallowed.is_err());
        "finished as if nothing happened"
    });
    assert!(matches!(got, Err(Cancelled::Local)), "{got:?}");
}

#[test]
fn a_cancellation_does_not_outlast_its_session() {
    let (db, cell) = cancelled_db();
    let first = salsa::with_session(&db, |session| {
        double::in_session(session, session.adopt(cell).unwrap()).unwrap()
    });
    assert!(first.is_err());

    // The cancellation ended with the session that it ended: the next one on the same thread is not cancelled.
    let cell = new_cell(&db, 5);
    let second = salsa::with_session(&db, |session| {
        double::in_session(session, session.adopt(cell).unwrap()).unwrap()
    });
    assert_eq!(second.unwrap(), 10);
}

#[test]
fn a_cancelled_session_inside_a_session_cancels_the_one_around_it() {
    let (db, cell) = cancelled_db();
    let got = salsa::with_session(&db, |_outer| {
        // The inner result is dropped, so the outer job would return normally.
        let _ = salsa::with_session(&db, |session| {
            double::in_session(session, session.adopt(cell).unwrap()).unwrap()
        });
        7
    });
    assert!(matches!(got, Err(Cancelled::Local)), "{got:?}");
}

#[test]
fn a_panic_that_is_not_a_cancellation_is_not_caught() {
    let db = TestDb::default();
    let payload = panic::catch_unwind(AssertUnwindSafe(|| {
        let _ = salsa::with_session(&db, |_session| {
            panic!("not a cancellation");
        });
    }))
    .unwrap_err();
    assert_eq!(
        payload.downcast_ref::<&str>().copied(),
        Some("not a cancellation")
    );
}
