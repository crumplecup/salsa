use salsa::Detached;

trait Needs: salsa::Database + salsa::Has<Node<'static>> {}

#[salsa::db(jars(Node<'static>))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

fn escape(kept: Detached<Node<'static>, TestDb>) -> Node<'static> {
    let db = TestDb::default();
    // What is found again is for as long as the database is borrowed, and no longer.
    kept.to_db(&db).unwrap()
}

fn main() {}
