//! It's possible to call a Salsa query from within a cycle recovery fn.

trait Needs: salsa::Database + salsa::Has<fallback_value> + salsa::Has<query> {}

#[salsa::db(jars(fallback_value, query))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::tracked(returns(copy))]
fn fallback_value(_db: &impl Needs) -> Result<u32, salsa::Stopped> {
    Ok(10)
}

#[salsa::tracked(returns(copy), cycle_fn = |query, _, _, _| *fallback_value::in_query(query).unwrap(), cycle_initial = |_, _, _| 0)]
fn query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    let val = *self::query::in_query(query)?;
    Ok(if val < 5 { val + 1 } else { val })
}

#[test_log::test]
fn the_test() {
    let (db, mut outside) = TestDb::open();

    assert_eq!(
        outside
            .session(&db, |session| query::in_session(session).unwrap())
            .unwrap(),
        10
    );
}
