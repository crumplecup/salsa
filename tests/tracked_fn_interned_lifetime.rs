
trait Needs: salsa::Database + salsa::Has<Interned<'static>> + salsa::Has<foo> {}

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
fn foo<'a>(_db: &'a impl Needs, _: Interned<'_>, _: Interned<'a>) {}

#[test]
fn the_test() {
    let db = TestDb::default();
    let i = Interned::new(&db, 123);
    foo(&db, i, i);
}
