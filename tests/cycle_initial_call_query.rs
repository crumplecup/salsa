
trait Needs: salsa::Database + salsa::Has<initial_value> + salsa::Has<query> {}

#[salsa::db(jars(initial_value, query))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

//! It's possible to call a Salsa query from within a cycle initial fn.

#[salsa::tracked(returns(copy))]
fn initial_value(_db: &impl Needs) -> u32 {
    0
}

#[salsa::tracked(returns(copy), cycle_initial= |db, _, _| initial_value(db))]
fn query(db: &impl Needs) -> u32 {
    let val = query(db);
    if val < 5 { val + 1 } else { val }
}

#[test_log::test]
fn the_test() {
    let db = TestDb::default();

    assert_eq!(query(&db), 5);
}
