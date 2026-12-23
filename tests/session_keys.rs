//! Sessions with the other kinds of salsa struct as keys: tracked, interned, and a supertype of them.

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Name<'static>>
    + salsa::Has<Node<'static>>
    + salsa::Has<make>
    + salsa::Has<weight_of>
    + salsa::Has<length_of>
    + salsa::Has<describe>
    + salsa::Has<Node_tripled>
{
}

#[salsa::db(jars(Cell, Name<'static>, Node<'static>, make, weight_of, length_of, describe, Node_tripled))]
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
fn make(db: &impl Needs, cell: Cell) -> salsa::Detached<Node<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt(Node::new(db, *cell.value(db) + 100)).unwrap())
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn weight_of<'db>(db: &'db impl Needs, node: Node<'db>) -> u32 {
    *node.weight(db) * 2
}

#[salsa::tracked(returns(copy))]
fn length_of<'db>(db: &'db impl Needs, name: Name<'db>) -> usize {
    name.text(db).len()
}

#[salsa::tracked(returns(copy))]
fn describe<'db>(db: &'db impl Needs, thing: Thing<'db>) -> u32 {
    match thing {
        Thing::Cell(cell) => *cell.value(db),
        Thing::Name(name) => name.text(db).len() as u32,
        Thing::Node(node) => *node.weight(db),
    }
}

#[test]
fn queries_keyed_by_tracked_interned_and_supertype_keys_run_in_a_session() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 5);
    let node = make(&db, cell).to_db(&db);
    let name = Name::new(&db, "hello".to_string());

    // The same answers as the plain calls, which are computed first.
    let plain = (
        weight_of(&db, node),
        length_of(&db, name),
        describe(&db, Thing::Cell(cell)),
        describe(&db, Thing::Name(name)),
        describe(&db, Thing::Node(node)),
    );

    salsa::with_session(&db, |session| {
        let in_session = (
            weight_of::in_session(session, session.adopt(node).unwrap()),
            length_of::in_session(session, session.adopt(name).unwrap()),
            describe::in_session(session, session.adopt(Thing::Cell(cell)).unwrap()),
            describe::in_session(session, session.adopt(Thing::Name(name)).unwrap()),
            describe::in_session(session, session.adopt(Thing::Node(node)).unwrap()),
        );
        assert_eq!(in_session, plain);
    })
    .unwrap();
    assert_eq!(plain, (210, 5, 5, 5, 105));
}

#[salsa::tracked]
impl<'db> Node<'db> {
    #[salsa::tracked(returns(copy))]
    fn tripled(self, db: &'db impl Needs) -> u32 {
        *self.weight(db) * 3
    }
}

#[test]
fn fields_of_interned_and_tracked_structs_are_read_from_the_slot_a_session_kept() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 5);
    let node = make(&db, cell).to_db(&db);
    let name = Name::new(&db, "hello".to_string());

    salsa::with_session(&db, |session| {
        // An interned struct that was made elsewhere is adopted, and one made in the session is not.
        let adopted = session.adopt_slot(name).unwrap();
        assert_eq!(Name::text_in(adopted, session), name.text(&db));
        let made = Name::new_in(session, "hello".to_string());
        assert_eq!(Name::text_in(made, session), "hello");
        // The same value interns to the same key, so the queries share their memos.
        assert_eq!(made.id(), adopted.id());
        assert_eq!(length_of::in_session(session, made.key()), 5);
        let other = Name::new_in(session, "hi".to_string());
        assert_eq!(Name::text_in(other, session), "hi");
        assert_ne!(other.id(), made.id());

        // A tracked struct's fields, tracked and not.
        let slot = session.adopt_slot(node).unwrap();
        assert_eq!(*Node::weight_in(slot, session), *node.weight(&db));
        assert_eq!(*Node::weight_in(slot, session), 105);
        assert_eq!(weight_of::in_session(session, slot.key()), 210);
    })
    .unwrap();
}

/// A tracked method has no way in a session of its own: it is called on the session's database, which is
/// attached, and is the same query as outside it.
#[test]
fn a_tracked_method_is_called_on_the_database_of_a_session() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 5);
    let node = make(&db, cell).to_db(&db);
    let plain = node.tripled(&db);
    salsa::with_session(&db, |session| {
        assert_eq!(node.tripled(session.db()), plain);
        assert_eq!(plain, 315);
    })
    .unwrap();
}
