//! Calling back into the same cycle from your cycle initial function will trigger another cycle.

trait Needs: salsa::Database + salsa::Has<initial_value> + salsa::Has<query> {}

#[salsa::db(jars(initial_value, query))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::tracked(returns(copy))]
fn initial_value(db: &impl Needs) -> Result<u32, salsa::Failed> {
    salsa::with_query(db, |query| self::query::in_query(query).map(|value| *value)).unwrap()
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> Result<u32, salsa::Failed> {
    let val = *self::query::in_query(query)?;
    Ok(if val < 5 { val + 1 } else { val })
}

fn cycle_initial(
    db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&Result<u32, salsa::Failed>>,
) -> Result<u32, salsa::Failed> {
    salsa::with_query(db, |query| {
        initial_value::in_query(query).map(|value| *value)
    })
    .unwrap()
}

#[test_log::test]
#[should_panic(expected = "dependency graph cycle")]
fn the_test() {
    let db = TestDb::default();

    salsa::with_session(&db, |session| query::in_session(session).unwrap()).unwrap();
}
