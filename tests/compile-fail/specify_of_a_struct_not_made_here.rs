use salsa::Database;

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked(specify)]
fn extra<'db>(_db: &'db dyn Database, _node: Node<'db>) -> u32 {
    0
}

#[salsa::tracked(returns(copy))]
fn made_elsewhere(db: &dyn Database, cell: Cell) -> Node<'_> {
    Node::new(db, *cell.value(db))
}

#[salsa::tracked]
fn specifies(db: &dyn Database, cell: Cell) {
    let node = made_elsewhere(db, cell);
    salsa::with_query(db, |query| {
        // The struct was made by another query: the query can adopt it (it is there to be read), and that is not the proof
        // that this query made it, which `specify` needs.
        let adopted = query.adopt_slot(node).unwrap();
        extra::specify_in(query, adopted, 1);
    })
    .unwrap();
}

fn main() {}
