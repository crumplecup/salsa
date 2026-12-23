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
#[derive(Eq, Hash, Debug, Clone, salsa::SalsaValue)]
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
fn the_fn(db: &impl Needs, input: MyInput) -> bool {
    let tracked = make_tracked_struct(db, input);
    read_tracked_struct(db, tracked.to_db(db))
}

#[salsa::tracked(returns(copy))]
fn make_tracked_struct(db: &impl Needs, input: MyInput) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ MyTracked::new(db, BadEq::from(input.field(db))) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn read_tracked_struct<'db>(db: &'db impl Needs, tracked: MyTracked<'db>) -> bool {
    tracked.field(db).field
}

#[test]
fn execute() {
    let mut db = ExecuteValidateLoggerDatabase::default();

    let input = MyInput::new(&db, true);
    let result = the_fn(&db, input);
    assert!(result);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: the_fn(Id(0)) })",
            "salsa_event(WillExecute { database_key: make_tracked_struct(Id(0)) })",
            "salsa_event(WillExecute { database_key: read_tracked_struct(Id(80)) })",
        ]"#]]);

    // Update the input to `false` and re-execute.
    input.set_field(&mut db).to(false);
    let result = the_fn(&db, input);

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
