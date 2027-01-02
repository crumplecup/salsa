use salsa::{Durability, Setter};

#[salsa::db(jars(Interned, Input))]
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

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX)]
struct Interned {
    #[returns(copy)]
    field: u32,
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    field: i32,
}

#[test]
fn the_test() {
    let (mut db, mut outside) = TestDb::open();
    let (input, interned) = outside
        .session(&db, |session| {
            let input = Input::builder(-123456)
                .field_durability(Durability::HIGH)
                .new_in(session);
            // Create an intern in an early revision.
            let interned = Interned::new_in(session, 0xDEADBEEF);
            (session.detach(input.key()), session.detach(interned.key()))
        })
        .unwrap();
    let (input, interned) = (input, interned);
    // Trigger a new revision.
    Input::set_field(&mut outside, input, &mut db)
        .unwrap()
        .with_durability(Durability::HIGH)
        .to(123456);
    // Read the interned value
    outside
        .session(&db, |session| {
            let interned = session.attach_slot(interned).unwrap();
            Interned::field_in(interned, session);
        })
        .unwrap();
}
