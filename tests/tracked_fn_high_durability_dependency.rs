//! A query that depends on a high-durability input is run again when the input is set again.

use salsa::{Branded, Durability, Query, Setter};

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<tracked_fn> {}

#[salsa::db(jars(MyInput, tracked_fn))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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

/// The entry from outside a query: the handle is admitted to the session, which says whether it is of this database.
fn run(db: &TestDb, input: MyInput) -> u32 {
    salsa::with_session(db, |session| {
        tracked_fn::in_session(session, session.adopt(input).unwrap()).unwrap()
    })
    .unwrap()
}

#[test]
fn execute() {
    let mut db = TestDb::default();
    let input_high = salsa::with_session(&db, |session| {
        session.detach(MyInput::new_in(session, 0).key())
    })
    .unwrap()
    .to_db(&db);
    input_high
        .set_field(&mut db)
        .with_durability(Durability::HIGH)
        .to(2200);
    assert_eq!(run(&db, input_high), 4400);

    // Changing the value should re-execute the query
    input_high
        .set_field(&mut db)
        .with_durability(Durability::HIGH)
        .to(2201);
    assert_eq!(run(&db, input_high), 4402);
}
