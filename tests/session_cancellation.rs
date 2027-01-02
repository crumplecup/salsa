//! A session says whether it was cancelled: `Ok` means no read was cancelled while the job ran, even if the job took the
//! error and went on.

use std::panic::{self, AssertUnwindSafe};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use salsa::{Cancelled, Database, Reason};

trait Needs:
    salsa::Database + salsa::Has<Cell> + salsa::Has<double> + salsa::Has<carries_on> + salsa::Has<polls>
{
}

#[salsa::db(jars(Cell, double, carries_on, polls))]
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
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(Cell::value_in(query.slotted(cell), query) * 2)
}

/// A new cell, as the database holds it.
fn new_cell(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

/// A database whose handle was asked to cancel, so that the next query it is asked for gives no value.
fn cancelled_db() -> (
    TestDb,
    salsa::Detached<Cell, TestDb>,
    salsa::Outside<TestDb>,
) {
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&mut outside, &db, 4);
    db.cancellation_token().cancel();
    (db, cell, outside)
}

/// Held by a test that sets [`CANCEL_ONCE`], which is one for them all.
static FLAG: Mutex<()> = Mutex::new(());

/// Set for [`carries_on`] and [`polls`] to cancel their own handle, once.
static CANCEL_ONCE: AtomicBool = AtomicBool::new(false);

/// Takes the error of a cancelled read and returns a value all the same.
#[salsa::tracked(returns(copy))]
fn carries_on<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    if CANCEL_ONCE.swap(false, Ordering::SeqCst) {
        query.db().cancellation_token().cancel();
    }
    Ok(double::in_query(query, cell).map_or(0, |doubled| *doubled))
}

/// Asks whether it may go on, is told it may not, and returns a value all the same.
#[salsa::tracked(returns(copy))]
fn polls<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    if CANCEL_ONCE.swap(false, Ordering::SeqCst) {
        query.db().cancellation_token().cancel();
    }
    Ok(match query.check_cancelled() {
        Ok(()) => 1,
        Err(_) => 0,
    })
}

#[test]
fn a_job_that_is_not_cancelled_is_ok() {
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&mut outside, &db, 4);
    let got = outside.session(&db, |session| {
        double::in_session(session, session.attach(cell).unwrap()).unwrap()
    });
    assert_eq!(got.unwrap(), 8);
}

#[test]
fn a_cancellation_that_ends_the_job_is_given_back() {
    let (db, cell, mut outside) = cancelled_db();
    let got = outside.session(&db, |session| {
        double::in_session(session, session.attach(cell).unwrap())
    });
    assert!(matches!(got, Err(Cancelled::Local)), "{got:?}");
}

#[test]
fn a_read_that_is_cancelled_says_why() {
    let (db, cell, mut outside) = cancelled_db();
    let _ = outside.session(&db, |session| {
        let key = session.attach(cell).unwrap();
        let stopped = double::in_session(session, key).unwrap_err();
        let why = session.why(stopped).unwrap();
        assert!(matches!(why.reason(), Reason::Cancelled(Cancelled::Local)));
    });
}

#[test]
fn a_cancellation_the_job_swallowed_is_given_back_all_the_same() {
    let (db, cell, mut outside) = cancelled_db();
    let got = outside.session(&db, |session| {
        // The job takes the error and goes on, as code that is careless of it may.
        let _ = double::in_session(session, session.attach(cell).unwrap());
        "finished as if nothing happened"
    });
    assert!(matches!(got, Err(Cancelled::Local)), "{got:?}");
}

#[test]
fn a_query_that_carries_on_after_a_cancelled_read_publishes_nothing() {
    let _flag = FLAG.lock().unwrap();
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&mut outside, &db, 4);
    CANCEL_ONCE.store(true, Ordering::SeqCst);
    let mut ask = || {
        outside.session(&db, |session| {
            carries_on::in_session(session, session.attach(cell).unwrap())
        })
    };
    assert!(matches!(ask(), Err(Cancelled::Local)));
    assert_eq!(ask().unwrap(), Ok(8));
}

#[test]
fn a_query_that_is_told_to_stop_and_does_not_publishes_nothing() {
    let _flag = FLAG.lock().unwrap();
    let (db, mut outside) = TestDb::open();
    CANCEL_ONCE.store(true, Ordering::SeqCst);
    let mut ask = || outside.session(&db, |session| polls::in_session(session));
    assert!(matches!(ask(), Err(Cancelled::Local)));
    assert_eq!(ask().unwrap(), Ok(1));
}

#[test]
fn a_cancellation_does_not_outlast_its_session() {
    let (db, cell, mut outside) = cancelled_db();
    let first = outside.session(&db, |session| {
        double::in_session(session, session.attach(cell).unwrap())
    });
    assert!(first.is_err());

    // The cancellation ended with the session that it ended: the next one on the same thread is not cancelled.
    let cell = new_cell(&mut outside, &db, 5);
    let second = outside.session(&db, |session| {
        double::in_session(session, session.attach(cell).unwrap())
    });
    assert_eq!(second.unwrap(), Ok(10));
}

#[test]
fn a_cancelled_session_inside_a_session_cancels_the_one_around_it() {
    let (db, cell, mut outside) = cancelled_db();
    let mut inner = outside.another();
    let got = outside.session(&db, |outer| {
        // The inner result is dropped, so the outer job would return normally.
        let _ = outer.nested(&mut inner, |session| {
            double::in_session(session, session.attach(cell).unwrap())
        });
        7
    });
    assert!(matches!(got, Err(Cancelled::Local)), "{got:?}");
}

#[test]
fn a_session_opened_on_its_own_inside_a_session_is_not_the_one_around_it() {
    let (db, cell, mut outside) = cancelled_db();
    let mut inner = outside.another();
    let got = outside.session(&db, |_outer| {
        // Only `Session::nested` says that a session is inside another: this one is a root, and what it raises is its own.
        let alone = inner.session(&db, |session| {
            double::in_session(session, session.attach(cell).unwrap())
        });
        assert!(matches!(alone, Err(Cancelled::Local)), "{alone:?}");
        7
    });
    assert_eq!(got, Ok(7));
}

#[test]
fn a_panic_that_is_not_a_cancellation_is_not_caught() {
    let (db, mut outside) = TestDb::open();
    let payload = panic::catch_unwind(AssertUnwindSafe(|| {
        let _ = outside.session(&db, |_session| {
            panic!("not a cancellation");
        });
    }))
    .unwrap_err();
    assert_eq!(
        payload.downcast_ref::<&str>().copied(),
        Some("not a cancellation")
    );
}
