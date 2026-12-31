trait Needs: salsa::Database + salsa::Has<Node<'static>> + salsa::Has<leak> {}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked]
fn leak<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    // A key made in a query is of it, and is not kept past it: only data is.
    let kept: Box<dyn std::any::Any> = Box::new(Node::new_in(query, 1).key());
    let _ = kept;
    Ok(())
}

fn main() {}
