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
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, File>,
) -> Result<u32, salsa::Stopped> {
    Ok(*parse::in_query(query, input)?)
}

#[salsa::tracked(returns(copy))]
fn parse<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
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
fn logs(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    input: salsa::Detached<File, LoggerDatabase>,
) -> String {
    outside
        .session(db, |session| {
            let logs =
                compile::accumulated_in::<Log, _>(session, session.attach(input).unwrap()).unwrap();
            format!("{logs:#?}")
        })
        .unwrap()
}

fn file(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    content: &str,
) -> salsa::Detached<File, LoggerDatabase> {
    outside
        .session(db, |session| {
            let made = File::new_in(session, content.to_string()).key();
            session.detach(made)
        })
        .unwrap()
}

#[test]
fn backdate() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let input = file(&mut outside, &db, "0");
    expect![[r#"[]"#]].assert_eq(&logs(&mut outside, &db, input));

    File::set_content(&mut outside, input, &mut db)
        .unwrap()
        .to("a".to_string());
    expect![[r#"
        [
            Log(
                "invalid digit found in string",
            ),
        ]"#]]
    .assert_eq(&logs(&mut outside, &db, input));
}

#[test]
fn backdate_no_diagnostics() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let input = file(&mut outside, &db, "a");
    expect![[r#"
        [
            Log(
                "invalid digit found in string",
            ),
        ]"#]]
    .assert_eq(&logs(&mut outside, &db, input));

    File::set_content(&mut outside, input, &mut db)
        .unwrap()
        .to("0".to_string());
    expect![[r#"[]"#]].assert_eq(&logs(&mut outside, &db, input));
}
