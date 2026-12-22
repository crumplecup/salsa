
//! A detached handle names a salsa struct with no session and no borrow, and is found again only in a
//! session of the storage it names, and only while its slot is live.

use std::collections::HashSet;
use std::thread;

use salsa::{Database, Detached, Setter};

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Node<'static>> + salsa::Has<Name<'static>> + salsa::Has<node_of> + salsa::Has<double> {}

#[salsa::db(jars(Cell, Node<'static>, Name<'static>, node_of, double))]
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

#[salsa::tracked(returns(copy))]
fn node_of<'db>(db: &'db impl Needs, cell: Cell) -> Option<Node<'db>> {
    let value = *cell.value(db);
    (value > 0).then(|| Node::new(db, value + 100))
}

#[salsa::tracked(returns(copy))]
fn double(db: &impl Needs, cell: Cell) -> u32 {
    *cell.value(db) * 2
}

#[salsa::interned]
struct Name<'db> {
    #[returns(ref)]
    text: String,
}

#[test]
fn a_detached_handle_is_static_send_copy_and_small() {
    fn is_static_send<T: Send + Sync + Copy + 'static>() {}
    is_static_send::<Detached<Cell>>();
    is_static_send::<Detached<Node<'static>>>();
    is_static_send::<Detached<Name<'static>>>();
    // An id and the identity of the storage.
    assert_eq!(std::mem::size_of::<Detached<Cell>>(), 12);
}

#[test]
fn what_was_detached_is_found_again_in_a_later_session() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 21);

    // Nothing of the first session is kept but the handle.
    let kept: Detached<Cell> = salsa::with_session(&db as &impl Needs, |session| {
        session.detach(session.adopt(cell).unwrap())
    })
    .unwrap();

    let got = salsa::with_session(&db as &impl Needs, |session| {
        let key = session.attach::<Cell>(kept).unwrap();
        double::in_session(session, key)
    })
    .unwrap();
    assert_eq!(got, 42);
}

#[test]
fn a_handle_goes_to_another_thread_and_is_attached_by_a_player() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 4);
    let got = salsa::with_movement(&db as &impl Needs, |movement| {
        let kept = movement.detach(movement.adopt(cell).unwrap());
        let handle = db.clone();
        thread::scope(|scope| {
            scope
                .spawn(move || {
                    // The thread has only the handle, which is not borrowed from anything.
                    salsa::with_session(&handle as &impl Needs, |session| {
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
    let cell = Cell::new(&db, 5);
    let node = node_of(&db, cell).unwrap();
    let name = Name::new(&db, "hello".to_string());
    let (node_kept, name_kept): (Detached<Node<'static>>, Detached<Name<'static>>) =
        salsa::with_session(&db as &impl Needs, |session| {
            (
                session.detach(session.adopt(node).unwrap()),
                session.detach(session.adopt(name).unwrap()),
            )
        })
        .unwrap();
    salsa::with_session(&db as &impl Needs, |session| {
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
    let a = Cell::new(&db, 1);
    let b = Cell::new(&db, 1);
    let (da, da_again, db_) = salsa::with_session(&db as &impl Needs, |session| {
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
fn a_handle_of_one_storage_is_not_attached_in_another() {
    let a = TestDb::default();
    let b = TestDb::default();
    let cell = Cell::new(&a, 1);
    // The same slot exists in the other storage, so only the storage can tell them apart.
    let _same_slot = Cell::new(&b, 1);
    let kept = salsa::with_session(&a as &impl Needs, |session| {
        session.detach(session.adopt(cell).unwrap())
    })
    .unwrap();
    let attached = salsa::with_session(&b as &impl Needs, |session| {
        session.attach::<Cell>(kept).err()
    })
    .unwrap();
    assert_eq!(attached, Some(salsa::AttachError::OtherStorage));
}

#[test]
fn a_handle_of_a_tracked_struct_that_no_longer_exists_is_not_attached() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 5);
    let node = node_of(&db, cell).unwrap();
    let kept = salsa::with_session(&db as &impl Needs, |session| {
        session.detach(session.adopt(node).unwrap())
    })
    .unwrap();

    // The query that made the struct runs again and does not make it.
    cell.set_value(&mut db).to(0);
    assert!(node_of(&db, cell).is_none());

    let attached = salsa::with_session(&db as &impl Needs, |session| {
        session.attach::<Node<'_>>(kept).err()
    })
    .unwrap();
    assert_eq!(attached, Some(salsa::AttachError::Deleted));
}

#[test]
fn a_handle_is_found_again_for_a_database_with_no_session() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 5);
    let node = node_of(&db, cell).unwrap();
    let name = Name::new(&db, "hello".to_string());
    let (node_kept, name_kept, cell_kept) = salsa::with_session(&db as &impl Needs, |session| {
        (
            session.detach(session.adopt(node).unwrap()),
            session.detach(session.adopt(name).unwrap()),
            session.detach(session.adopt(cell).unwrap()),
        )
    })
    .unwrap();

    // As a query body has it: a database, and no session.
    let dyn_db: &impl Needs = &db;
    let node = node_kept.to_db(dyn_db).unwrap();
    assert_eq!(*node.weight(dyn_db), 105);
    assert_eq!(name_kept.to_db(dyn_db).unwrap().text(dyn_db), "hello");
    assert_eq!(*cell_kept.to_db(dyn_db).unwrap().value(dyn_db), 5);
}

#[test]
fn a_handle_is_not_found_again_for_the_database_of_another_storage() {
    let a = TestDb::default();
    let b = TestDb::default();
    let cell = Cell::new(&a, 1);
    let _same_slot = Cell::new(&b, 1);
    let kept = salsa::with_session(&a as &impl Needs, |session| {
        session.detach(session.adopt(cell).unwrap())
    })
    .unwrap();
    assert!(matches!(
        kept.to_db(&b as &impl Needs),
        Err(salsa::OtherStorage)
    ));
}

#[test]
fn a_struct_of_another_database_is_not_adopted() {
    let a = TestDb::default();
    let empty = TestDb::default();
    let other_kind = TestDb::default();
    let cell = Cell::new(&a, 1);
    // A database that has made nothing has no slot for the id; one that made a struct of another kind has a slot of another type.
    let _name = Name::new(&other_kind, "x".to_string());

    for db in [&empty, &other_kind] {
        let adopted =
            salsa::with_session(db as &impl Needs, |session| session.adopt(cell).err()).unwrap();
        assert_eq!(adopted, Some(salsa::UnknownStruct));
    }
}

#[derive(Clone, Copy, salsa::Supertype)]
enum Either<'db> {
    Cell(Cell),
    Name(Name<'db>),
}

#[test]
fn a_supertype_is_adopted_for_the_slots_of_any_variant_and_no_other() {
    let a = TestDb::default();
    let b = TestDb::default();
    let cell = Cell::new(&a, 1);
    let name = Name::new(&a, "n".to_string());
    // In `b` the slot of the same id is of a kind that is not a variant, or there is none.
    let node_cell = Cell::new(&b, 1);
    let _node = node_of(&b, node_cell);

    salsa::with_session(&a as &impl Needs, |session| {
        assert!(session.adopt(Either::Cell(cell)).is_ok());
        assert!(session.adopt(Either::Name(name)).is_ok());
    })
    .unwrap();
    // `b` has made no interned value: the id of one is no slot of a variant there.
    salsa::with_session(&b as &impl Needs, |session| {
        assert_eq!(
            session.adopt(Either::Name(name)).err(),
            Some(salsa::UnknownStruct)
        );
    })
    .unwrap();
}
