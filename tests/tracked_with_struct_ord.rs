//! Test that `PartialOrd` and `Ord` can be derived for tracked structs

use salsa::{Branded, Detached, Query};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<create_tracked>
{
}

#[salsa::db(jars(Input, MyTracked<'static>, create_tracked))]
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
#[derive(PartialOrd, Ord)]
struct Input {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(debug)]
#[derive(Ord, PartialOrd)]
struct MyTracked<'db> {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
fn create_tracked<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, Input>,
) -> Result<Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let made = MyTracked::new_in(query, Input::value_in(query.slotted(input), query));
    Ok(query.detach(made.key()))
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    let (input1, input2, t0, t1) = outside
        .session(&db, |session| {
            let input1 = Input::new_in(session, 20);
            let input2 = Input::new_in(session, 10);
            let t0 = create_tracked::in_session(session, input1.key()).unwrap();
            let t1 = create_tracked::in_session(session, input2.key()).unwrap();
            (
                session.detach(input1.key()),
                session.detach(input2.key()),
                t0,
                t1,
            )
        })
        .unwrap();
    let (input1, input2): (Input, Input) = (input1.to_db(&db), input2.to_db(&db));

    // Compares by ID and not by value.
    assert!(input1 <= input2);

    let (t0, t1): (MyTracked, MyTracked) = (t0.to_db(&db), t1.to_db(&db));
    assert!(t0 <= t1);
}
