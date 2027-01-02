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

#[salsa::tracked(debug)]
struct TrackedStruct<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<Option<salsa::Detached<TrackedStruct<'static>, TestDb>>, salsa::Stopped> {
    Ok(if MyInput::field_in(query.slotted(input), query) == 1 {
        Some({
            let made = TrackedStruct::new_in(query, 1).slotted().key();
            query.detach(made)
        })
    } else {
        None
    })
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 1).key();
            session.detach(made)
        })
        .unwrap();
    let mut run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                tracked_fn::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };

    assert!(run(&mut outside, &db).is_some());

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(0);
    assert_eq!(run(&mut outside, &db), None);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    assert!(run(&mut outside, &db).is_some());
}
