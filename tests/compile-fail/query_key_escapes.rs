use salsa::Database;

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked]
fn leak(db: &dyn Database) {
    // A key made in a query is of it, and is not given back: only data is.
    let kept = salsa::with_query(db, |query| Node::new_in(query, 1).key()).unwrap();
    let _ = kept;
}

fn main() {}
