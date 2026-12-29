#![cfg(feature = "accumulator")]

use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Durability};

mod common;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = ExecuteValidateLoggerDatabase>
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
fn query_a<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> Result<(), salsa::Failed> {
    let b = *query_b::in_query(query)?;
    query_d::in_query(query, query.attach::<Interned<'static>>(b).unwrap())?;
    Ok(())
}

fn a_cycle_initial(
    _db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&Result<(), salsa::Failed>>,
) -> Result<(), salsa::Failed> {
    Ok(())
}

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
fn interned<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    value: u32,
) -> salsa::Detached<Interned<'static>, ExecuteValidateLoggerDatabase> {
    query.detach(Interned::new_in(query, value).key())
}

fn b_cycle_initial<D: Needs>(
    db: &D,
    _id: salsa::Id,
    _last_provisional_value: Option<
        &Result<salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is>, salsa::Failed>,
    >,
) -> Result<salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is>, salsa::Failed> {
    Ok(salsa::with_query(db, |query| interned(query, 0)).unwrap())
}

#[salsa::tracked(returns(copy), cycle_initial=b_cycle_initial)]
fn query_b<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
) -> Result<salsa::Detached<Interned<'static>, ExecuteValidateLoggerDatabase>, salsa::Failed> {
    query_c::in_query(query)?;
    // Keep this value reusable so the test still covers validation ordering.
    query.db().report_untracked_read();
    Ok(interned(query, 2))
}

#[salsa::tracked(returns(copy))]
fn query_c<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> Result<(), salsa::Failed> {
    query_a::in_query(query)?;
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn query_d<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    _i: salsa::Branded<'db, 'b, Interned<'db>>,
) -> Result<(), salsa::Failed> {
    StableInput::value_in(StableInput::get_in(query).unwrap(), query);
    Ok(())
}

#[test_log::test]
fn the_test() {
    let mut db = ExecuteValidateLoggerDatabase::default();
    salsa::with_session(&db, |session| {
        StableInput::builder(())
            .durability(Durability::HIGH)
            .new_in(session);
    })
    .unwrap();

    // We compute the result starting from query a...
    salsa::with_session(&db, |session| query_a::in_session(session).unwrap()).unwrap();

    db.clear_logs();
    db.synthetic_write(Durability::HIGH);

    // ...but we now verify query_b
    salsa::with_session(&db, |session| query_b::in_session(session).unwrap()).unwrap();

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
