#[salsa::db(jars())]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

/// A query is given its database and no token, and a token is made by nothing but the storage that it is the first of: so a query has
/// nothing to open a session with, whatever handle of the database it holds.
fn body<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, TestDb>) {
    let mut outside = salsa::Outside::<TestDb>::born();
    let _ = outside.session(query.db(), |_| ());
    let mut other: salsa::Outside<TestDb> = Default::default();
    let _ = other.session(query.db(), |_| ());
}

fn main() {}
