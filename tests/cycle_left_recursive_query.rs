#![cfg(feature = "accumulator")]

use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Durability, Id};

mod common;

trait Needs:
    salsa::Database
    + salsa::Has<Interned<'static>>
    + salsa::Has<StableInput>
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_x>
{
}

common::execute_validate_logger_database!(
    jars(Interned<'static>, StableInput, query_a, query_b, query_x)
);

impl Needs for ExecuteValidateLoggerDatabase {}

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

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query_a(db: &impl Needs) -> salsa::Detached<Interned<'static>, _> {
    let kept = query_b(db);
    let value = kept.to_db(db).value(db);

    if value < 10 {
        interned(db, value + 1)
    } else {
        kept
    }
}

#[salsa::tracked(returns(copy))]
fn query_b(db: &impl Needs) -> salsa::Detached<Interned<'static>, _> {
    let kept = query_a(db);
    query_x(db, kept.to_db(db));
    kept
}

#[salsa::tracked(returns(copy))]
fn query_x<'db>(db: &'db impl Needs, _i: Interned<'db>) {
    StableInput::get(db).value(db);
}

fn cycle_initial<D: Needs>(
    db: &D,
    _id: Id,
    _last_provisional_value: Option<
        &salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is>,
    >,
) -> salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is> {
    // A low-durability input keeps cycle-created values reusable without forcing
    // reexecution, so the test still covers validation ordering in the next revision.
    StableInput::get(db).value(db);
    interned(db, 0)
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

#[test_log::test]
fn the_test() {
    let mut db = ExecuteValidateLoggerDatabase::default();
    let _ = StableInput::builder(())
        .durability(Durability::LOW)
        .new(&db);

    let result = query_a(&db);

    assert_eq!(result.to_db(&db).value(&db), 10);

    db.clear_logs();
    db.synthetic_write(Durability::HIGH);

    let result = query_a(&db);

    assert_eq!(result.to_db(&db).value(&db), 10);

    // What this test captures is that the interned values **must** be validated before validating their corresponding `query_x` call.
    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateInternedValue { key: Interned(Id(180)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(180)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(181)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(181)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(182)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(182)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(183)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(183)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(184)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(184)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(185)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(185)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(186)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(186)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(187)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(187)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(188)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(188)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(189)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(189)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(18a)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(18a)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_a(Id(80)) })",
        ]"#]]);
}
