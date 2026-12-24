use salsa::prelude::*;

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<MyTracked<'static>> + salsa::Has<tracked_fn> + salsa::Identity<Is = TestDb> {}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_fn))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct MyInput {
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    field: u32,
}

#[salsa::tracked]
fn tracked_fn<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> salsa::Detached<MyTracked<'static>, TestDb> {
    let half = MyInput::field_in(query.slotted(input), query) / 2;
    query.detach(MyTracked::new_in(query, half).key())
}

fn main() {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        session.detach(MyInput::new_in(session, 22).key()).to_db(&db).unwrap()
    })
    .unwrap();
    let tracked = salsa::with_session(&db, |session| {
        tracked_fn::in_session(session, session.adopt(input).unwrap()).to_db(&db).unwrap()
    })
    .unwrap();
    input.set_field(&mut db).to(24);
    // tracked comes from prior revision
    salsa::with_session(&db, |session| {
        MyTracked::field_in(session.slotted(session.adopt(tracked).unwrap()), session)
    })
    .unwrap();
}
