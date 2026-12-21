use salsa::{Database, Detached};

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

fn escape(kept: Detached<Node<'static>>) -> Node<'static> {
    let db = salsa::DatabaseImpl::default();
    // What is found again is for as long as the database is borrowed, and no longer.
    kept.to_db(&db as &dyn Database).unwrap()
}

fn main() {}
