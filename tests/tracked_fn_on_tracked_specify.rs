//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.
#![allow(warnings)]

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<tracked_fn>
    + salsa::Has<tracked_fn_extra>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_fn, tracked_fn_extra))]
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

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db>(db: &'db impl Needs, input: MyInput) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let t = MyTracked::new(db, input.field(db) * 2);
                    if input.field(db) != 0 {
                        tracked_fn_extra::specify(db, t, 2222);
                    }
                    t
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), specify)]
fn tracked_fn_extra<'db>(_db: &'db impl Needs, _input: MyTracked<'db>) -> u32 {
    0
}

#[test]
fn execute_when_specified() {
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 22);
    let tracked = tracked_fn(&db, input);
    assert_eq!(tracked.to_db(&db).field(&db), 44);
    assert_eq!(tracked_fn_extra(&db, tracked.to_db(&db)), 2222);
}

#[test]
fn execute_when_not_specified() {
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 0);
    let tracked = tracked_fn(&db, input);
    assert_eq!(tracked.to_db(&db).field(&db), 0);
    assert_eq!(tracked_fn_extra(&db, tracked.to_db(&db)), 0);
}
