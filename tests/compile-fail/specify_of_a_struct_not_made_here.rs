trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Node<'static>> + salsa::Has<extra> + salsa::Has<made_elsewhere> + salsa::Has<specifies> {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked(specify)]
fn extra<'db>(_db: &'db impl Needs, _node: Node<'db>) -> u32 {
    0
}

#[salsa::tracked(returns(copy))]
fn made_elsewhere(db: &impl Needs, cell: Cell) -> salsa::Detached<Node<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt(Node::new(db, *cell.value(db))).unwrap())
    })
    .unwrap()
}

#[salsa::tracked]
fn specifies(db: &impl Needs, cell: Cell) {
    let node = made_elsewhere(db, cell).to_db(db);
    salsa::with_query(db, |query| {
        // The struct was made by another query: the query can adopt it (it is there to be read), and that is not the proof
        // that this query made it, which `specify` needs.
        let adopted = query.adopt_slot(node).unwrap();
        extra::specify_in(query, adopted, 1);
    })
    .unwrap();
}

fn main() {}
