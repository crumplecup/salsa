#![cfg(feature = "accumulator")]

//! Test that we don't get duplicate accumulated values

mod common;

use expect_test::expect;
use salsa::{Accumulator, Database};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Has<Log>
    + salsa::Has<MyInput>
    + salsa::Has<push_logs>
    + salsa::Has<push_a_logs>
    + salsa::Has<push_b_logs>
    + salsa::Has<push_c_logs>
    + salsa::Has<push_e_logs>
{
}

#[salsa::db(jars(
    Log,
    MyInput,
    push_logs,
    push_a_logs,
    push_b_logs,
    push_c_logs,
    push_e_logs
))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

// A(1) {
//   B
//   B
//   C {
//     D {
//       A(2) {
//         B
//       }
//       B
//     }
//     E
//   }
//   B
// }

#[salsa::accumulator]
#[derive(Debug)]
struct Log(#[allow(dead_code)] String);

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    n: u32,
}

#[salsa::tracked(returns(copy))]
fn push_logs(db: &impl Needs) {
    push_a_logs(db, MyInput::new(db, 1));
}

#[salsa::tracked(returns(copy))]
fn push_a_logs(db: &impl Needs, input: MyInput) {
    Log("log a".to_string()).accumulate(db);
    if input.n(db) == 1 {
        push_b_logs(db);
        push_b_logs(db);
        push_c_logs(db);
        push_b_logs(db);
    } else {
        push_b_logs(db);
    }
}

#[salsa::tracked(returns(copy))]
fn push_b_logs(db: &impl Needs) {
    Log("log b".to_string()).accumulate(db);
}

#[salsa::tracked(returns(copy))]
fn push_c_logs(db: &impl Needs) {
    Log("log c".to_string()).accumulate(db);
    push_d_logs(db);
    push_e_logs(db);
}

// Note this isn't tracked
fn push_d_logs(db: &impl Needs) {
    Log("log d".to_string()).accumulate(db);
    push_a_logs(db, MyInput::new(db, 2));
    push_b_logs(db);
}

#[salsa::tracked(returns(copy))]
fn push_e_logs(db: &impl Needs) {
    Log("log e".to_string()).accumulate(db);
}

#[test]
fn accumulate_no_duplicates() {
    TestDb::default().attach(|db| {
        let logs = push_logs::accumulated::<Log>(db);
        // Test that there aren't duplicate B logs.
        // Note that log A appears twice, because they both come
        // from different inputs.
        expect![[r#"
            [
                Log(
                    "log a",
                ),
                Log(
                    "log b",
                ),
                Log(
                    "log c",
                ),
                Log(
                    "log d",
                ),
                Log(
                    "log a",
                ),
                Log(
                    "log e",
                ),
            ]"#]]
        .assert_eq(&format!("{logs:#?}"));
    })
}
