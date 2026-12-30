//! What a read gives is lent by whoever read it, a session or a query, and not by the database: so it cannot be kept past the
//! reader. That is what lets a value be somebody's own while it is being computed, such as a round of a cycle's.

trait Needs: salsa::Database + salsa::Has<greeting> {}

#[salsa::db(jars(greeting))]
#[derive(Default, Clone)]
struct Db {
    storage: salsa::Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for Db {}

impl Needs for Db {}

#[salsa::tracked]
fn greeting<'db, 'b>(
    _query: &salsa::Query<'db, 'b, impl Needs>,
) -> Result<String, salsa::Stopped> {
    Ok("hello".to_owned())
}

fn main() {
    let (db, mut outside) = Db::open();
    // The database outlives the session, and what the session lent does not.
    let _kept: &String =
        outside.session(&db, |session| greeting::in_session(session).unwrap()).unwrap();
}
