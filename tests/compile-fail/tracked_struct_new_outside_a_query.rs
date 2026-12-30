//! A tracked struct is made by a query, with the proof that one is running: a session is not one.

#[salsa::db(jars(MyTracked<'static>))]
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

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

fn main() {
    let (db, mut outside) = TestDb::open();
    outside.session(&db, |session| MyTracked::new_in(session, 0)).unwrap();
}
