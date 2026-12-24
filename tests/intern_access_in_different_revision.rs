use salsa::{Durability, Setter};

#[salsa::db(jars(Interned, Input))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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
    let mut db = TestDb::default();
    let (input, interned) = salsa::with_session(&db, |session| {
        let input = Input::builder(-123456)
            .field_durability(Durability::HIGH)
            .new_in(session);
        // Create an intern in an early revision.
        let interned = Interned::new_in(session, 0xDEADBEEF);
        (session.detach(input.key()), session.detach(interned.key()))
    })
    .unwrap();
    let (input, interned) = (input.to_db(&db).unwrap(), interned.to_db(&db).unwrap());
    // Trigger a new revision.
    input
        .set_field(&mut db)
        .with_durability(Durability::HIGH)
        .to(123456);
    // Read the interned value
    salsa::with_session(&db, |session| {
        let interned = session.adopt_slot(interned).unwrap();
        Interned::field_in(interned, session);
    })
    .unwrap();
}
