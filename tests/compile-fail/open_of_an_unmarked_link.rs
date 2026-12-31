use salsa::{Detached, Query};

trait Needs: salsa::Database + salsa::Identity<Is = TestDb> + salsa::Has<Child<'static>> + salsa::Has<give> {}

#[salsa::db(jars(Child<'static>, give))]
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

#[salsa::tracked]
struct Child<'db> {
    value: u32,
}

/// Gives back a link that says nothing of who made the child.
#[salsa::tracked(returns(copy))]
fn give<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
) -> Result<Detached<Child<'static>, TestDb>, salsa::Stopped> {
    Ok({ let made = Child::new_in(query, 1).key(); query.detach(made) })
}

/// A tracked struct is deleted when the query that made it stops making it, so a link that does not say which function made it is not
/// opened with nothing looked at: it is attached.
fn open_it<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) {
    let link = give::in_query(query).unwrap();
    let _ = query.open::<Child<'static>>(link);
}

fn main() {}
