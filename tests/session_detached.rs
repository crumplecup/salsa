//! A detached handle names a salsa struct with no session and no borrow, and is found again only in a
//! session of the database it names (its type says which), and only while its slot is live.

use std::collections::HashSet;
use std::thread;

use salsa::{Detached, Setter};

/// A new input, as the database holds it.
macro_rules! make {
    ($db:expr, $input:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        salsa::with_session(db, |session| {
            session.detach($input::new_in(session $(, $arg)*).key()).to_db(db).unwrap()
        })
        .unwrap()
    }};
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Node<'static>>
    + salsa::Has<Name<'static>>
    + salsa::Has<node_of>
    + salsa::Has<double>
{
}

#[salsa::db(jars(Cell, Node<'static>, Name<'static>, node_of, double))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

/// Databases with the same jars that are alive beside `TestDb`: a storage is one for each type, so another storage is another type.
#[salsa::db(jars(Cell, Node<'static>, Name<'static>, other_node_of))]
#[derive(Default, Clone)]
struct OtherDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for OtherDb {}

/// What the database that is alive beside the first needs: its own query that makes a tracked struct.
trait OtherNeeds:
    salsa::Database
    + salsa::Identity<Is = OtherDb>
    + salsa::Has<Cell>
    + salsa::Has<Node<'static>>
    + salsa::Has<Name<'static>>
    + salsa::Has<other_node_of>
{
}

impl OtherNeeds for OtherDb {}

#[salsa::db(jars(Cell, Node<'static>, Name<'static>))]
#[derive(Default, Clone)]
struct ThirdDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for ThirdDb {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked(returns(copy))]
fn node_of<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Option<salsa::Detached<Node<'static>, TestDb>> {
    let value = *Cell::value_in(query.slotted(cell), query);
    (value > 0).then(|| query.detach(Node::new_in(query, value + 100).slotted().key()))
}

/// The same for the database that is alive beside the first.
#[salsa::tracked(returns(copy))]
fn other_node_of<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl OtherNeeds>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Option<salsa::Detached<Node<'static>, OtherDb>> {
    let value = *Cell::value_in(query.slotted(cell), query);
    (value > 0).then(|| query.detach(Node::new_in(query, value + 100).slotted().key()))
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> u32 {
    *Cell::value_in(query.slotted(cell), query) * 2
}

/// The node that `node_of` makes for the cell, if it makes one.
fn node_for(db: &TestDb, cell: Cell) -> Option<salsa::Detached<Node<'static>, TestDb>> {
    salsa::with_session(db, |session| {
        node_of::in_session(session, session.adopt(cell).unwrap())
    })
    .unwrap()
}

#[salsa::interned]
struct Name<'db> {
    #[returns(ref)]
    text: String,
}

#[test]
fn a_detached_handle_is_static_send_copy_and_small() {
    fn is_static_send<T: Send + Sync + Copy + 'static>() {}
    is_static_send::<Detached<Cell, TestDb>>();
    is_static_send::<Detached<Node<'static>, TestDb>>();
    is_static_send::<Detached<Name<'static>, TestDb>>();
    // An id, and nothing else: the storage it is of is its type.
    assert_eq!(std::mem::size_of::<Detached<Cell, TestDb>>(), 8);
}

#[test]
fn what_was_detached_is_found_again_in_a_later_session() {
    let db = TestDb::default();
    let cell = make!(&db, Cell, 21);

    // Nothing of the first session is kept but the handle.
    let kept: Detached<Cell, TestDb> =
        salsa::with_session(&db, |session| session.detach(session.adopt(cell).unwrap())).unwrap();

    let got = salsa::with_session(&db, |session| {
        let key = session.attach::<Cell>(kept).unwrap();
        double::in_session(session, key)
    })
    .unwrap();
    assert_eq!(got, 42);
}

#[test]
fn a_handle_goes_to_another_thread_and_is_attached_by_a_player() {
    let db = TestDb::default();
    let cell = make!(&db, Cell, 4);
    let got = salsa::with_movement(&db, |movement| {
        let kept = movement.detach(movement.adopt(cell).unwrap());
        let handle = db.clone();
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    // The thread has only the handle, which is not borrowed from anything.
                    salsa::with_session(&handle, |session| {
                        let key = session.attach::<Cell>(kept).unwrap();
                        double::in_session(session, key)
                    })
                    .unwrap()
                })
                .join()
                .unwrap()
        })
    });
    assert_eq!(got.unwrap(), 8);
}

