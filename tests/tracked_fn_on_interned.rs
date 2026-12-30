//! A tracked fn on a `salsa::interned`, written for a query and called from a session.

use salsa::{Branded, Query};

trait Needs: salsa::Database + salsa::Has<Name<'static>> + salsa::Has<tracked_fn> {}

#[salsa::db(jars(Name<'static>, tracked_fn))]
#[derive(Default, Clone)]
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
#[salsa::interned]
struct Name<'db> {
    name: String,
}

#[salsa::tracked(returns(clone))]
fn tracked_fn<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    name: Branded<'db, 'b, Name<'db>>,
) -> Result<String, salsa::Stopped> {
    Ok(Name::name_in(query.slotted(name), query).clone())
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    let out = outside
        .session(&db, |session| {
            let name = Name::new_in(session, "Salsa".to_string());
            tracked_fn::in_session(session, name.key()).unwrap()
        })
        .unwrap();
    assert_eq!(out, "Salsa");
}
