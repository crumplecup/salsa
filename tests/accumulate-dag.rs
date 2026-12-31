#![cfg(feature = "accumulator")]

mod common;

use expect_test::expect;
use salsa::{Accumulator, Branded, Query};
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
fn push_logs<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    push_a_logs::in_query(query, input)?;
    push_b_logs::in_query(query, input)?;
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_a_logs<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    let count = MyInput::field_a_in(query.slotted(input), query);
    for i in 0..count {
        Log(format!("log_a({i} of {count})")).accumulate_in(query);
    }
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_b_logs<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    // Note that b calls a
    push_a_logs::in_query(query, input)?;
    let count = MyInput::field_b_in(query.slotted(input), query);
    for i in 0..count {
        Log(format!("log_b({i} of {count})")).accumulate_in(query);
    }
    Ok(())
}

#[test]
fn accumulate_a_called_twice() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, 2, 3).key();
            let logs = push_logs::accumulated_in::<Log, _>(session, input).unwrap();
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
        .unwrap();
}
