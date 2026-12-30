//! A tracked fn on a `salsa::input`, written for a query and called from a session.

use salsa::{Branded, Query};

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<tracked_fn> {}

#[salsa::db(jars(MyInput, tracked_fn))]
#[derive(Default, Clone)]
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
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query) * 2)
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    let doubled = outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, 22);
            tracked_fn::in_session(session, input.key()).unwrap()
        })
        .unwrap();
    assert_eq!(doubled, 44);
}
