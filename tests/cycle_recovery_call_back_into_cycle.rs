//! Calling back into the same cycle from your cycle recovery function _can_ work out, as long as
//! the overall cycle still converges.

mod common;
use common::ValueDatabase;

trait Needs: salsa::Database + ValueDatabase + salsa::Has<fallback_value> + salsa::Has<query> {}

common::value_database!(jars(fallback_value, query));

impl Needs for DatabaseWithValue {}

#[salsa::tracked(returns(copy))]
fn fallback_value<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
) -> Result<u32, salsa::Failed> {
    Ok(*self::query::in_query(query)? + query.db().get_value())
}

#[salsa::tracked(returns(copy), cycle_fn=cycle_fn, cycle_initial=cycle_initial)]
fn query<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> Result<u32, salsa::Failed> {
    let val = *self::query::in_query(query)?;
    Ok(if val < 5 { val + 1 } else { val })
}

fn cycle_initial(
    _db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&Result<u32, salsa::Failed>>,
) -> Result<u32, salsa::Failed> {
    Ok(0)
}

fn cycle_fn(
    db: &impl Needs,
    _cycle: &salsa::Cycle,
    last_provisional_value: &Result<u32, salsa::Failed>,
    value: Result<u32, salsa::Failed>,
) -> Result<u32, salsa::Failed> {
    if &value == last_provisional_value {
        value
    } else {
        Ok(salsa::with_query(db, |query| *fallback_value::in_query(query).unwrap()).unwrap())
    }
}

#[test]
fn converges() {
    let db = DatabaseWithValue::new(10);

    assert_eq!(
        salsa::with_session(&db, |session| query::in_session(session).unwrap()).unwrap(),
        10
    );
}

#[test]
fn diverges() {
    let db = DatabaseWithValue::new(3);

    salsa::with_session(&db, |session| query::in_session(session).unwrap()).unwrap();
}
