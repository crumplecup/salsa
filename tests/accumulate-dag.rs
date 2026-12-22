#![cfg(feature = "accumulator")]

mod common;

use expect_test::expect;
use salsa::{Accumulator, Database};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<Log>
    + salsa::Has<push_logs>
    + salsa::Has<push_a_logs>
    + salsa::Has<push_b_logs>
{
}

#[salsa::db(jars(MyInput, Log, push_logs, push_a_logs, push_b_logs))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    field_a: u32,
    #[returns(copy)]
    field_b: u32,
}

#[salsa::accumulator]
#[derive(Debug)]
struct Log(#[allow(dead_code)] String);

#[salsa::tracked(returns(copy))]
fn push_logs(db: &impl Needs, input: MyInput) {
    push_a_logs(db, input);
    push_b_logs(db, input);
}

#[salsa::tracked(returns(copy))]
fn push_a_logs(db: &impl Needs, input: MyInput) {
    let count = input.field_a(db);
    for i in 0..count {
        Log(format!("log_a({i} of {count})")).accumulate(db);
    }
}

#[salsa::tracked(returns(copy))]
fn push_b_logs(db: &impl Needs, input: MyInput) {
    // Note that b calls a
    push_a_logs(db, input);
    let count = input.field_b(db);
    for i in 0..count {
        Log(format!("log_b({i} of {count})")).accumulate(db);
    }
}

#[test]
fn accumulate_a_called_twice() {
    TestDb::default().attach(|db| {
        let input = MyInput::new(db, 2, 3);
        let logs = push_logs::accumulated::<Log>(db, input);
        // Check that we don't see logs from `a` appearing twice in the input.
        expect![[r#"
            [
                Log(
                    "log_a(0 of 2)",
                ),
                Log(
                    "log_a(1 of 2)",
                ),
                Log(
                    "log_b(0 of 3)",
                ),
                Log(
                    "log_b(1 of 3)",
                ),
                Log(
                    "log_b(2 of 3)",
                ),
            ]"#]]
        .assert_eq(&format!("{logs:#?}"));
    })
}
