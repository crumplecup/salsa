//! A detached handle names a salsa struct with no session and no borrow, and is found again only in a
//! session of the database it names (its type says which), and only while its slot is live.

use std::collections::HashSet;
use std::thread;

use salsa::{Detached, Setter};

/// A new input, as the database holds it.
macro_rules! make {
    ($outside:expr, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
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

#[salsa::tracked(returns(copy))]
fn node_of<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<Option<salsa::Detached<Node<'static>, TestDb>>, salsa::Stopped> {
    let value = *Cell::value_in(query.slotted(cell), query);
    Ok((value > 0).then(|| {
        let made = Node::new_in(query, value + 100).slotted().key();
        query.detach(made)
    }))
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

/// The node that `node_of` makes for the cell, if it makes one.
fn node_for(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    cell: salsa::Detached<Cell, TestDb>,
) -> Option<salsa::Detached<Node<'static>, TestDb>> {
    outside
        .session(db, |session| {
            node_of::in_session(session, session.attach(cell).unwrap()).unwrap()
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
    let (db, mut outside) = TestDb::open();
    let cell = make!(outside, &db, Cell, 21);

    // Nothing of the first session is kept but the handle.
    let kept: Detached<Cell, TestDb> = outside
        .session(&db, |session| {
            session.detach(session.attach::<Cell>(cell).unwrap())
        })
        .unwrap();

    let got = outside
        .session(&db, |session| {
            let key = session.attach::<Cell>(kept).unwrap();
            double::in_session(session, key).unwrap()
        })
        .unwrap();
    assert_eq!(got, 42);
}

#[test]
fn a_handle_goes_to_another_thread_and_is_attached_by_a_player() {
    let (db, mut outside) = TestDb::open();
    let cell = make!(outside, &db, Cell, 4);
    let got = salsa::with_movement(&db, |movement| {
        let kept = movement.detach(movement.attach::<Cell>(cell).unwrap());
        let handle = db.clone();
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    // The thread has only the handle, which is not borrowed from anything.
                    outside
                        .session(&handle, |session| {
                            let key = session.attach::<Cell>(kept).unwrap();
                            double::in_session(session, key).unwrap()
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
    let (db, mut outside) = TestDb::open();
    let cell = make!(outside, &db, Cell, 5);
    let node = node_for(&mut outside, &db, cell).unwrap();
    let name = make!(outside, &db, Name, "hello".to_string());
    let (node_kept, name_kept): (
        Detached<Node<'static>, TestDb>,
        Detached<Name<'static>, TestDb>,
    ) = outside
        .session(&db, |session| {
            (
                session.detach(session.attach::<Node<'static>>(node).unwrap()),
                session.detach(session.attach::<Name<'static>>(name).unwrap()),
            )
        })
        .unwrap();
    outside
        .session(&db, |session| {
            let node_slot = session.slotted(session.attach::<Node<'_>>(node_kept).unwrap());
            assert_eq!(*Node::weight_in(node_slot, session), 105);
            let name_slot = session.slotted(session.attach::<Name<'_>>(name_kept).unwrap());
            assert_eq!(Name::text_in(name_slot, session), "hello");
        })
        .unwrap();
}

#[test]
fn the_same_struct_is_the_same_handle() {
    let (db, mut outside) = TestDb::open();
    let a = make!(outside, &db, Cell, 1);
    let b = make!(outside, &db, Cell, 1);
    let (da, da_again, db_) = outside
        .session(&db, |session| {
            (
                session.detach(session.attach::<Cell>(a).unwrap()),
                session.detach(session.attach::<Cell>(a).unwrap()),
                session.detach(session.attach::<Cell>(b).unwrap()),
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
    let (mut db, mut outside) = TestDb::open();
    let cell = make!(outside, &db, Cell, 5);
    let node = node_for(&mut outside, &db, cell).unwrap();
    let kept = outside
        .session(&db, |session| {
            session.detach(session.attach::<Node<'static>>(node).unwrap())
        })
        .unwrap();

    // The query that made the struct runs again and does not make it.
    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(0);
    assert!(node_for(&mut outside, &db, cell).is_none());

    let attached = outside
        .session(&db, |session| session.attach::<Node<'_>>(kept).err())
        .unwrap();
    assert_eq!(attached, Some(salsa::AttachError::Deleted));
}

#[test]
fn a_handle_given_back_as_a_plain_one_is_adopted_as_the_same_key() {
    let (db, mut outside) = TestDb::open();
    let cell = make!(outside, &db, Cell, 5);
    let node = node_for(&mut outside, &db, cell).unwrap();
    let name = make!(outside, &db, Name, "hello".to_string());
    let (node_kept, name_kept, cell_kept) = outside
        .session(&db, |session| {
            (
                session.detach(session.attach::<Node<'static>>(node).unwrap()),
                session.detach(session.attach::<Name<'static>>(name).unwrap()),
                session.detach(session.attach::<Cell>(cell).unwrap()),
            )
        })
        .unwrap();
    assert_eq!(node_kept, node);

    // As a plain handle, which is of the database and no session: it is adopted as the key it names.
    outside
        .session(&db, |session| {
            let node = session.slotted(session.attach(node_kept).unwrap());
            assert_eq!(*Node::weight_in(node, session), 105);
            let name = session.slotted(session.attach(name_kept).unwrap());
            assert_eq!(Name::text_in(name, session), "hello");
            let cell = session.slotted(session.attach(cell_kept).unwrap());
            assert_eq!(*Cell::value_in(cell, session), 5);
        })
        .unwrap();
}

/// The one way a number becomes a struct again is the door that checks it: an id that is no slot, or a slot of another kind, is refused.
#[test]
fn a_number_that_is_no_slot_of_the_kind_is_not_adopted() {
    let (db, mut outside) = TestDb::open();
    let cell = make!(outside, &db, Cell, 1);
    let cell_id = cell.id();
    outside
        .session(&db, |session| {
            // The slot of the cell is of another kind than a name.
            assert_eq!(
                session.adopt_id::<Name>(cell_id).err(),
                Some(salsa::UnknownStruct)
            );
            // No slot has been made at these numbers: one past the slots of the page, and one in a page there is not.
            for further in [100, 1_000_000] {
                let nowhere = salsa::Id::from_bits(cell_id.as_bits() + further);
                assert_eq!(
                    session.adopt_id::<Cell>(nowhere).err(),
                    Some(salsa::UnknownStruct),
                    "{further} on"
                );
            }
            assert!(session.adopt_id::<Cell>(cell_id).is_ok());
        })
        .unwrap();
}

#[derive(Clone, Copy, salsa::Supertype)]
enum Either<'db> {
    Cell(Cell),
    Name(Name<'db>),
}

#[test]
fn a_supertype_is_adopted_for_the_slots_of_any_variant_and_no_other() {
    let (a, mut outside) = TestDb::open();
    let cell = make!(outside, &a, Cell, 1);
    let name = make!(outside, &a, Name, "n".to_string());
    let node = node_for(&mut outside, &a, cell).unwrap();
    outside
        .session(&a, |session| {
            assert!(
                session
                    .attach::<Either<'static>>(cell.widen::<Either<'static>>().any())
                    .is_ok()
            );
            assert!(
                session
                    .attach::<Either<'static>>(name.widen::<Either<'static>>().any())
                    .is_ok()
            );
            // The slot of a node is of a kind that is not a variant.
            assert_eq!(
                session.adopt_id::<Either>(node.id()).err(),
                Some(salsa::UnknownStruct)
            );
        })
        .unwrap();
}
