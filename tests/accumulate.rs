#![cfg(feature = "accumulator")]

mod common;
use common::LogDatabase;
use expect_test::expect;
use salsa::{Accumulator, Branded, Database, Query, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<Log>
    + salsa::Has<CaptureBacktraceOnDrop>
    + salsa::Has<push_logs>
    + salsa::Has<push_a_logs>
    + salsa::Has<push_b_logs>
{
}

common::logger_database!(jars(
    MyInput,
    Log,
    CaptureBacktraceOnDrop,
    push_logs,
    push_a_logs,
    push_b_logs
));

impl Needs for LoggerDatabase {}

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
fn push_logs<'db, 'b>(query: &Query<'db, 'b, impl Needs>, input: Branded<'db, 'b, MyInput>) {
    let slot = query.slotted(input);
    let (a, b) = (
        MyInput::field_a_in(slot, query),
        MyInput::field_b_in(slot, query),
    );
    query.db().push_log(format!("push_logs(a = {a}, b = {b})"));

    // We don't invoke `push_a_logs` (or `push_b_logs`) with a value of 0.
    // This allows us to test what happens a change in inputs causes a function not to be called at all.
    if a > 0 {
        push_a_logs::in_query(query, input);
    }

    if b > 0 {
        push_b_logs::in_query(query, input);
    }
}

#[salsa::tracked(returns(copy))]
fn push_a_logs<'db, 'b>(query: &Query<'db, 'b, impl Needs>, input: Branded<'db, 'b, MyInput>) {
    let field_a = MyInput::field_a_in(query.slotted(input), query);
    query.db().push_log(format!("push_a_logs({field_a})"));

    for i in 0..field_a {
        Log(format!("log_a({i} of {field_a})")).accumulate_in(query);
    }
}

#[salsa::tracked(returns(copy))]
fn push_b_logs<'db, 'b>(query: &Query<'db, 'b, impl Needs>, input: Branded<'db, 'b, MyInput>) {
    let field_a = MyInput::field_b_in(query.slotted(input), query);
    query.db().push_log(format!("push_b_logs({field_a})"));

    for i in 0..field_a {
        Log(format!("log_b({i} of {field_a})")).accumulate_in(query);
    }
}

/// A new input, found again by what the test changes it with.
fn input(db: &LoggerDatabase, a: u32, b: u32) -> MyInput {
    salsa::with_session(db, |session| {
        session
            .detach(MyInput::new_in(session, a, b).key())
            .to_db(db)
    })
    .unwrap()
}

/// What `push_logs` accumulates, as the test prints it.
fn logs_of(db: &LoggerDatabase, input: MyInput) -> String {
    salsa::with_session(db, |session| {
        let logs = push_logs::accumulated_in::<Log, _>(session, session.adopt(input).unwrap());
        format!("{logs:#?}")
    })
    .unwrap()
}

/// What `push_a_logs` accumulates.
fn a_logs(db: &LoggerDatabase, input: MyInput) -> String {
    salsa::with_session(db, |session| {
        let logs = push_a_logs::accumulated_in::<Log, _>(session, session.adopt(input).unwrap());
        format!("{logs:#?}")
    })
    .unwrap()
}

#[test]
fn fallible_reads_work_without_persistence_or_serde() {
    let db = LoggerDatabase::default();
    let input = input(&db, 2, 1);
    salsa::with_session(&db, |session| {
        let logs = push_logs::try_accumulated_in::<Log, _>(session, session.adopt(input).unwrap())
            .unwrap();
        assert_eq!(
            logs.iter().map(|log| log.0.as_str()).collect::<Vec<_>>(),
            ["log_a(0 of 2)", "log_a(1 of 2)", "log_b(0 of 1)"]
        );
    })
    .unwrap();
}

#[test]
fn accumulate_once() {
    let db = LoggerDatabase::default();

    // Just call accumulate on a base input to see what happens.
    let input = input(&db, 2, 3);
    let logs = logs_of(&db, input);
    db.assert_logs(expect![[r#"
        [
            "push_logs(a = 2, b = 3)",
            "push_a_logs(2)",
            "push_b_logs(3)",
        ]"#]]);
    // Check that we see logs from `a` first and then logs from `b`
    // (execution order).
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
    .assert_eq(&logs);
}

#[test]
fn change_a_from_2_to_0() {
    let mut db = LoggerDatabase::default();

    // Accumulate logs for `a = 2` and `b = 3`
    let input = input(&db, 2, 3);
    let logs = logs_of(&db, input);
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
    .assert_eq(&logs);
    db.assert_logs(expect![[r#"
        [
            "push_logs(a = 2, b = 3)",
            "push_a_logs(2)",
            "push_b_logs(3)",
        ]"#]]);

    // Change to `a = 0`, which means `push_logs` does not call `push_a_logs` at all
    input.set_field_a(&mut db).to(0);
    let logs = logs_of(&db, input);
    expect![[r#"
        [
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
    .assert_eq(&logs);
    db.assert_logs(expect![[r#"
        [
            "push_logs(a = 0, b = 3)",
        ]"#]]);
}

#[test]
fn change_a_from_2_to_1() {
    let mut db = LoggerDatabase::default();

    // Accumulate logs for `a = 2` and `b = 3`
    let input = input(&db, 2, 3);
    let logs = logs_of(&db, input);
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
    .assert_eq(&logs);
    db.assert_logs(expect![[r#"
        [
            "push_logs(a = 2, b = 3)",
            "push_a_logs(2)",
            "push_b_logs(3)",
        ]"#]]);

    // Change to `a = 1`, which means `push_logs` does not call `push_a_logs` at all
    input.set_field_a(&mut db).to(1);
    let logs = logs_of(&db, input);
    expect![[r#"
        [
            Log(
                "log_a(0 of 1)",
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
    .assert_eq(&logs);
    db.assert_logs(expect![[r#"
        [
            "push_logs(a = 1, b = 3)",
            "push_a_logs(1)",
        ]"#]]);
}

#[test]
fn get_a_logs_after_changing_b() {
    let mut db = LoggerDatabase::default();

    // Invoke `push_a_logs` with `a = 2` and `b = 3` (but `b` doesn't matter)
    let input = input(&db, 2, 3);
    let logs = a_logs(&db, input);
    expect![[r#"
        [
            Log(
                "log_a(0 of 2)",
            ),
            Log(
                "log_a(1 of 2)",
            ),
        ]"#]]
    .assert_eq(&logs);
    db.assert_logs(expect![[r#"
        [
            "push_a_logs(2)",
        ]"#]]);

    // Changing `b` does not cause `push_a_logs` to re-execute
    // and we still get the same result
    input.set_field_b(&mut db).to(5);
    let logs = a_logs(&db, input);
    expect![[r#"
        [
            Log(
                "log_a(0 of 2)",
            ),
            Log(
                "log_a(1 of 2)",
            ),
        ]"#]]
    .assert_eq(&logs);
    db.assert_logs(expect!["[]"]);
}

#[test]
#[should_panic(expected = "cannot accumulate values outside of an active tracked function")]
fn rejected_accumulator_can_access_query_stack_on_drop() {
    LoggerDatabase::default().attach(|db| CaptureBacktraceOnDrop.accumulate(db));
}

#[salsa::accumulator]
struct CaptureBacktraceOnDrop;

impl Drop for CaptureBacktraceOnDrop {
    fn drop(&mut self) {
        // A backtrace names its queries through the storage, which a value dropped here has no way to reach: what is checked is that
        // the attachment, which the query stack is read through, is still there.
        salsa::with_attached_local(|_| ())
            .expect("the database should still be attached during drop");
    }
}
