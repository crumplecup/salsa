//! A query that depends on a high-durability input is run again when the input is set again.

use salsa::{Branded, Durability, Query, Setter};

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<tracked_fn> {}

#[salsa::db(jars(MyInput, tracked_fn))]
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
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query) * 2)
}

/// The entry from outside a query: the handle is admitted to the session, which says whether it is of this database.
fn run(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<MyInput, TestDb>,
) -> u32 {
    outside
        .session(db, |session| {
            tracked_fn::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();
    let input_high = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 0).key();
            session.detach(made)
        })
        .unwrap();
    MyInput::set_field(&mut outside, input_high, &mut db)
        .unwrap()
        .with_durability(Durability::HIGH)
        .to(2200);
    assert_eq!(run(&mut outside, &db, input_high), 4400);

    // Changing the value should re-execute the query
    MyInput::set_field(&mut outside, input_high, &mut db)
        .unwrap()
        .with_durability(Durability::HIGH)
        .to(2201);
    assert_eq!(run(&mut outside, &db, input_high), 4402);
}
