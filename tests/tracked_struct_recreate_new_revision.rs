//! Test that re-creating a `tracked` struct after it was deleted in a previous
//! revision doesn't panic.
#![allow(warnings)]

use salsa::Setter;

trait Needs:
    salsa::Database + salsa::Has<MyInput> + salsa::Has<TrackedStruct<'static>> + salsa::Has<tracked_fn>
{
}

#[salsa::db(jars(MyInput, TrackedStruct<'static>, tracked_fn))]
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

#[salsa::tracked(debug)]
struct TrackedStruct<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn(
    db: &impl Needs,
    input: MyInput,
) -> Option<salsa::Detached<TrackedStruct<'static>, _>> {
    salsa::with_query(db, |query| {
        {
            if input.field(db) == 1 {
                Some(TrackedStruct::new(db, 1))
            } else {
                None
            }
        }
        .map(|made| query.detach(query.adopt(made).unwrap()))
    })
    .unwrap()
}

#[test]
fn execute() {
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 1);
    assert!(tracked_fn(&db, input).is_some());
    input.set_field(&mut db).to(0);
    assert_eq!(tracked_fn(&db, input), None);
    input.set_field(&mut db).to(1);
    assert!(tracked_fn(&db, input).is_some());
}
