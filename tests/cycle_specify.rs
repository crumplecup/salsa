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
fn specified<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, Item<'db>>,
) -> Result<u32, salsa::Stopped> {
    Item::value_in(query.slotted(item), query);
    Ok(0)
}

#[salsa::tracked(returns(copy))]
fn read_specified<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, Item<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(*specified::in_query(query, item)?)
}

/// Makes an item and specifies it each iteration, and returns what reading it gave: the item is of the iteration that made it, so it
/// is not what the cycle converges on.
#[salsa::tracked(returns(copy), cycle_initial = initial)]
fn cycle<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<Option<u32>, salsa::Stopped> {
    let _ = cycle::in_query(query)?;
    let item = Item::new_in(query, ());
    let item = specified::specify_in(query, item, 42);
    Ok(Some(*read_specified::in_query(query, item.key())?))
}

fn initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, Option<u32>>>,
) -> Option<u32> {
    None
}

#[test]
fn specified_value_inherits_cycle_heads() {
    let (db, mut outside) = ExecuteValidateLoggerDatabase::open();

    assert!(
        outside
            .session(&db, |session| cycle::in_session(session).unwrap())
            .unwrap()
            .is_some()
    );

    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: cycle(Id(0)) })",
            "salsa_event(WillExecute { database_key: read_specified(Id(80)) })",
            "salsa_event(WillIterateCycle { database_key: cycle(Id(0)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: read_specified(Id(81)) })",
            "salsa_event(DidFinalizeCycle { database_key: cycle(Id(0)), iteration: 1 })",
        ]"#]]);
}
