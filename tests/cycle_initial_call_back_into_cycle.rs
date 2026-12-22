
trait Needs: salsa::Database + salsa::Has<initial_value> + salsa::Has<query> {}

#[salsa::db(jars(initial_value, query))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

//! Calling back into the same cycle from your cycle initial function will trigger another cycle.

#[salsa::tracked(returns(copy))]
fn initial_value(db: &impl Needs) -> u32 {
    query(db)
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query(db: &impl Needs) -> u32 {
    let val = query(db);
    if val < 5 { val + 1 } else { val }
}

fn cycle_initial(
    db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&u32>,
) -> u32 {
    initial_value(db)
}

#[test_log::test]
#[should_panic(expected = "dependency graph cycle")]
fn the_test() {
    let db = TestDb::default();

    query(&db);
}
