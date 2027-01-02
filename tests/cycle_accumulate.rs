#![cfg(feature = "accumulator")]

//! Some historical tests related to accumulated values and fixpoint iteration.
//!
//! A fixpoint iteration that accumulated is refused (`Reason::Unsupported`, `Unmet::Accumulated`):
//! accumulated values require preserving the query's dependency tree in full, but fixpoint
//! iteration flattens the cycle head dependencies, breaking accumulated values. What the
//! tests expected before it was refused is in the history of this file, and is a good starting
//! point if we decide to support accumulated values in fixpoint queries.
//!
//! One test that should be added which is a case that was broken even before
//! we migrated fixpoint iteration to flatten the cycle head dependencies is
//! a case roughly like this:
//!
//! * `a` (outer most cycle head, calls `c` in every iteration)
//! * `b` (inner cycle), calls `c` only in the first iteration
//! * `c` calls `a` and `b` and creates an accumulated value in each iteration.
//!
//! The query `b` finalizes after the first iteration. The accumulated values of
//! `b` should only include the accumulated values of `c` from the **first** iteration.
//!
//! Using today's dependency traversal, this would require expressing the iteration count
//! in the dependency tree, so that the accumulator knows from which iteration
//! to aggregate the accumulated values from.

use std::collections::HashSet;

