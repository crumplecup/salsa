//! Sessions with the other kinds of salsa struct as keys: tracked, interned, and a supertype of them.

use salsa::Database;

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::interned]
struct Name<'db> {
    #[returns(ref)]
    text: String,
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum Thing<'db> {
    Cell(Cell),
    Name(Name<'db>),
    Node(Node<'db>),
}

#[salsa::tracked(returns(copy))]
fn make<'db>(db: &'db dyn Database, cell: Cell) -> Node<'db> {
    Node::new(db, *cell.value(db) + 100)
}

#[salsa::tracked(returns(copy))]
fn weight_of<'db>(db: &'db dyn Database, node: Node<'db>) -> u32 {
    *node.weight(db) * 2
}

#[salsa::tracked(returns(copy))]
fn length_of<'db>(db: &'db dyn Database, name: Name<'db>) -> usize {
    name.text(db).len()
}

#[salsa::tracked(returns(copy))]
fn describe<'db>(db: &'db dyn Database, thing: Thing<'db>) -> u32 {
    match thing {
        Thing::Cell(cell) => *cell.value(db),
        Thing::Name(name) => name.text(db).len() as u32,
        Thing::Node(node) => *node.weight(db),
    }
}

#[test]
fn queries_keyed_by_tracked_interned_and_supertype_keys_run_in_a_session() {
    let db = salsa::DatabaseImpl::default();
    let cell = Cell::new(&db, 5);
    let node = make(&db, cell);
    let name = Name::new(&db, "hello".to_string());

    // The same answers as the plain calls, which are computed first.
    let plain = (
        weight_of(&db, node),
        length_of(&db, name),
        describe(&db, Thing::Cell(cell)),
        describe(&db, Thing::Name(name)),
        describe(&db, Thing::Node(node)),
    );

    salsa::with_session(&db as &dyn Database, |session| {
        let in_session = (
            weight_of::in_session(session, session.adopt(node)),
            length_of::in_session(session, session.adopt(name)),
            describe::in_session(session, session.adopt(Thing::Cell(cell))),
            describe::in_session(session, session.adopt(Thing::Name(name))),
            describe::in_session(session, session.adopt(Thing::Node(node))),
        );
        assert_eq!(in_session, plain);
    });
    assert_eq!(plain, (210, 5, 5, 5, 105));
}
