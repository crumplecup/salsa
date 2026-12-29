//! It's possible to call a Salsa query from within a cycle recovery fn.

trait Needs: salsa::Database + salsa::Has<fallback_value> + salsa::Has<query> {}

#[salsa::db(jars(fallback_value, query))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::tracked(returns(copy))]
fn fallback_value(_db: &impl Needs) -> Result<u32, salsa::Failed> {
    Ok(10)
}

#[salsa::tracked(returns(copy), cycle_fn = |db, _, _, _| Ok(salsa::with_query(db, |query| *fallback_value::in_query(query).unwrap()).unwrap()), cycle_initial = |_, _, _| Ok(0))]
fn query<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> Result<u32, salsa::Failed> {
    let val = *self::query::in_query(query)?;
    Ok(if val < 5 { val + 1 } else { val })
}

#[test_log::test]
fn the_test() {
    let db = TestDb::default();

    assert_eq!(
        salsa::with_session(&db, |session| query::in_session(session).unwrap()).unwrap(),
        10
    );
}
