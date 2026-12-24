//! A handle that was kept from a storage is of that storage and no other, though the type of its database is the same: of the storages
//! that a type of database has one after the other, only the one that made it takes it back.

use salsa::{AttachError, Database, Storage};

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: u32,
}

#[salsa::db(jars(Cell))]
#[derive(Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

fn kept(db: &Db, value: u32) -> salsa::Detached<Cell, Db> {
    salsa::with_session(db, |session| {
        session.detach(Cell::new_in(session, value).key())
    })
    .unwrap()
}

#[test]
fn a_handle_is_taken_back_by_its_own_storage() {
    let db = Db::default();
    let held = kept(&db, 7);
    let value = salsa::with_session(&db, |session| {
        Cell::value_in(session.slotted(session.attach(held).unwrap()), session)
    })
    .unwrap();
    assert_eq!(value, 7);
}

#[test]
fn a_handle_of_an_earlier_storage_is_not_taken_by_a_later_one() {
    let first = Db::default();
    let held = kept(&first, 7);
    drop(first);

    let second = Db::default();
    // The slot that the handle names is there in the second storage too, holding another cell.
    let other = kept(&second, 9);
    salsa::with_session(&second, |session| {
        assert_eq!(
            session.attach::<Cell>(held).err(),
            Some(AttachError::OfAnotherStorage)
        );
        let value = Cell::value_in(session.slotted(session.attach(other).unwrap()), session);
        assert_eq!(value, 9);
    })
    .unwrap();
}

#[test]
fn a_plain_input_handle_of_an_earlier_storage_is_not_adopted_by_a_later_one() {
    let first = Db::default();
    let plain = kept(&first, 7).to_db(&first).unwrap();
    drop(first);

    let second = Db::default();
    let other = kept(&second, 9);
    salsa::with_session(&second, |session| {
        let fresh = session.adopt(other.to_db(&second).unwrap()).unwrap();
        assert_eq!(Cell::value_in(session.slotted(fresh), session), 9);
        assert!(session.adopt(plain).is_err());
    })
    .unwrap();
}

#[test]
fn a_kept_handle_is_not_made_plain_by_another_storage() {
    let first = Db::default();
    let held = kept(&first, 7);
    drop(first);
    let second = Db::default();
    assert_eq!(
        held.to_db(&second).err(),
        Some(AttachError::OfAnotherStorage)
    );
}

#[test]
#[should_panic(expected = "input handle of another storage")]
fn a_setter_refuses_the_input_handle_of_an_earlier_storage() {
    use salsa::Setter;
    let first = Db::default();
    let plain = kept(&first, 7).to_db(&first).unwrap();
    drop(first);
    let mut second = Db::default();
    plain.set_value(&mut second).to(1);
}
