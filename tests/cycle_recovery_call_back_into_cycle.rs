//! Calling back into the same cycle from your cycle recovery function _can_ work out, as long as
//! the overall cycle still converges.

mod common;
use common::ValueDatabase;

trait Needs: salsa::Database + ValueDatabase + salsa::Has<fallback_value> + salsa::Has<query> {}

common::value_database!(jars(fallback_value, query));

impl Needs for DatabaseWithValue {}

#[salsa::tracked(returns(copy))]
fn fallback_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(*self::query::in_query(query)? + query.db().get_value())
}

#[salsa::tracked(returns(copy), cycle_fn=cycle_fn, cycle_initial=cycle_initial)]
fn query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    let val = *self::query::in_query(query)?;
    Ok(if val < 5 { val + 1 } else { val })
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
) -> u32 {
    0
}

fn cycle_fn(
    query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _cycle: &salsa::Cycle,
    last_provisional_value: salsa::Provisional<'_, u32>,
    value: u32,
) -> u32 {
    if &value == last_provisional_value.value() {
        value
    } else {
        *fallback_value::in_query(query).unwrap()
    }
}

#[test]
fn converges() {
    let (db, mut outside) = DatabaseWithValue::open(10);

    assert_eq!(
        outside
            .session(&db, |session| query::in_session(session).unwrap())
            .unwrap(),
        10
    );
}

#[test]
fn diverges() {
    let (db, mut outside) = DatabaseWithValue::open(3);

    outside
        .session(&db, |session| query::in_session(session).unwrap())
        .unwrap();
}