mod common;
use common::LogDatabase;
use expect_test::expect;
use salsa::{Accumulator, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = LoggerDatabase>
    + LogDatabase
    + salsa::Has<File>
    + salsa::Has<Diagnostic>
    + salsa::Has<check_file>
{
}

common::logger_database!(jars(File, Diagnostic, check_file));

impl Needs for LoggerDatabase {}

#[salsa::input(debug)]
struct File {
    name: String,
    dependencies: Vec<salsa::Detached<File, LoggerDatabase>>,
    issues: Vec<u32>,
}

#[salsa::accumulator]
#[derive(Debug)]
struct Diagnostic(#[allow(dead_code)] String);

#[salsa::tracked(returns(clone), cycle_fn = cycle_fn, cycle_initial = cycle_initial)]
fn check_file<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    file: salsa::Branded<'db, 'b, File>,
) -> Result<Vec<u32>, salsa::Stopped> {
    let file = query.slotted(file);
    let name = File::name_in(file, query);
    let issues = File::issues_in(file, query);
    query
        .db()
        .push_log(format!("check_file(name = {name}, issues = {issues:?})"));

    let mut collected_issues = HashSet::<u32>::from_iter(issues.iter().copied());

    for &dep in File::dependencies_in(file, query) {
        let issues = {
            let arg = query.attach(dep).unwrap();
            check_file::in_query(query, arg)
        }?;
        collected_issues.extend(issues.iter().copied());
    }

    let mut sorted_issues = collected_issues.iter().copied().collect::<Vec<_>>();
    sorted_issues.sort();

    for issue in &sorted_issues {
        Diagnostic(format!("file {name}: issue {issue}")).accumulate_in(query);
    }

    Ok(sorted_issues)
}

/// A new file, as a plain handle to set it with.
fn file(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    name: &str,
    dependencies: Vec<salsa::Detached<File, LoggerDatabase>>,
    issues: Vec<u32>,
) -> salsa::Detached<File, LoggerDatabase> {
    outside
        .session(db, |session| {
            let made = File::new_in(session, name.to_string(), dependencies, issues).key();
            session.detach(made)
        })
        .unwrap()
}

/// What checking `file` accumulates, as the tests print it.
fn diagnostics_of(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    file: salsa::Detached<File, LoggerDatabase>,
) -> String {
    outside
        .session(db, |session| {
            let diagnostics =
                check_file::accumulated_in::<Diagnostic, _>(session, session.attach(file).unwrap())
                    .unwrap();
            format!("{diagnostics:#?}")
        })
        .unwrap()
}

/// Asks what checking `file` accumulates, which a fixpoint iteration refuses to give.
fn diagnostics_asked(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    file: salsa::Detached<File, LoggerDatabase>,
) -> Result<String, salsa::Failed> {
    outside
        .session(db, |session| {
            check_file::accumulated_in::<Diagnostic, _>(session, session.attach(file).unwrap())
                .map(|diagnostics| format!("{diagnostics:#?}"))
                .map_err(|error| match error {
                    salsa::AccumulatorReadError::Stopped { stopped, .. } => {
                        session.why(stopped).expect("why it stopped")
                    }
                    other => panic!("{other:?}"),
                })
        })
        .unwrap()
}

/// What a fixpoint iteration that accumulated is refused for.
fn assert_refused(asked: Result<String, salsa::Failed>) {
    let failed = asked.expect_err("a fixpoint iteration does not give accumulated values");
    assert!(
        matches!(
            failed.reason(),
            salsa::Reason::Unsupported(unsupported) if unsupported.kind() == salsa::Unmet::Accumulated
        ),
        "{failed}"
    );
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, Vec<u32>>>,
    _file: File,
) -> Vec<u32> {
    vec![]
}

fn cycle_fn(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _cycle: &salsa::Cycle,
    _last_provisional_value: salsa::Provisional<'_, Vec<u32>>,
    value: Vec<u32>,
    _file: File,
) -> Vec<u32> {
    value
}

#[test]
fn accumulate_once() {
    let (db, mut outside) = LoggerDatabase::open();

    let file = file(&mut outside, &db, "fn", vec![], vec![1]);
    let diagnostics = diagnostics_of(&mut outside, &db, file);
    db.assert_logs(expect![[r#"
        [
            "check_file(name = fn, issues = [1])",
        ]"#]]);

    expect![[r#"
        [
            Diagnostic(
                "file fn: issue 1",
            ),
        ]"#]]
    .assert_eq(&diagnostics);
}

#[test]
fn accumulate_with_dep() {
    let (db, mut outside) = LoggerDatabase::open();

    let file_a = file(&mut outside, &db, "file_a", vec![], vec![1]);
    let file_b = file(&mut outside, &db, "file_b", vec![file_a], vec![2]);

    let diagnostics = diagnostics_of(&mut outside, &db, file_b);
    db.assert_logs(expect![[r#"
        [
            "check_file(name = file_b, issues = [2])",
            "check_file(name = file_a, issues = [1])",
        ]"#]]);

    expect![[r#"
        [
            Diagnostic(
                "file file_b: issue 1",
            ),
            Diagnostic(
                "file file_b: issue 2",
            ),
            Diagnostic(
                "file file_a: issue 1",
            ),
        ]"#]]
    .assert_eq(&diagnostics);
}

#[test]
fn accumulate_with_cycle() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let file_a = file(&mut outside, &db, "file_a", vec![], vec![1]);
    let file_b = file(&mut outside, &db, "file_b", vec![file_a], vec![2]);
    File::set_dependencies(&mut outside, file_a, &mut db)
        .unwrap()
        .to(vec![file_b]);

    assert_refused(diagnostics_asked(&mut outside, &db, file_b));
}

#[test]
fn accumulate_with_cycle_second_revision() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let file_a = file(&mut outside, &db, "file_a", vec![], vec![1]);
    let file_b = file(&mut outside, &db, "file_b", vec![file_a], vec![2]);
    File::set_dependencies(&mut outside, file_a, &mut db)
        .unwrap()
        .to(vec![file_b]);

    assert_refused(diagnostics_asked(&mut outside, &db, file_b));

    File::set_issues(&mut outside, file_b, &mut db)
        .unwrap()
        .to(vec![2, 3]);

    assert_refused(diagnostics_asked(&mut outside, &db, file_a));
}

#[test]
fn accumulate_add_cycle() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let file_a = file(&mut outside, &db, "file_a", vec![], vec![1]);
    let file_b = file(&mut outside, &db, "file_b", vec![file_a], vec![2]);

    let diagnostics = diagnostics_of(&mut outside, &db, file_b);
    db.assert_logs(expect![[r#"
        [
            "check_file(name = file_b, issues = [2])",
            "check_file(name = file_a, issues = [1])",
        ]"#]]);

    expect![[r#"
        [
            Diagnostic(
                "file file_b: issue 1",
            ),
            Diagnostic(
                "file file_b: issue 2",
            ),
            Diagnostic(
                "file file_a: issue 1",
            ),
        ]"#]]
    .assert_eq(&diagnostics);

    File::set_dependencies(&mut outside, file_a, &mut db)
        .unwrap()
        .to(vec![file_b]);

    assert_refused(diagnostics_asked(&mut outside, &db, file_a));
}

#[test]
fn accumulate_remove_cycle() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let file_a = file(&mut outside, &db, "file_a", vec![], vec![1]);
    let file_b = file(&mut outside, &db, "file_b", vec![file_a], vec![2]);
    File::set_dependencies(&mut outside, file_a, &mut db)
        .unwrap()
        .to(vec![file_b]);

    assert_refused(diagnostics_asked(&mut outside, &db, file_b));

    File::set_dependencies(&mut outside, file_a, &mut db)
        .unwrap()
        .to(vec![]);

    let diagnostics = diagnostics_of(&mut outside, &db, file_b);
    expect![[r#"
        [
            Diagnostic(
                "file file_b: issue 1",
            ),
            Diagnostic(
                "file file_b: issue 2",
            ),
            Diagnostic(
                "file file_a: issue 1",
            ),
        ]"#]]
    .assert_eq(&diagnostics);
}
