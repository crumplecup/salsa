//! A value specified by a fixpoint cycle remains provisional until the cycle converges.

mod common;

use common::LogDatabase;
use expect_test::expect;

trait Needs:
    salsa::Database
    + salsa::Has<Item<'static>>
    + salsa::Has<specified>
    + salsa::Has<read_specified>
    + salsa::Has<cycle>
{
}

common::execute_validate_logger_database!(jars(Item<'static>, specified, read_specified, cycle));

impl Needs for ExecuteValidateLoggerDatabase {}

#[salsa::tracked]
struct Item<'db> {
    #[returns(copy)]
    value: (),
}

#[salsa::tracked(returns(copy), specify)]
fn specified(db: &impl Needs, item: Item<'_>) -> u32 {
    item.value(db);
    0
}

#[salsa::tracked(returns(copy))]
fn read_specified(db: &impl Needs, item: Item<'_>) -> u32 {
    specified(db, item)
}

#[salsa::tracked(returns(copy), cycle_initial = initial)]
fn cycle(db: &impl Needs) -> Option<salsa::Detached<Item<'static>, _>> {
    salsa::with_query(db, |query| {
        let item = cycle(db)
            .map(|kept| kept.to_db(db))
            .unwrap_or_else(|| Item::new(db, ()));

        specified::specify(db, item, 42);
        assert_eq!(read_specified(db, item), 42);
        Some(query.detach(query.adopt(item).unwrap()))
    })
    .unwrap()
}

fn initial<D: Needs>(
    _db: &D,
    _id: salsa::Id,
    _last_provisional_value: Option<
        &Option<salsa::Detached<Item<'static>, <D as salsa::Identity>::Is>>,
    >,
) -> Option<salsa::Detached<Item<'static>, <D as salsa::Identity>::Is>> {
    None
}

#[test]
fn specified_value_inherits_cycle_heads() {
    let db = ExecuteValidateLoggerDatabase::default();

    assert!(cycle(&db).is_some());

    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: cycle(Id(0)) })",
            "salsa_event(WillExecute { database_key: read_specified(Id(80)) })",
            "salsa_event(WillIterateCycle { database_key: cycle(Id(0)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: read_specified(Id(80)) })",
            "salsa_event(DidFinalizeCycle { database_key: cycle(Id(0)), iteration: 1 })",
        ]"#]]);
}
