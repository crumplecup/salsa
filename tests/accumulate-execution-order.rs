#![cfg(feature = "accumulator")]

//! Demonstrates that accumulation is done in the order
//! in which things were originally executed.

mod common;

use expect_test::expect;
use salsa::{Accumulator, Query};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Has<Log>
    + salsa::Has<push_logs>
    + salsa::Has<push_a_logs>
    + salsa::Has<push_b_logs>
    + salsa::Has<push_c_logs>
    + salsa::Has<push_d_logs>
{
}

#[salsa::db(jars(Log, push_logs, push_a_logs, push_b_logs, push_c_logs, push_d_logs))]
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

#[salsa::accumulator]
#[derive(Debug)]
struct Log(#[allow(dead_code)] String);

#[salsa::tracked(returns(copy))]
fn push_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    push_a_logs::in_query(query)?;
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_a_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    Log("log a".to_string()).accumulate_in(query);
    push_b_logs::in_query(query)?;
    push_c_logs::in_query(query)?;
    push_d_logs::in_query(query)?;
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_b_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    Log("log b".to_string()).accumulate_in(query);
    push_d_logs::in_query(query)?;
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_c_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    Log("log c".to_string()).accumulate_in(query);
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_d_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    Log("log d".to_string()).accumulate_in(query);
    Ok(())
}

#[test]
fn accumulate_execution_order() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let logs = push_logs::accumulated_in::<Log, _>(session).unwrap();
            // Check that we get logs in execution order
            expect![[r#"
            [
                Log(
                    "log a",
                ),
                Log(
                    "log b",
                ),
                Log(
                    "log d",
                ),
                Log(
                    "log c",
                ),
            ]"#]]
            .assert_eq(&format!("{logs:#?}"));
        })
        .unwrap();
}
