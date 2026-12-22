
//! The plain door: a handle that names nothing of the type it is read as, in the database it is read in, is one failure that says so, in
//! one place. (The typed door for the same fact is `Session::adopt`, which answers with an `Err`: `tests/session*.rs`.)

use salsa::Id;
use salsa::plumbing::{AsId, FromId};

trait Needs: salsa::Database + salsa::Has<First> + salsa::Has<Second> {}

#[salsa::db(jars(First, Second))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct First {
    #[returns(copy)]
    value: u32,
}

#[salsa::input]
struct Second {
    #[returns(copy)]
    value: u32,
}

#[test]
fn a_handle_that_names_a_slot_of_another_type_is_refused_at_the_door() {
    let db = TestDb::default();
    let second = Second::new(&db, 7);
    let forged = First::from_id(second.as_id());
    let message = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| forged.value(&db)))
        .expect_err("a slot of another type is not read as this one");
    let message = message
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(
        message.contains("handle of another database"),
        "the failure says what it is: {message}"
    );
    // Nothing was read, and nothing was changed: the real handle reads what it holds.
    assert_eq!(second.value(&db), 7);
}

#[test]
fn a_handle_that_names_a_page_that_is_not_there_is_refused_at_the_door() {
    let db = TestDb::default();
    let first = First::new(&db, 1);
    let forged = First::from_id(Id::from_bits(first.as_id().as_bits() + 100_000));
    let message = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| forged.value(&db)))
        .expect_err("a page that is not there has no slot");
    let message = message
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(
        message.contains("handle of another database"),
        "the failure says what it is: {message}"
    );
    assert_eq!(first.value(&db), 1);
}
