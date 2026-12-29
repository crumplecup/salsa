//! It's possible to call a Salsa query from within a cycle initial fn.

trait Needs: salsa::Database + salsa::Has<initial_value> + salsa::Has<query> {}

#[salsa::db(jars(initial_value, query))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::tracked(returns(copy))]
fn initial_value(_db: &impl Needs) -> Result<u32, salsa::Failed> {
    Ok(0)
}

#[salsa::tracked(returns(copy), cycle_initial= |db, _, _| Ok(salsa::with_query(db, |query| *initial_value::in_query(query).unwrap()).unwrap()))]
fn query<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> Result<u32, salsa::Failed> {
    let val = *self::query::in_query(query)?;
    Ok(if val < 5 { val + 1 } else { val })
}

#[test_log::test]
fn the_test() {
    let db = TestDb::default();

    assert_eq!(
        salsa::with_session(&db, |session| query::in_session(session).unwrap()).unwrap(),
        5
    );
}
