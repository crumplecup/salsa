use salsa::{Detached, Query};

trait Needs: salsa::Database + salsa::Identity<Is = TestDb> + salsa::Has<Value<'static>> + salsa::Has<give> {}

#[salsa::db(jars(Value<'static>, give))]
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

/// Reclaimed when nothing has read it for a revision, so its slot can be another value's.
#[salsa::interned(revisions = 1)]
struct Value<'db> {
    value: u32,
}

/// Gives back a link that says nothing of who interned the value.
#[salsa::tracked(returns(copy))]
fn give<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<Detached<Value<'static>, TestDb>, salsa::Stopped> {
    Ok({ let made = Value::new_in(query, 1).key(); query.detach(made) })
}

/// A value that is reclaimed is not opened with nothing looked at from a link that does not say which function interned it: its slot
/// may be another value's by now. The link is attached, which looks.
fn open_it<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) {
    let link = give::in_query(query).unwrap();
    let _ = query.open::<Value<'static>>(link);
}

fn main() {}
