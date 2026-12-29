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
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    query
        .db()
        .push_log(format!("final_result({:?})", input.id()));
    let tracked = *intermediate_result::in_query(query, input)?;
    let tracked = query.slotted(query.attach::<MyTracked<'static>>(tracked).unwrap());
    Ok(MyTracked::field_in(tracked, query) * 2)
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn intermediate_result<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, LoggerDatabase>, salsa::Stopped> {
    query
        .db()
        .push_log(format!("intermediate_result({:?})", input.id()));
    let field = MyInput::field_in(query.slotted(input), query);
    Ok(query.detach(MyTracked::new_in(query, field / 2).slotted().key()))
}

fn new_input(db: &LoggerDatabase, field: u32) -> MyInput {
    salsa::with_session(db, |session| {
        session
            .detach(MyInput::new_in(session, field).key())
            .to_db(db)
    })
    .unwrap()
}

fn run(db: &LoggerDatabase, input: MyInput) -> u32 {
    salsa::with_session(db, |session| {
        final_result::in_session(session, session.adopt(input).unwrap()).unwrap()
    })
    .unwrap()
}

#[test]
fn execute() {
    let mut db = LoggerDatabase::default();
    let input = new_input(&db, 22);

    assert_eq!(run(&db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "final_result(Id(0))",
            "intermediate_result(Id(0))",
        ]"#]]);

    // Intermediate result is the same, so final result does
    // not need to be recomputed:
    input.set_field(&mut db).to(23);
    assert_eq!(run(&db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "intermediate_result(Id(0))",
        ]"#]]);

    input.set_field(&mut db).to(24);
    assert_eq!(run(&db, input), 24);
    db.assert_logs(expect![[r#"
        [
            "intermediate_result(Id(0))",
            "final_result(Id(0))",
        ]"#]]);
}

/// Create and mutate a distinct input. No re-execution required.
#[test]
fn red_herring() {
    let mut db = LoggerDatabase::default();
    let input = new_input(&db, 22);

    assert_eq!(run(&db, input), 22);
    db.assert_logs(expect![[r#"
        [
            "final_result(Id(0))",
            "intermediate_result(Id(0))",
        ]"#]]);

    // Create a distinct input and mutate it.
    // This will trigger a new revision in the database
    // but shouldn't actually invalidate our existing ones.
    let input2 = new_input(&db, 44);
    input2.set_field(&mut db).to(66);

    // Re-run the query on the original input. Nothing re-executes!
    assert_eq!(run(&db, input), 22);
    db.assert_logs(expect![[r#"
        []"#]]);
}
