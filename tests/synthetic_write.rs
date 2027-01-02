//! Test that a constant `tracked` fn (has no inputs)
//! compiles and executes successfully.
#![allow(warnings)]

mod common;

use common::{LogDatabase, Logger};
use expect_test::expect;
use salsa::{Database, Durability, Event, EventKind};

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<tracked_fn> {}

#[salsa::db(jars(MyInput, tracked_fn))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

common::execute_validate_logger_database!(jars(MyInput, tracked_fn));

impl Needs for ExecuteValidateLoggerDatabase {}

impl Needs for TestDb {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query) * 2)
}

fn run(
    outside: &mut salsa::Outside<ExecuteValidateLoggerDatabase>,
    db: &ExecuteValidateLoggerDatabase,
    input: salsa::Detached<MyInput, ExecuteValidateLoggerDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            tracked_fn::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn execute() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();

    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 22).key();
            session.detach(made)
        })
        .unwrap();
    assert_eq!(run(&mut outside, &db, input), 44);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: tracked_fn(Id(0)) })",
        ]"#]]);

    // Bumps the revision
    db.synthetic_write(&mut outside, salsa::Changeable::LOW);

    // Query should re-run
    assert_eq!(run(&mut outside, &db, input), 44);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateMemoizedValue { database_key: tracked_fn(Id(0)) })",
        ]"#]]);
}
