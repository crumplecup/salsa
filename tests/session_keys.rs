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
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<salsa::Detached<Node<'static>, TestDb>, salsa::Stopped> {
    let weight = *Cell::value_in(query.slotted(cell), query) + 100;
    Ok({
        let made = Node::new_in(query, weight).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn weight_of<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Node::weight_in(query.slotted(node), query) * 2)
}

#[salsa::tracked(returns(copy))]
fn length_of<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, Name<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Name::text_in(query.slotted(name), query).len())
}

#[salsa::tracked(returns(copy))]
fn describe<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    thing: salsa::Branded<'db, 'b, Thing<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(match Thing::split(thing, query) {
        ThingSplit::Cell(cell) => *Cell::value_in(query.slotted(cell), query),
        ThingSplit::Name(name) => Name::text_in(query.slotted(name), query).len() as u32,
        ThingSplit::Node(node) => *Node::weight_in(query.slotted(node), query),
    })
}

#[salsa::tracked]
impl<'db> Node<'db> {
    #[salsa::tracked(returns(copy))]
    fn tripled<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        node: salsa::Branded<'db, 'b, Self>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(*Node::weight_in(query.slotted(node), query) * 3)
    }
}

#[test]
fn queries_keyed_by_tracked_interned_and_supertype_keys_run_in_a_session() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let cell = Cell::new_in(session, 5);
            let node = make::in_session(session, cell.key()).unwrap();
            let name = Name::new_in(session, "hello".to_string());

            // The same things as keys of the supertype, each knowing which variant it is.
            let thing_cell = session.detach(cell.key()).widen::<Thing<'static>>();
            let thing_node = node.widen::<Thing<'static>>();
            let thing_name = session.detach(name.key()).widen::<Thing<'static>>();

            let answers = (
                weight_of::in_session(session, session.attach::<Node<'static>>(node).unwrap())
                    .unwrap(),
                length_of::in_session(session, name.key()).unwrap(),
                describe::in_session(
                    session,
                    session.attach_case::<Thing, Cell>(thing_cell).unwrap(),
                )
                .unwrap(),
                describe::in_session(
                    session,
                    session.attach_case::<Thing, Name>(thing_name).unwrap(),
                )
                .unwrap(),
                describe::in_session(
                    session,
                    session.attach_case::<Thing, Node>(thing_node).unwrap(),
                )
                .unwrap(),
            );
            assert_eq!(answers, (210, 5, 5, 5, 105));

            // What was known comes back out with no look, and a key that set it aside is looked at once.
            let back: salsa::Detached<Cell, TestDb> = thing_cell.narrow();
            assert_eq!(back.id(), thing_cell.id());
            let unknown = thing_cell.any();
            assert_eq!(unknown.id(), thing_cell.id());
            assert_eq!(size_of_val(&thing_cell), size_of_val(&unknown));
        })
        .unwrap();
}

#[test]
fn fields_of_interned_and_tracked_structs_are_read_from_the_slot_a_session_kept() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let cell = Cell::new_in(session, 5);
            let node = make::in_session(session, cell.key()).unwrap();
            let made_name = Name::new_in(session, "hello".to_string());
            let name = session.detach(made_name.key());

            // An interned struct that was made elsewhere is adopted, and one made in the session is not.
            let adopted = session.attach_slot(name).unwrap();
            assert_eq!(Name::text_in(adopted, session), "hello");
            let made = Name::new_in(session, "hello".to_string());
            assert_eq!(Name::text_in(made, session), "hello");
            // The same value interns to the same key, so the queries share their memos.
            assert_eq!(made.id(), adopted.id());
            assert_eq!(length_of::in_session(session, made.key()).unwrap(), 5);
            let other = Name::new_in(session, "hi".to_string());
            assert_eq!(Name::text_in(other, session), "hi");
            assert_ne!(other.id(), made.id());

            // A tracked struct's fields, tracked and not.
            let slot = session.attach_slot(node).unwrap();
            assert_eq!(*Node::weight_in(slot, session), 105);
            assert_eq!(weight_of::in_session(session, slot.key()).unwrap(), 210);
        })
        .unwrap();
}

/// A tracked method is a query of a session like any other, named by its type and the method.
#[test]
fn a_tracked_method_is_a_query_of_a_session() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let cell = Cell::new_in(session, 5);
            let node = make::in_session(session, cell.key()).unwrap();
            let node = session.attach::<Node<'static>>(node).unwrap();
            assert_eq!(Node_tripled::in_session(session, node).unwrap(), 315);
        })
        .unwrap();
}
