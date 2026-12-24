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
fn initial_value(db: &impl Needs) -> u32 {
    salsa::with_query(db, |query| *self::query::in_query(query)).unwrap()
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    let val = *self::query::in_query(query);
    if val < 5 { val + 1 } else { val }
}

fn cycle_initial(db: &impl Needs, _id: salsa::Id, _last_provisional_value: Option<&u32>) -> u32 {
    salsa::with_query(db, |query| *initial_value::in_query(query)).unwrap()
}

#[test_log::test]
#[should_panic(expected = "dependency graph cycle")]
fn the_test() {
    let db = TestDb::default();

    salsa::with_session(&db, |session| query::in_session(session)).unwrap();
}
