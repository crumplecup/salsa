//! Test that re-creating a `tracked` struct after it was deleted in a previous
//! revision doesn't panic.
#![allow(warnings)]

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<TrackedStruct<'static>>
    + salsa::Has<tracked_fn>
{
}

#[salsa::db(jars(MyInput, TrackedStruct<'static>, tracked_fn))]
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

#[salsa::tracked(debug)]
struct TrackedStruct<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<Option<salsa::Detached<TrackedStruct<'static>, TestDb>>, salsa::Stopped> {
    Ok(if MyInput::field_in(query.slotted(input), query) == 1 {
        Some(query.detach(TrackedStruct::new_in(query, 1).slotted().key()))
    } else {
        None
    })
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let input = outside
        .session(&db, |session| {
            session.detach(MyInput::new_in(session, 1).key()).to_db(&db)
        })
        .unwrap();
    let mut run = |db: &TestDb| {
        outside
            .session(db, |session| {
                tracked_fn::in_session(session, session.adopt(input).unwrap()).unwrap()
            })
            .unwrap()
    };

    assert!(run(&db).is_some());

    MyInput::set_field(input, &mut db).to(0);
    assert_eq!(run(&db), None);

    MyInput::set_field(input, &mut db).to(1);
    assert!(run(&db).is_some());
}
