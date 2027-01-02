//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.

use expect_test::expect;
mod common;
use common::LogDatabase;
use salsa::Setter;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = LoggerDatabase>
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<final_result>
    + salsa::Has<intermediate_result>
{
}

common::logger_database!(jars(MyInput, MyTracked<'static>, final_result, intermediate_result));

impl Needs for LoggerDatabase {}

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn final_result<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    query.db().push_log(format!(
        "final_result({:?})",
        MyInput::debug_in(query.slotted(input), query)
    ));
    let detached = *intermediate_result::in_query(query, input)?;
    let tracked = query.attach::<MyTracked<'static>>(detached).unwrap();
    Ok(MyTracked::field_in(query.slotted(tracked), query) * 2)
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn intermediate_result<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, LoggerDatabase>, salsa::Stopped> {
    let input = query.slotted(input);
    query.db().push_log(format!(
        "intermediate_result({:?})",
        MyInput::debug_in(input, query)
    ));
    let tracked = {
        let arg = MyInput::field_in(input, query) / 2;
        MyTracked::new_in(query, arg)
    };
    let _ = MyTracked::field_in(tracked.slotted(), query); // read the field of an entity we created
    Ok(query.detach(tracked.key()))
}

/// A new input, as the database holds it.
fn new_input(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    field: u32,
) -> salsa::Detached<MyInput, LoggerDatabase> {
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, field).key();
            session.detach(made)
        })
        .unwrap()
}

/// What `final_result` gives for the input.
fn result(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    input: salsa::Detached<MyInput, LoggerDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(input).unwrap();
                final_result::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

#[test]
fn one_entity() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let input = new_input(&mut outside, &db, 22);
    assert_eq!(result(&mut outside, &db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "final_result(MyInput { [salsa id]: Id(0), field: 22 })",
            "intermediate_result(MyInput { [salsa id]: Id(0), field: 22 })",
        ]"#]]);

    // Intermediate result is the same, so final result does
    // not need to be recomputed:
    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(23);
    assert_eq!(result(&mut outside, &db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "intermediate_result(MyInput { [salsa id]: Id(0), field: 23 })",
        ]"#]]);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(24);
    assert_eq!(result(&mut outside, &db, input), 24);
    db.assert_logs(expect![[r#"
        [
            "intermediate_result(MyInput { [salsa id]: Id(0), field: 24 })",
            "final_result(MyInput { [salsa id]: Id(0), field: 24 })",
        ]"#]]);
}

/// Create and mutate a distinct input. No re-execution required.
#[test]
fn red_herring() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let input = new_input(&mut outside, &db, 22);
    assert_eq!(result(&mut outside, &db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "final_result(MyInput { [salsa id]: Id(0), field: 22 })",
            "intermediate_result(MyInput { [salsa id]: Id(0), field: 22 })",
        ]"#]]);

    // Create a distinct input and mutate it.
    // This will trigger a new revision in the database
    // but shouldn't actually invalidate our existing ones.
    let input2 = new_input(&mut outside, &db, 44);
    MyInput::set_field(&mut outside, input2, &mut db)
        .unwrap()
        .to(66);

    // Re-run the query on the original input. Nothing re-executes!
    assert_eq!(result(&mut outside, &db, input), 22);
    db.assert_logs(expect![[r#"
        []"#]]);
}
