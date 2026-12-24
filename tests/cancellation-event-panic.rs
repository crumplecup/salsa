use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

use salsa::{Database, Setter, Storage};

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<read> {}

impl Needs for TestDatabase {}

#[salsa::db(jars(Input, read), events(PanicOnCancel))]
struct TestDatabase {
    storage: Storage<Self>,
}

/// Panics the first time that the cancellation flag is set.
struct PanicOnCancel(AtomicBool);

impl<Db> salsa::EventSink<Db> for PanicOnCancel {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: Database,
    {
        if matches!(event.kind, salsa::EventKind::DidSetCancellationFlag)
            && !self.0.swap(true, Ordering::Relaxed)
        {
            panic!("event callback panic");
        }
    }
}

impl Default for TestDatabase {
    fn default() -> Self {
        Self {
            storage: Storage::new(PanicOnCancel(AtomicBool::new(false))),
        }
    }
}

impl Database for TestDatabase {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn read<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> u32 {
    Input::value_in(query.slotted(input), query)
}

#[test]
fn event_panic_does_not_leave_database_cancelled() {
    let mut db = TestDatabase::default();
    let input = salsa::with_session(&db, |session| {
        session
            .detach(Input::new_in(session, 1).key())
            .to_db(&db)
            .unwrap()
    })
    .unwrap();

    let result = catch_unwind(AssertUnwindSafe(|| input.set_value(&mut db).to(2)));
    assert!(result.is_err());

    let read = salsa::with_session(&db, |session| {
        read::in_session(session, session.adopt(input).unwrap())
    })
    .unwrap();
    assert_eq!(read, 1);
}
