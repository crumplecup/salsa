trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Node<'static>> + salsa::Has<extra> + salsa::Has<made_elsewhere> + salsa::Identity<Is = TestDb> {}

#[salsa::db(jars(Cell, Node<'static>, extra, made_elsewhere))]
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

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked(specify)]
fn extra<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _node: salsa::Branded<'db, 'b, Node<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

#[salsa::tracked(returns(copy))]
fn made_elsewhere<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<salsa::Detached<Node<'static>, TestDb>, salsa::Stopped> {
    let weight = *Cell::value_in(query.slotted(cell), query);
    Ok({ let made = Node::new_in(query, weight).key(); query.detach(made) })
}

fn specifies<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, TestDb>, node: Node<'db>) {
    // The struct was made by another query: the query can adopt it (it is there to be read), and that is not the proof
    // that this query made it, which `specify` needs.
    let adopted = query.adopt_slot(node).unwrap();
    extra::specify_in(query, adopted, 1);
}

fn main() {}
