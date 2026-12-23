trait Needs:
    salsa::Database + salsa::Identity<Is = TestDb> + salsa::Has<Interned<'static>> + salsa::Has<foo>
{
}

#[salsa::db(jars(Interned<'static>, foo))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::interned]
struct Interned<'db> {
    #[returns(copy)]
    field: i32,
}

#[salsa::tracked(returns(copy))]
fn foo(
    _db: &impl Needs,
    _: salsa::Detached<Interned<'static>, TestDb>,
    _: salsa::Detached<Interned<'static>, TestDb>,
) {
}

#[test]
fn the_test() {
    let db = TestDb::default();
    let i = salsa::with_session(&db, |session| {
        session.detach(session.adopt(Interned::new(&db, 123)).unwrap())
    })
    .unwrap();
    foo(&db, i, i);
}
