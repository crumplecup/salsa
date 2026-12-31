#![cfg(feature = "accumulator")]

//! Test that we don't get duplicate accumulated values

mod common;

use expect_test::expect;
use salsa::{Accumulator, Branded, Query};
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
fn push_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    {
        let arg = MyInput::new_in(query, 1).key();
        push_a_logs::in_query(query, arg)
    }?;
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_a_logs<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    Log("log a".to_string()).accumulate_in(query);
    if MyInput::n_in(query.slotted(input), query) == 1 {
        push_b_logs::in_query(query)?;
        push_b_logs::in_query(query)?;
        push_c_logs::in_query(query)?;
        push_b_logs::in_query(query)?;
    } else {
        push_b_logs::in_query(query)?;
    };
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_b_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    Log("log b".to_string()).accumulate_in(query);
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn push_c_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    Log("log c".to_string()).accumulate_in(query);
    push_d_logs(query);
    push_e_logs::in_query(query)?;
    Ok(())
}

// Note this isn't tracked
fn push_d_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) {
    Log("log d".to_string()).accumulate_in(query);
    {
        let arg = MyInput::new_in(query, 2).key();
        push_a_logs::in_query(query, arg)
    }
    .unwrap();
    push_b_logs::in_query(query).unwrap();
}

#[salsa::tracked(returns(copy))]
fn push_e_logs<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    Log("log e".to_string()).accumulate_in(query);
    Ok(())
}

#[test]
fn accumulate_no_duplicates() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let logs = push_logs::accumulated_in::<Log, _>(session).unwrap();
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
        .unwrap();
}
