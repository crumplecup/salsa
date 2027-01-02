//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.

mod common;
use common::LogDatabase;
use expect_test::expect;
use salsa::Setter;
use test_log::test;

trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Identity<Is = LoggerDatabase>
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
    query
        .db()
        .push_log(format!("final_result({:?})", input.id()));
    let tracked = *intermediate_result::in_query(query, input)?;
    let made = query.attach::<MyTracked<'static>>(tracked).unwrap();
    let tracked = query.slotted(made);
    Ok(MyTracked::field_in(tracked, query) * 2)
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
    query
        .db()
        .push_log(format!("intermediate_result({:?})", input.id()));
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = MyTracked::new_in(query, field / 2).slotted().key();
        query.detach(made)
    })
}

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

fn run(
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
fn execute() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input = new_input(&mut outside, &db, 22);

    assert_eq!(run(&mut outside, &db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "final_result(Id(0))",
            "intermediate_result(Id(0))",
        ]"#]]);

    // Intermediate result is the same, so final result does
    // not need to be recomputed:
    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(23);
    assert_eq!(run(&mut outside, &db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "intermediate_result(Id(0))",
        ]"#]]);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(24);
    assert_eq!(run(&mut outside, &db, input), 24);
    db.assert_logs(expect![[r#"
        [
            "intermediate_result(Id(0))",
            "final_result(Id(0))",
        ]"#]]);
}

/// Create and mutate a distinct input. No re-execution required.
#[test]
fn red_herring() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input = new_input(&mut outside, &db, 22);

    assert_eq!(run(&mut outside, &db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "final_result(Id(0))",
            "intermediate_result(Id(0))",
        ]"#]]);

    // Create a distinct input and mutate it.
    // This will trigger a new revision in the database
    // but shouldn't actually invalidate our existing ones.
    let input2 = new_input(&mut outside, &db, 44);
    MyInput::set_field(&mut outside, input2, &mut db)
        .unwrap()
        .to(66);

    // Re-run the query on the original input. Nothing re-executes!
    assert_eq!(run(&mut outside, &db, input), 22);
    db.assert_logs(expect![[r#"
        []"#]]);
}
