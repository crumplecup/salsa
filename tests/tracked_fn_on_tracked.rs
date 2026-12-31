//! A `tracked` fn that makes a tracked struct, and one that reads it, in a session.

use salsa::{Branded, Detached, Query};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<tracked_fn>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_fn))]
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

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let made = {
        let arg = MyInput::field_in(query.slotted(input), query) * 2;
        MyTracked::new_in(query, arg)
    };
    Ok(query.detach(made.key()))
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    let made = outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, 22);
            tracked_fn::in_session(session, input.key()).unwrap()
        })
        .unwrap();
    outside
        .session(&db, |session| {
            let made = session.attach::<MyTracked<'_>>(made).unwrap();
            let node = session.slotted(made);
            assert_eq!(MyTracked::field_in(node, session), 44);
        })
        .unwrap();
}
