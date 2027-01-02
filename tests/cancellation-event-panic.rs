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

impl TestDatabase {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = Storage::open_with(PanicOnCancel(AtomicBool::new(false)));
        (Self { storage }, outside)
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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(Input::value_in(query.slotted(input), query))
}

#[test]
fn event_panic_does_not_leave_database_cancelled() {
    let (mut db, mut outside) = TestDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 1).key();
            session.detach(made)
        })
        .unwrap();

    let result = catch_unwind(AssertUnwindSafe(|| {
        Input::set_value(&mut outside, input, &mut db)
            .unwrap()
            .to(2)
    }));
    assert!(result.is_err());

    let read = outside
        .session(&db, |session| {
            read::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap();
    assert_eq!(read, 1);
}
