#![cfg(feature = "accumulator")]

use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Durability};

mod common;

trait Needs:
    salsa::Database
    + salsa::Has<Interned<'static>>
    + salsa::Has<StableInput>
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
{
}

common::execute_validate_logger_database!(
    jars(Interned<'static>, StableInput, query_a, query_b, query_c, query_d)
);

impl Needs for ExecuteValidateLoggerDatabase {}

#[salsa::tracked(returns(copy), cycle_initial=a_cycle_initial)]
fn query_a(db: &impl Needs) {
    let b = query_b(db);
    query_d(db, b.to_db(db));
}

fn a_cycle_initial(_db: &impl Needs, _id: salsa::Id, _last_provisional_value: Option<&()>) {}

#[salsa::interned]
struct Interned {
    #[returns(copy)]
    value: u32,
}

#[salsa::input(singleton)]
struct StableInput {
    #[returns(copy)]
    value: (),
}

/// A new interned value, kept lifetime-free.
fn interned<D: Needs>(
    db: &D,
    value: u32,
) -> salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt(Interned::new(db, value)).unwrap())
    })
    .unwrap()
}

fn b_cycle_initial<D: Needs>(
    db: &D,
    _id: salsa::Id,
    _last_provisional_value: Option<
        &salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is>,
    >,
) -> salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is> {
    interned(db, 0)
}

#[salsa::tracked(returns(copy), cycle_initial=b_cycle_initial)]
fn query_b(db: &impl Needs) -> salsa::Detached<Interned<'static>, _> {
    query_c(db);
    // Keep this value reusable so the test still covers validation ordering.
    db.report_untracked_read();
    interned(db, 2)
}

#[salsa::tracked(returns(copy))]
fn query_c(db: &impl Needs) {
    query_a(db);
}

#[salsa::tracked(returns(copy))]
fn query_d<'db>(db: &'db impl Needs, _i: Interned<'db>) {
    StableInput::get(db).value(db);
}

#[test_log::test]
fn the_test() {
    let mut db = ExecuteValidateLoggerDatabase::default();
    let _ = StableInput::builder(())
        .durability(Durability::HIGH)
        .new(&db);

    // We compute the result starting from query a...
    query_a(&db);

    db.clear_logs();
    db.synthetic_write(Durability::HIGH);

    // ...but we now verify query_b
    query_b(&db);

    // What this test captures is that `Interned(Id(c00))` must be verified **before** `query_d(Id(c00))`
    // as we would when starting from `query_a`
    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateInternedValue { key: query_b::interned_arguments(Id(100)), revision: R2 })",
            "salsa_event(WillExecute { database_key: query_b(Id(100)) })",
            "salsa_event(DidValidateInternedValue { key: query_c::interned_arguments(Id(180)), revision: R2 })",
            "salsa_event(WillExecute { database_key: query_c(Id(180)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(200)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_d(Id(200)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_a(Id(80)) })",
        ]"#]]);
}
