trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Node<'static>> + salsa::Has<extra> + salsa::Has<made_elsewhere> + salsa::Identity<Is = TestDb> {}

#[salsa::db(jars(Cell, Node<'static>, extra, made_elsewhere))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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
    _query: &salsa::Query<'db, 'b, impl Needs>,
    _node: salsa::Branded<'db, 'b, Node<'db>>,
) -> Result<u32, salsa::Failed> {
    Ok(0)
}

#[salsa::tracked(returns(copy))]
fn made_elsewhere<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<salsa::Detached<Node<'static>, TestDb>, salsa::Failed> {
    let weight = *Cell::value_in(query.slotted(cell), query);
    Ok(query.detach(Node::new_in(query, weight).key()))
}

fn specifies(db: &TestDb, cell: Cell) {
    let node = salsa::with_session(db, |session| {
        made_elsewhere::in_session(session, session.adopt(cell).unwrap()).unwrap().to_db(db)
    })
    .unwrap();
    salsa::with_query(db, |query| {
        // The struct was made by another query: the query can adopt it (it is there to be read), and that is not the proof
        // that this query made it, which `specify` needs.
        let adopted = query.adopt_slot(node).unwrap();
        extra::specify_in(query, adopted, Ok(1));
    })
    .unwrap();
}

fn main() {}
