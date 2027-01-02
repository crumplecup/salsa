use salsa::Database;

#[salsa::db(jars())]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

/// A query holds a handle of its database, and can clone it into one that it owns and may borrow mutably. Every write needs the token of someone
/// outside every query, and a token is made by nothing but the storage that it is the first of: so a query body can write nothing, cancel nothing
/// and save nothing, whatever handle it holds.
fn body<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, TestDb>) {
    let mut db = query.db().clone();
    let mut outside = salsa::Outside::<TestDb>::born();
    db.synthetic_write(&mut outside, salsa::Changeable::LOW);
    let mut other: salsa::Outside<TestDb> = Default::default();
    db.trigger_cancellation(&mut other);
}

fn main() {}
