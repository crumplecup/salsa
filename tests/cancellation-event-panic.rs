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
fn read(db: &impl Needs, input: Input) -> u32 {
    input.value(db)
}

#[test]
fn event_panic_does_not_leave_database_cancelled() {
    let mut db = TestDatabase::default();
    let input = Input::new(&db, 1);

    let result = catch_unwind(AssertUnwindSafe(|| input.set_value(&mut db).to(2)));
    assert!(result.is_err());

    assert_eq!(read(&db, input), 1);
}
