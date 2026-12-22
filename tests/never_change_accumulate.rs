#![cfg(feature = "accumulator")]

use expect_test::expect;
use salsa::{Accumulator, Database, Durability};
use test_log::test;

trait Needs:
    salsa::Database + salsa::Has<MyInput> + salsa::Has<Log> + salsa::Has<push_log> + salsa::Has<outer>
{
}

#[salsa::db(jars(MyInput, Log, push_log, outer))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    value: u32,
}

#[salsa::accumulator]
#[derive(Debug)]
struct Log(#[allow(dead_code)] u32);

#[salsa::tracked(returns(copy))]
fn push_log(db: &impl Needs, input: MyInput) {
    Log(input.value(db)).accumulate(db);
}

#[salsa::tracked(returns(copy))]
fn outer(db: &impl Needs, input: MyInput) {
    push_log(db, input);
}

#[test]
fn retain_dependency_edge_to_never_change_query_with_accumulated_values() {
    let mut db = TestDb::default();
    let input = MyInput::builder(10)
        .durability(Durability::NEVER_CHANGE)
        .new(&db);

    expect![[r#"
        [
            Log(
                10,
            ),
        ]
    "#]]
    .assert_debug_eq(&outer::accumulated::<Log>(&db, input));

    db.synthetic_write(Durability::LOW);

    expect![[r#"
        [
            Log(
                10,
            ),
        ]
    "#]]
    .assert_debug_eq(&outer::accumulated::<Log>(&db, input));
}
