//! Test that `specify` only works if the key is a tracked struct created in the current query.
//! compilation succeeds but execution panics
#![allow(warnings)]

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<tracked_struct_created_in_another_query>
    + salsa::Has<tracked_fn>
    + salsa::Has<tracked_fn_extra>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_struct_created_in_another_query, tracked_fn, tracked_fn_extra))]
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
fn tracked_struct_created_in_another_query<'db>(
    db: &'db impl Needs,
    input: MyInput,
) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ MyTracked::new(db, input.field(db) * 2) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db>(db: &'db impl Needs, input: MyInput) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        let t = tracked_struct_created_in_another_query(db, input);
        if input.field(db) != 0 {
            tracked_fn_extra::specify(db, t.to_db(db), 2222);
        }
        t
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), specify)]
fn tracked_fn_extra<'db>(_db: &'db impl Needs, _input: MyTracked<'db>) -> u32 {
    0
}

#[test]
#[should_panic(
    expected = "can only use `specify` on salsa structs created during the current tracked fn"
)]
fn execute_when_specified() {
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 22);
    let tracked = tracked_fn(&db, input);
}
