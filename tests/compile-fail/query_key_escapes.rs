trait Needs: salsa::Database + salsa::Has<Node<'static>> + salsa::Has<leak> {}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked]
fn leak(db: &impl Needs) -> Result<(), salsa::Stopped> {
    // A key made in a query is of it, and is not given back: only data is.
    let kept = salsa::with_query(db, |query| Node::new_in(query, 1).key()).unwrap();
    let _ = kept;
Ok(())
}

fn main() {}
