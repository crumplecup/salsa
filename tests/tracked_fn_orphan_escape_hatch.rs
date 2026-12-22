
//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.
#![allow(warnings)]

use std::marker::PhantomData;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NotSalsaValue<'a>(PhantomData<fn() -> &'a ()>);

#[salsa::tracked(returns(copy), unsafe(non_salsa_values))]
fn tracked_fn(db: &impl Needs, input: MyInput) -> NotSalsaValue<'_> {
    NotSalsaValue(PhantomData)
}

#[test]
fn execute() {
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 22);
    tracked_fn(&db, input);
}
