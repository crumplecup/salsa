//! Test a field whose `PartialEq` impl is always true.
//! This can result in us getting different results than
//! if we were to execute from scratch.

use expect_test::expect;
use salsa::Setter;
mod common;
use common::LogDatabase;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = ExecuteValidateLoggerDatabase>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<the_fn>
    + salsa::Has<make_tracked_struct>
    + salsa::Has<read_tracked_struct>
{
}

common::execute_validate_logger_database!(
    jars(MyInput, MyTracked<'static>, the_fn, make_tracked_struct, read_tracked_struct)
);

impl Needs for ExecuteValidateLoggerDatabase {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: bool,
}

#[allow(clippy::derived_hash_with_manual_eq)]
#[derive(Eq, Hash, Debug, Clone)]
struct BadEq {
    field: bool,
}

impl PartialEq for BadEq {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl From<bool> for BadEq {
    fn from(value: bool) -> Self {
        Self { field: value }
    }
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[tracked]
    field: BadEq,
}

#[salsa::tracked(returns(copy))]
fn the_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<bool, salsa::Stopped> {
    let tracked = *make_tracked_struct::in_query(query, input)?;
    let tracked = query.attach::<MyTracked<'static>>(tracked).unwrap();
    Ok(*read_tracked_struct::in_query(query, tracked)?)
}

#[salsa::tracked(returns(copy))]
fn make_tracked_struct<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, ExecuteValidateLoggerDatabase>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = MyTracked::new_in(query, BadEq::from(field)).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn read_tracked_struct<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<bool, salsa::Stopped> {
    Ok(MyTracked::field_in(query.slotted(tracked), query).field)
}

#[test]
fn execute() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();

    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, true).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &ExecuteValidateLoggerDatabase| {
        outside
            .session(db, |session| {
                the_fn::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };

    let result = run(&mut outside, &db);
    assert!(result);
    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: the_fn(Id(0)) })",
            "salsa_event(WillExecute { database_key: make_tracked_struct(Id(0)) })",
            "salsa_event(WillExecute { database_key: read_tracked_struct(Id(80)) })",
        ]"#]]);

    // Update the input to `false` and re-execute.
    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(false);
    let result = run(&mut outside, &db);

    // If the `Eq` impl were working properly, we would
    // now return `false`. But because the `Eq` is considered
    // equal we re-use memoized results and so we get true.
    assert!(result);
    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: make_tracked_struct(Id(0)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: read_tracked_struct(Id(80)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: the_fn(Id(0)) })",
        ]"#]]);
}
