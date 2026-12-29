#![cfg(feature = "accumulator")]

//! Tests that accumulated values are correctly accounted for
//! when backdating a value.

mod common;
use common::LogDatabase;
use expect_test::expect;
use salsa::{Accumulator, Branded, Query, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Has<File>
    + salsa::Has<Log>
    + salsa::Has<compile>
    + salsa::Has<parse>
{
}

common::logger_database!(jars(File, Log, compile, parse));

impl Needs for LoggerDatabase {}

#[salsa::input(debug)]
struct File {
    content: String,
}

#[salsa::accumulator]
#[derive(Debug)]
struct Log(#[allow(dead_code)] String);

#[salsa::tracked(returns(copy))]
fn compile<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, File>,
) -> Result<u32, salsa::Stopped> {
    Ok(*parse::in_query(query, input)?)
}

#[salsa::tracked(returns(copy))]
fn parse<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, File>,
) -> Result<u32, salsa::Stopped> {
    let value: Result<u32, _> = File::content_in(query.slotted(input), query).parse();

    Ok(match value {
        Ok(value) => value,
        Err(error) => {
            Log(error.to_string()).accumulate_in(query);
            0
        }
    })
}

/// A file, and what is accumulated by compiling it.
fn logs(db: &LoggerDatabase, input: File) -> String {
    salsa::with_session(db, |session| {
        let logs =
            compile::accumulated_in::<Log, _>(session, session.adopt(input).unwrap()).unwrap();
        format!("{logs:#?}")
    })
    .unwrap()
}

fn file(db: &LoggerDatabase, content: &str) -> File {
    salsa::with_session(db, |session| {
        session
            .detach(File::new_in(session, content.to_string()).key())
            .to_db(db)
    })
    .unwrap()
}

#[test]
fn backdate() {
    let mut db = LoggerDatabase::default();

    let input = file(&db, "0");
    expect![[r#"[]"#]].assert_eq(&logs(&db, input));

    input.set_content(&mut db).to("a".to_string());
    expect![[r#"
        [
            Log(
                "invalid digit found in string",
            ),
        ]"#]]
    .assert_eq(&logs(&db, input));
}

#[test]
fn backdate_no_diagnostics() {
    let mut db = LoggerDatabase::default();

    let input = file(&db, "a");
    expect![[r#"
        [
            Log(
                "invalid digit found in string",
            ),
        ]"#]]
    .assert_eq(&logs(&db, input));

    input.set_content(&mut db).to("0".to_string());
    expect![[r#"[]"#]].assert_eq(&logs(&db, input));
}