#[test]
fn a_handle_of_a_tracked_and_an_interned_struct_is_found_again() {
    let db = TestDb::default();
    let cell = make!(&db, Cell, 5);
    let node = node_for(&db, cell).unwrap().to_db(&db).unwrap();
    let name = make!(&db, Name, "hello".to_string());
    let (node_kept, name_kept): (
        Detached<Node<'static>, TestDb>,
        Detached<Name<'static>, TestDb>,
    ) = salsa::with_session(&db, |session| {
        (
            session.detach(session.adopt(node).unwrap()),
            session.detach(session.adopt(name).unwrap()),
        )
    })
    .unwrap();
    salsa::with_session(&db, |session| {
        let node_slot = session.slotted(session.attach::<Node<'_>>(node_kept).unwrap());
        assert_eq!(*Node::weight_in(node_slot, session), 105);
        let name_slot = session.slotted(session.attach::<Name<'_>>(name_kept).unwrap());
        assert_eq!(Name::text_in(name_slot, session), "hello");
    })
    .unwrap();
}

#[test]
fn the_same_struct_is_the_same_handle() {
    let db = TestDb::default();
    let a = make!(&db, Cell, 1);
    let b = make!(&db, Cell, 1);
    let (da, da_again, db_) = salsa::with_session(&db, |session| {
        (
            session.detach(session.adopt(a).unwrap()),
            session.detach(session.adopt(a).unwrap()),
            session.detach(session.adopt(b).unwrap()),
        )
    })
    .unwrap();
    assert_eq!(da, da_again);
    assert_ne!(da, db_);
    let set: HashSet<_> = [da, da_again, db_].into_iter().collect();
    assert_eq!(set.len(), 2);
}

#[test]
fn a_handle_of_a_tracked_struct_that_no_longer_exists_is_not_attached() {
    let mut db = TestDb::default();
    let cell = make!(&db, Cell, 5);
    let node = node_for(&db, cell).unwrap().to_db(&db).unwrap();
    let kept =
        salsa::with_session(&db, |session| session.detach(session.adopt(node).unwrap())).unwrap();

    // The query that made the struct runs again and does not make it.
    cell.set_value(&mut db).to(0);
    assert!(node_for(&db, cell).is_none());

    let attached =
        salsa::with_session(&db, |session| session.attach::<Node<'_>>(kept).err()).unwrap();
    assert_eq!(attached, Some(salsa::AttachError::Deleted));
}

#[test]
fn a_handle_given_back_as_a_plain_one_is_adopted_as_the_same_key() {
    let db = TestDb::default();
    let cell = make!(&db, Cell, 5);
    let node = node_for(&db, cell).unwrap();
    let name = make!(&db, Name, "hello".to_string());
    let (node_kept, name_kept, cell_kept) = salsa::with_session(&db, |session| {
        (
            session.detach(session.adopt(node.to_db(&db).unwrap()).unwrap()),
            session.detach(session.adopt(name).unwrap()),
            session.detach(session.adopt(cell).unwrap()),
        )
    })
    .unwrap();
    assert_eq!(node_kept, node);

    // As a plain handle, which is of the database and no session: it is adopted as the key it names.
    salsa::with_session(&db, |session| {
        let node = session.slotted(session.adopt(node_kept.to_db(&db).unwrap()).unwrap());
        assert_eq!(*Node::weight_in(node, session), 105);
        let name = session.slotted(session.adopt(name_kept.to_db(&db).unwrap()).unwrap());
        assert_eq!(Name::text_in(name, session), "hello");
        let cell = session.slotted(session.adopt(cell_kept.to_db(&db).unwrap()).unwrap());
        assert_eq!(*Cell::value_in(cell, session), 5);
    })
    .unwrap();
}

#[test]
fn a_struct_of_another_database_is_not_adopted() {
    let a = TestDb::default();
    let empty = OtherDb::default();
    let other_kind = ThirdDb::default();
    let cell = make!(&a, Cell, 1);
    // A database that has made nothing has no slot for the id; one that made a struct of another kind has a slot of another type.
    let _name = make!(&other_kind, Name, "x".to_string());

    let adopted = salsa::with_session(&empty, |session| session.adopt(cell).err()).unwrap();
    assert_eq!(adopted, Some(salsa::UnknownStruct));
    let adopted = salsa::with_session(&other_kind, |session| session.adopt(cell).err()).unwrap();
    assert_eq!(adopted, Some(salsa::UnknownStruct));
}

#[derive(Clone, Copy, salsa::Supertype)]
enum Either<'db> {
    Cell(Cell),
    Name(Name<'db>),
}

#[test]
fn a_supertype_is_adopted_for_the_slots_of_any_variant_and_no_other() {
    let a = TestDb::default();
    let b = OtherDb::default();
    let cell = make!(&a, Cell, 1);
    let name = make!(&a, Name, "n".to_string());
    // In `b` the slot of the same id is of a kind that is not a variant, or there is none.
    let node_cell = make!(&b, Cell, 1);
    salsa::with_session(&b, |session| {
        other_node_of::in_session(session, session.adopt(node_cell).unwrap());
    })
    .unwrap();

    salsa::with_session(&a, |session| {
        assert!(session.adopt(Either::Cell(cell)).is_ok());
        assert!(session.adopt(Either::Name(name)).is_ok());
    })
    .unwrap();
    // `b` has made no interned value: the id of one is no slot of a variant there.
    salsa::with_session(&b, |session| {
        assert_eq!(
            session.adopt(Either::Name(name)).err(),
            Some(salsa::UnknownStruct)
        );
    })
    .unwrap();
}
