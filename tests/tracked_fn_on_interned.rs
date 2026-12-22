
//! Test that a `tracked` fn on a `salsa::interned`
//! compiles and executes successfully.


trait Needs: salsa::Database + salsa::Has<Name<'static>> + salsa::Has<tracked_fn> {}

#[salsa::db(jars(Name<'static>, tracked_fn))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::interned]
struct Name<'db> {
    name: String,
}

#[salsa::tracked(returns(clone))]
fn tracked_fn<'db>(db: &'db impl Needs, name: Name<'db>) -> String {
    name.name(db).clone()
}

#[test]
fn execute() {
    let db = TestDb::default();
    let name = Name::new(&db, "Salsa".to_string());

    assert_eq!(tracked_fn(&db, name), "Salsa");
}
