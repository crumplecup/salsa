//! It is possible to omit the `cycle_fn`, only specifying `cycle_result` in which case
//! an immediate fallback value is used as the cycle handling opposed to doing a fixpoint resolution.

trait Needs:
    salsa::Database + salsa::Has<one_o_one> + salsa::Has<two_queries1> + salsa::Has<two_queries2>
{
}

#[salsa::db(jars(one_o_one, two_queries1, two_queries2))]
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
#[salsa::tracked(returns(copy), cycle_result=db_)]
fn one_o_one<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    let val = *one_o_one::in_query(query)?;
    Ok(val + 1)
}

// These callback names must not be shadowed by generated adapter parameters.
fn db_(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
) -> u32 {
    100
}

#[test_log::test]
fn simple() {
    let (db, mut outside) = TestDb::open();

    assert_eq!(
        outside
            .session(&db, |session| one_o_one::in_session(session).unwrap())
            .unwrap(),
        100
    );
}

#[salsa::tracked(returns(copy), cycle_result=id_)]
fn two_queries1<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<i32, salsa::Stopped> {
    Ok(*two_queries2::in_query(query)? + 1)
}

#[salsa::tracked(returns(copy), cycle_result=id_)]
fn two_queries2<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<i32, salsa::Stopped> {
    Ok(*two_queries1::in_query(query)?)
}

fn id_(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
) -> i32 {
    1
}

#[test]
fn two_queries() {
    let (db, mut outside) = TestDb::open();

    outside
        .session(&db, |session| {
            assert_eq!(two_queries1::in_session(session).unwrap(), 1);
            assert_eq!(two_queries2::in_session(session).unwrap(), 1);
        })
        .unwrap();
}
